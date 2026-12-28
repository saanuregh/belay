//! `belay deploy`, in this order: evaluate → fix the commit (`requireCommitted`) → `beforeRun` →
//! reach → credentials → `beforeBuild` → build and copy everything → per wave: `beforeActivate`,
//! the trial, the restart, the checks that do not decide → `afterHost` → summary → `afterRun`.
//!
//! A host refused, failed or rolled back fails its wave, and later waves are skipped unless
//! `--keep-going`. Ctrl-C tells every trial in flight to roll back, skips what has not started,
//! and ends the run with 130. A second one ends it without waiting for them (`left.rs`).

mod approve;
mod restarts;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::sync::Mutex;
use std::time::Instant;

use belay_protocol::exit;

use crate::build::{self, Toplevel};
use crate::cli::{DeployOptions, Global};
use crate::drive::{Driven, Trial};
use crate::error::{Error, Result};
use crate::hooks::{self, HookHost, Point, RunDir, Runner};
use crate::interrupt;
use crate::inventory::{self, BuildOn, Selection};
use crate::left::{self, Standing};
use crate::parallel;
use crate::reach::{self, Reach, Reached, Side};
use crate::report::ending::{self, Ending};
use crate::report::next::Typed;
use crate::report::{self, HostOutcome, Outcome, RestartStep};
use crate::session::Session;
use crate::setup::Setup;
use crate::snapshot::{self, Pinned, Snapshot};
use crate::source::Flake;
use crate::sudo::{self, Login};
use crate::terminal;
use crate::ui::notice;
use crate::ui::progress::{HostJob, PauseGuard, RunBlock};
use crate::ui::{self, Palette};

/// One selected host through the run.
struct HostRun {
    reached: Reached,
    /// The build column: `local`, `target`, or `-` before a build.
    build: String,
    /// The system built for it, once built and copied.
    new: Option<String>,
    /// How it ended, once it did.
    settled: Option<Driven>,
    restart: RestartStep,
    job: HostJob,
    /// Whether its live row says how it ended.
    row_ended: bool,
}

impl HostRun {
    fn name(&self) -> &str {
        &self.reached.host.name
    }

    fn hook_host(&self) -> HookHost {
        HookHost::new(&self.reached.host, &self.reached.target.address)
    }

    /// Settles a host on which nothing changed.
    fn untouched(&mut self, outcome: Outcome, trial: &'static str, message: String) {
        let details = vec![format!("{message}; nothing changed")];
        self.settled = Some(Driven::new(outcome, trial, None, details));
    }

    /// Settles a host for which a hook before its change did not succeed.
    fn stopped_by_hook(&mut self, error: &Error) {
        if error.exit == exit::INTERRUPTED {
            self.untouched(
                Outcome::Skipped,
                "skipped",
                "the run was interrupted".into(),
            );
            return;
        }
        notice!(Warning, Some(self.name()), "{error}");
        self.untouched(Outcome::Refused, "refused", error.to_string());
    }

    /// For a run that is left before it reports this host. One that did not say how its interrupted trial or
    /// restart ended stays as it was: not decided.
    fn note_standing(&self) {
        let in_doubt =
            |settled: &Driven| settled.outcome == Outcome::Interrupted && settled.look.is_some();
        if self.settled.as_ref().is_some_and(in_doubt) {
            return;
        }
        let ending = Ending::of(&self.outcome());
        left::set(self.name(), Standing::Decided(ending));
    }

    fn failed(&self) -> bool {
        self.settled.as_ref().is_some_and(|settled| {
            !matches!(
                settled.outcome,
                Outcome::Done | Outcome::RestartOwed | Outcome::Skipped
            )
        })
    }

    /// The summary row and `{"type":"host"}` line.
    fn outcome(&self) -> HostOutcome {
        let settled = self.settled.as_ref();
        let outcome = settled.map_or(Outcome::Skipped, |settled| settled.outcome);
        let report = settled.and_then(|settled| settled.report.as_ref());
        let before = self.reached.engine.as_ref();
        let old = report
            .and_then(|report| Some(report.trial.as_ref()?.old.clone()))
            .or_else(|| Some(before?.running.clone()))
            // No engine before, and no trial: what runs is what ran.
            .or_else(|| Some(report?.running.clone()));
        let name = |path: &str| {
            if Some(path) == self.new.as_deref() {
                "new"
            } else if Some(path) == old.as_deref() {
                "old"
            } else {
                "other"
            }
        };
        let kept = matches!(outcome, Outcome::Done | Outcome::RestartOwed);
        // Without a report, only a host on which nothing was started is known to be as it was.
        let in_doubt = matches!(outcome, Outcome::NeedsHuman | Outcome::Interrupted);
        let runs = match report {
            Some(report) => name(&report.running),
            None if in_doubt => "unknown",
            None => before.map_or("old", |before| name(&before.running)),
        };
        let boots = match report.and_then(|report| report.boot_default.as_deref()) {
            Some(path) => name(path),
            None if in_doubt => "unknown",
            None if kept => "-",
            None => before
                .and_then(|before| before.boot_default.as_deref())
                .map_or("old", name),
        };
        HostOutcome {
            host: self.name().to_string(),
            outcome,
            build: self.build.clone(),
            trial: settled
                .map_or("skipped", |settled| settled.trial)
                .to_string(),
            restart: self.restart,
            runs: runs.to_string(),
            boots: boots.to_string(),
            new: self.new.clone(),
            message: settled.and_then(|settled| {
                let typed = Typed::now();
                let look = settled.look.as_ref();
                let look =
                    look.map(|look| format!("look: {}", look.command(&typed, &[self.name()])));
                let parts: Vec<String> = settled.details.iter().cloned().chain(look).collect();
                (!parts.is_empty()).then(|| parts.join("; "))
            }),
            details: settled.map_or_else(Vec::new, |settled| settled.details.clone()),
            look: settled.and_then(|settled| settled.look.clone()),
        }
    }
}

pub fn deploy(global: &Global, selection: &Selection, options: &DeployOptions) -> Result<i32> {
    let started = Instant::now();
    if options.ask && (global.non_interactive || !terminal::present()) {
        return Err(Error::refused(
            "`--ask` needs a terminal to ask on; nothing changed",
        ));
    }
    if options.pick && (global.non_interactive || !terminal::present()) {
        return Err(Error::refused(
            "`--pick` needs an interactive terminal; pass host selectors or `--all` instead",
        ));
    }
    // First, so that a committed-only deploy reads the hosts and settings of the commit it fixes, or
    // finds that the checkout moved on.
    let flake = Flake::of(&global.source)?;
    let hosts = if options.pick {
        let all = inventory::all_deployable(&global.source)?;
        terminal::pick_hosts(&all, "Deploy which hosts?")?
    } else {
        inventory::selected(&global.source, selection)?
    };
    inventory::check_protocols(&global.source, &hosts)?;
    if let Some(unknown) = options
        .addresses
        .keys()
        .find(|name| !hosts.iter().any(|host| &host.name == *name))
    {
        return Err(Error::usage(format!(
            "`--address` names `{unknown}`, which this run does not deploy"
        )));
    }
    let run_id = hooks::run_id();
    let run_dir = RunDir::create(&run_id)?;
    let setup = Setup::load(&global.source, flake, &run_dir)?;
    if !setup.declared {
        notice!(
            Info,
            None,
            "{} sets no belaySettings; using the defaults",
            global.source
        );
    }
    let settings = &setup.settings;
    let ordered = inventory::in_wave_order(hosts);
    let session = Session::default();
    let host_names: Vec<String> = ordered.iter().map(|host| host.name.clone()).collect();
    let pinned = if settings.require_committed {
        Some(snapshot::pin(
            setup.flake.as_ref(),
            &global.source,
            &host_names.join(", "),
            &run_dir.own(),
        )?)
    } else {
        None
    };
    let snapshot = pinned.as_ref().and_then(Pinned::snapshot);
    let runner = Runner {
        hooks: &settings.hooks,
        programs: &setup.programs,
        snapshot,
        session: &session,
        run_dir: &run_dir,
        run_id: &run_id,
        hosts: &host_names,
        one_at_a_time: Mutex::default(),
    };
    runner.run(Point::BeforeRun, None, None, None)?;
    interrupt::check()?;

    let operator = reach::operator(settings)?;
    let reach = reach::reach_all(&ordered, &operator, options.build_on, &options.addresses)?;
    let doctor = doctor_for(&reach, &options.addresses);
    let (reached, at_once) = reach.complete().map_err(|error| match doctor {
        Some(command) => error.with_see(command),
        None => error,
    })?;
    for host in &reached {
        session.reached(&host.host.name, host.target.clone());
    }
    let out_palette = Palette::stdout(global.color);
    let approved = if options.ask {
        Some(approve::confirm_plan(
            global,
            out_palette,
            pinned.as_ref(),
            &reached,
        )?)
    } else {
        None
    };
    let logins: Vec<Login> = reached.iter().map(Reached::login).collect();
    let credentials = sudo::collect(
        &logins,
        at_once,
        settings.sudo.password_command.as_deref(),
        &setup.programs,
        !global.non_interactive,
    )?;
    session.set_credentials(credentials);
    interrupt::check()?;

    let mut runs: Vec<HostRun> = reached
        .into_iter()
        .map(|reached| HostRun {
            reached,
            build: "-".to_string(),
            new: None,
            settled: None,
            restart: RestartStep::Untried,
            job: HostJob::default(),
            row_ended: false,
        })
        .collect();
    for host in &mut runs {
        if interrupt::interrupted() {
            break;
        }
        if let Err(error) = runner.run(Point::BeforeBuild, Some(&host.hook_host()), None, None) {
            host.stopped_by_hook(&error);
        }
    }
    if !interrupt::interrupted() {
        let hooks_ran = !settings.hooks.before_build.is_empty();
        let toplevels = approve::systems(global, pinned.as_ref(), approved, hooks_ran, &mut runs);
        build_all(global, toplevels, at_once, &mut runs);
    }
    let block = RunBlock::start(runs.len(), started, at_once > 1);
    let width = runs.iter().map(|host| host.name().len()).max().unwrap_or(0);
    for host in &mut runs {
        host.job = block.add(host.name(), width);
        if host.settled.is_some() {
            finish_host_job(host);
        }
    }
    drive_waves(global, options, &session, &runner, &mut runs);
    // A styled stdout is this terminal, and the report says it all again.
    block.finish(!out_palette.styled);

    let outcomes: Vec<HostOutcome> = runs.iter().map(HostRun::outcome).collect();
    let code = report::exit_code(&outcomes, interrupt::interrupted());
    let typed = Typed::now();
    if global.json {
        ui::println_out(&report::summary_json(&outcomes, code));
    } else if out_palette.styled {
        let width = ui::terminal_width();
        let report = ending::render(&outcomes, started.elapsed(), &typed, width, out_palette);
        ui::print_out(&format!("\n{report}"));
    } else {
        ui::println_out(&ending::log_summary(&outcomes, started.elapsed(), &typed));
    }
    let summary = serde_json::json!({"hosts": outcomes, "exit": code});
    // A failing afterRun hook only warns.
    let _ = runner.run(Point::AfterRun, None, None, Some(summary));
    // The hosts are settled: a failing reminder only warns.
    if let Some(Err(error)) = snapshot.map(Snapshot::remind) {
        notice!(
            Warning,
            None,
            "warning: cannot tell which files changed during this run: {error}"
        );
    }
    Ok(code)
}

/// The `belay doctor` that says how to fix what refused the hosts. It looks at their own addresses, so it
/// knows nothing about one that `--address` named.
fn doctor_for(reach: &Reach, addresses: &BTreeMap<String, String>) -> Option<String> {
    let hosts: Vec<&str> = reach
        .refused
        .iter()
        .map(|(host, _)| host.as_str())
        .filter(|host| !addresses.contains_key(*host))
        .collect();
    (!hosts.is_empty()).then(|| Typed::now().doctor(&hosts))
}

/// Builds and copies every host still in the run; returns when all copies are done.
fn build_all(
    global: &Global,
    toplevels: BTreeMap<String, Result<Toplevel>>,
    at_once: usize,
    runs: &mut [HostRun],
) {
    let building: Vec<Reached> = runs
        .iter()
        .filter(|host| host.settled.is_none())
        .map(|host| host.reached.clone())
        .collect();
    if building.is_empty() {
        return;
    }
    let mut results = build::build_and_copy(
        &building,
        toplevels,
        at_once,
        global.color,
        global.verbose > 0,
    );
    for host in runs.iter_mut().filter(|host| host.settled.is_none()) {
        match results.remove(host.name()) {
            Some(Ok(built)) => {
                host.build = report::word(&BuildOn::from(built.side));
                host.new = Some(built.toplevel);
            }
            Some(Err(error)) if interrupt::interrupted() => {
                if error.exit != exit::INTERRUPTED {
                    notice!(Error, Some(host.name()), "{error}");
                }
                let builds_on = match host.reached.build.side {
                    Side::Local => "",
                    Side::Target => " (the host may go on building)",
                };
                let why = format!("the run was interrupted{builds_on}");
                host.untouched(Outcome::Skipped, "skipped", why);
            }
            Some(Err(error)) => {
                notice!(Error, Some(host.name()), "{error}");
                host.build = report::word(&BuildOn::from(host.reached.build.side));
                host.untouched(Outcome::BuildFailed, "build-failed", error.to_string());
            }
            None => host.untouched(
                Outcome::BuildFailed,
                "build-failed",
                "it was neither built nor failed".to_string(),
            ),
        }
    }
}

/// Drives each wave in turn, then its restarts, then each host's `afterHost` hooks.
fn drive_waves(
    global: &Global,
    options: &DeployOptions,
    session: &Session,
    runner: &Runner,
    runs: &mut [HostRun],
) {
    let out_palette = Palette::stdout(global.color);
    let mut failed_wave: Option<i64> = None;
    let mut asking = restarts::Asking::new(options);
    let spared: Vec<bool> = runs.iter().map(|host| asking.may_spare(host)).collect();
    let mut start = 0;
    while start < runs.len() {
        let wave = runs[start].reached.host.deploy.wave;
        let end = start
            + runs[start..]
                .iter()
                .take_while(|host| host.reached.host.deploy.wave == wave)
                .count();
        let hosts = &mut runs[start..end];
        let first = start;
        start = end;
        if interrupt::interrupted() || (failed_wave.is_some() && !options.keep_going) {
            let why = match failed_wave {
                Some(failed) if !interrupt::interrupted() => format!("wave {failed} failed"),
                _ => "the run was interrupted".to_string(),
            };
            for host in hosts.iter_mut().filter(|host| host.settled.is_none()) {
                host.untouched(Outcome::Skipped, "skipped", why.clone());
                finish_host_job(host);
            }
        } else {
            drive_wave(options, session, runner, hosts);
            let mut lost: Option<String> = None;
            for index in 0..hosts.len() {
                let host = &mut hosts[index];
                let later = spared[first + index + 1..].contains(&true);
                let lost_here = lost.as_deref();
                restarts::restart_host(global, &mut asking, session, host, lost_here, later);
                host.note_standing();
                if host.restart == RestartStep::Failed && !options.keep_going {
                    lost = lost.or_else(|| Some(host.name().to_string()));
                }
                // Checks that stay down end the answer for all, so they come before the next host.
                if asking.all() {
                    settle(&mut asking, session, &mut hosts[..=index]);
                }
            }
            settle(&mut asking, session, hosts);
        }
        for host in hosts.iter_mut() {
            let outcome = host.outcome();
            if global.json {
                ui::println_out(&report::host_json(&outcome));
            } else if !out_palette.styled || !std::io::stdout().is_terminal() {
                let _pause = PauseGuard::acquire();
                ui::println_out(&ending::log_line(&outcome));
            }
            if global.json || !out_palette.styled {
                left::reported(host.name());
            }
            let value = serde_json::to_value(&outcome).ok();
            // A failing afterHost hook only warns.
            let _ = runner.run(
                Point::AfterHost,
                Some(&host.hook_host()),
                host.new.as_deref(),
                value,
            );
            session.finish(host.name());
        }
        if hosts.iter().any(HostRun::failed) {
            failed_wave = failed_wave.or(Some(wave));
        }
    }
}

/// Waits for the checks of the hosts that have not ended yet, from one moment for all of them: their
/// services start side by side.
fn settle(asking: &mut restarts::Asking, session: &Session, hosts: &mut [HostRun]) {
    let since = Instant::now();
    for host in hosts.iter_mut().filter(|host| !host.row_ended) {
        restarts::settle_host(asking, session, host, since);
        finish_host_job(host);
    }
}

fn finish_host_job(host: &mut HostRun) {
    if std::mem::replace(&mut host.row_ended, true) {
        return;
    }
    host.note_standing();
    let outcome = host.outcome();
    let cause = outcome.details.first().map(String::as_str);
    host.job.end(Ending::of(&outcome), cause);
}

/// Runs `beforeActivate` and the trial of each built host of one wave, up to `--parallel` at a
/// time.
fn drive_wave(options: &DeployOptions, session: &Session, runner: &Runner, hosts: &mut [HostRun]) {
    let ready: Vec<&mut HostRun> = hosts
        .iter_mut()
        .filter(|host| host.settled.is_none())
        .collect();
    let workers = usize::try_from(options.parallel).unwrap_or(1);
    parallel::map(ready, workers, |host| {
        activate(options, session, runner, host);
    });
}

fn activate(options: &DeployOptions, session: &Session, runner: &Runner, host: &mut HostRun) {
    if interrupt::interrupted() {
        host.untouched(
            Outcome::Skipped,
            "skipped",
            "the run was interrupted".into(),
        );
        return;
    }
    let Some(new) = host.new.clone() else {
        host.untouched(
            Outcome::BuildFailed,
            "build-failed",
            "no system was built".into(),
        );
        return;
    };
    host.job.message("running its beforeActivate hooks");
    if let Err(error) = runner.run(
        Point::BeforeActivate,
        Some(&host.hook_host()),
        Some(&new),
        None,
    ) {
        host.stopped_by_hook(&error);
        return;
    }
    let trial = Trial {
        session,
        programs: runner.programs,
        host: &host.reached.host,
        address: &host.reached.target.address,
        new: &new,
        progress: &host.job,
        confirm_sent: Cell::new(false),
    };
    host.settled = Some(trial.drive(options.goal));
    host.note_standing();
}
