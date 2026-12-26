//! `belay deploy`, in this order: evaluate → fix the commit (`requireCommitted`) → `beforeRun` →
//! reach → credentials → `beforeBuild` → build and copy everything → per wave: `beforeActivate`,
//! the trial, the restart, the checks that do not decide → `afterHost` → summary → `afterRun`.
//!
//! A host refused, failed or rolled back fails its wave, and later waves are skipped unless
//! `--keep-going`. Ctrl-C tells every trial in flight to roll back, skips what has not started,
//! and ends the run with 130.

use std::sync::Mutex;
use std::time::Instant;

use crate::build;
use crate::cli::{DeployOptions, Global};
use crate::drive::{Driven, Trial};
use crate::engine;
use crate::error::{Error, Result};
use crate::hooks::{self, HookHost, Point, RunDir, Runner};
use crate::interrupt;
use crate::inventory::{self, BuildOn, Selection};
use crate::nix_ui;
use crate::parallel;
use crate::reach::{self, Reached};
use crate::report::{self, HostOutcome, Outcome, RestartStep};
use crate::restart::{self, Plan, Restarted};
use crate::session::Session;
use crate::settle;
use crate::setup::Setup;
use crate::snapshot::{self, Pinned, Snapshot};
use crate::source::Flake;
use crate::sudo::{self, Login};
use crate::terminal;
use crate::ui::errln;
use crate::ui::progress::{self, HostJob, SessionGuard, WaveJob};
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
        self.settled = Some(Driven {
            outcome,
            trial,
            report: None,
            message: Some(message),
        });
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
        let old = report
            .and_then(|report| Some(report.trial.as_ref()?.old.clone()))
            .or_else(|| Some(self.reached.engine.as_ref()?.running.clone()));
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
            None => "old",
        };
        let boots = match report.and_then(|report| report.boot_default.as_deref()) {
            Some(path) => name(path),
            None if in_doubt => "unknown",
            None if kept => "-",
            None => "old",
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
            message: settled.and_then(|settled| settled.message.clone()),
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
        terminal::pick_hosts(
            &all,
            "Select hosts to deploy",
            Palette::stderr(global.color),
        )?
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
        errln!(
            "belay: {} sets no belaySettings; using the defaults",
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
    let (reached, at_once) =
        reach::reach_all(&ordered, &operator, options.build_on, &options.addresses)?.complete()?;
    for host in &reached {
        session.reached(&host.host.name, host.target.clone());
    }
    let out_palette = Palette::stdout(global.color);
    let err_palette = Palette::stderr(global.color);
    if options.ask {
        confirm_plan(global, out_palette, pinned.as_ref(), &reached)?;
    }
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
            job: HostJob::noop(),
        })
        .collect();
    for host in &mut runs {
        if interrupt::interrupted() {
            break;
        }
        if let Err(error) = runner.run(Point::BeforeBuild, Some(&host.hook_host()), None, None) {
            errln!("belay: {}: {error}", host.name());
            host.untouched(Outcome::Refused, "refused", error.to_string());
        }
    }
    if !interrupt::interrupted() {
        build_all(global, pinned.as_ref(), at_once, &mut runs);
    }
    let mut progress_session = SessionGuard::start(global.color, global.json);
    drive_waves(global, options, &session, &runner, &mut runs);
    progress_session.finish();

    let outcomes: Vec<HostOutcome> = runs.iter().map(HostRun::outcome).collect();
    let code = report::exit_code(&outcomes, interrupt::interrupted());
    if global.json {
        ui::println_out(&report::summary_json(&outcomes, code));
    } else {
        if out_palette.styled {
            ui::println_out("");
        }
        ui::print_out(&report::render_summary_styled(&outcomes, out_palette));
        if err_palette.styled {
            errln!(
                "{}",
                err_palette.dim(&format!(
                    "finished in {}",
                    ui::format_duration(started.elapsed())
                ))
            );
        }
    }
    let summary = serde_json::json!({"hosts": outcomes, "exit": code});
    // A failing afterRun hook only warns.
    let _ = runner.run(Point::AfterRun, None, None, Some(summary));
    // The hosts are settled: a failing reminder only warns.
    if let Some(Err(error)) = snapshot.map(Snapshot::remind) {
        errln!("belay: warning: cannot tell which files changed during this run: {error}");
    }
    Ok(code)
}

/// Previews the rollout plan and asks the operator to confirm before building or activating.
fn confirm_plan(
    global: &Global,
    palette: Palette,
    pinned: Option<&Pinned>,
    reached: &[Reached],
) -> Result<()> {
    let names: Vec<String> = reached.iter().map(|r| r.host.name.clone()).collect();
    let source = pinned.map_or_else(|| Ok(global.source.clone()), Pinned::source);
    let toplevels = build::known_or_say(source, &names);
    interrupt::check()?;
    let rows = report::plan_rows(reached, &toplevels);
    ui::print_out(&report::render_plan_styled(&rows, palette));
    nix_ui::print_plan_diffs(reached, &toplevels, global.verbose > 0, false, palette);
    if !terminal::confirm("Proceed with deploy?", None, Palette::stderr(global.color)) {
        interrupt::check()?;
        return Err(Error::refused("deploy cancelled; nothing changed"));
    }
    Ok(())
}

/// Evaluates, builds and copies every host still in the run, from the `pinned` commit or else the
/// source as it is now; returns when all copies are done.
fn build_all(global: &Global, pinned: Option<&Pinned>, at_once: usize, runs: &mut [HostRun]) {
    let building: Vec<Reached> = runs
        .iter()
        .filter(|host| host.settled.is_none())
        .map(|host| host.reached.clone())
        .collect();
    if building.is_empty() {
        return;
    }
    let names: Vec<String> = building.iter().map(|host| host.host.name.clone()).collect();
    let source = pinned.map_or_else(|| Ok(global.source.clone()), Pinned::source);
    let mut results = match source {
        Ok(source) => {
            let toplevels = build::evaluate(&source, &names);
            build::build_and_copy(&building, toplevels, at_once, global.color)
        }
        Err(error) => names
            .iter()
            .map(|name| (name.clone(), Err(Error::failed(error.to_string()))))
            .collect(),
    };
    for host in runs.iter_mut().filter(|host| host.settled.is_none()) {
        match results.remove(host.name()) {
            Some(Ok(built)) => {
                host.build = report::word(&BuildOn::from(built.side));
                host.new = Some(built.toplevel);
            }
            Some(Err(error)) => {
                errln!("belay: {}: {error}", host.name());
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
    let err_palette = Palette::stderr(global.color);
    let mut earlier_failed = false;
    let mut start = 0;
    while start < runs.len() {
        let wave = runs[start].reached.host.deploy.wave;
        let end = start
            + runs[start..]
                .iter()
                .take_while(|host| host.reached.host.deploy.wave == wave)
                .count();
        let hosts = &mut runs[start..end];
        start = end;
        if interrupt::interrupted() || (earlier_failed && !options.keep_going) {
            let why = if interrupt::interrupted() {
                "the run was interrupted"
            } else {
                "an earlier wave failed"
            };
            for host in hosts.iter_mut().filter(|host| host.settled.is_none()) {
                host.untouched(Outcome::Skipped, "skipped", why.to_string());
            }
        } else {
            let wave_job = WaveJob::start(wave, hosts.len());
            if !global.json && err_palette.styled && !progress::is_active() {
                let wave_names: Vec<&str> = hosts.iter().map(HostRun::name).collect();
                errln!("{}", err_palette.wave_banner(wave, &wave_names));
            }
            for host in hosts.iter_mut() {
                let initial = if host.settled.is_some() {
                    "skipped"
                } else {
                    "queued"
                };
                host.job = wave_job.add_host(host.name(), initial);
            }
            drive_wave(options, session, runner, hosts, &wave_job);
            let mut lost: Option<String> = None;
            for host in hosts.iter_mut() {
                restart_host(global, options, session, host, lost.as_deref());
                if host.restart == RestartStep::Failed && !options.keep_going {
                    lost = lost.or_else(|| Some(host.name().to_string()));
                }
            }
            // From one moment for the whole wave: the hosts' services start side by side.
            let since = Instant::now();
            for host in hosts.iter_mut() {
                settle_host(session, host, since);
                finish_host_job(host);
            }
            wave_job.finish(hosts.iter().any(HostRun::failed));
        }
        for host in hosts.iter_mut() {
            let outcome = host.outcome();
            if global.json {
                ui::println_out(&report::host_json(&outcome));
            } else {
                let _pause = progress::PauseGuard::acquire();
                ui::println_out(&report::render_outcome_styled(&outcome, out_palette));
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
        earlier_failed |= hosts.iter().any(HostRun::failed);
    }
}

fn finish_host_job(host: &HostRun) {
    let outcome = host.outcome();
    match outcome.outcome {
        Outcome::Done => host.job.done(&outcome.trial),
        Outcome::RestartOwed => host.job.warn("done · restart needed"),
        Outcome::Refused | Outcome::Interrupted | Outcome::Skipped => host.job.warn(&outcome.trial),
        Outcome::RolledBack | Outcome::BuildFailed | Outcome::NeedsHuman => {
            host.job.fail(&outcome.trial)
        }
    }
}

/// Runs `beforeActivate` and the trial of each built host of one wave, up to `--parallel` at a
/// time.
fn drive_wave(
    options: &DeployOptions,
    session: &Session,
    runner: &Runner,
    hosts: &mut [HostRun],
    wave_job: &WaveJob,
) {
    let ready: Vec<&mut HostRun> = hosts
        .iter_mut()
        .filter(|host| host.settled.is_none())
        .collect();
    let workers = usize::try_from(options.parallel).unwrap_or(1);
    parallel::map(ready, workers, |host| {
        activate(options, session, runner, host);
        wave_job.host_settled();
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
    host.job.message("running beforeActivate hooks…");
    if let Err(error) = runner.run(
        Point::BeforeActivate,
        Some(&host.hook_host()),
        Some(&new),
        None,
    ) {
        progress::log_stderr(&format!("belay: {}: {error}", host.name()));
        host.untouched(Outcome::Refused, "refused", error.to_string());
        return;
    }
    let trial = Trial {
        session,
        programs: runner.programs,
        host: &host.reached.host,
        address: &host.reached.target.address,
        new: &new,
        progress: &host.job,
    };
    host.settled = Some(trial.drive(options.goal));
}

/// Handles the restart a kept host owes, after its wave settled. `lost` is a host of the wave that did
/// not come back from its own.
fn restart_host(
    global: &Global,
    options: &DeployOptions,
    session: &Session,
    host: &mut HostRun,
    lost: Option<&str>,
) {
    let Some(settled) = host.settled.as_mut() else {
        return;
    };
    let Some(report) = settled.report.clone() else {
        return;
    };
    if settled.outcome != Outcome::Done {
        return;
    }
    let config = &host.reached.host;
    let when = options.restart.unwrap_or(config.deploy.restart.when);
    let decision = match restart::plan(when, &report) {
        Plan::NotNeeded => None,
        Plan::Owed(why) => Some(Err(why)),
        Plan::Ask | Plan::Restart if interrupt::interrupted() => {
            Some(Err("interrupted".to_string()))
        }
        Plan::Ask | Plan::Restart if let Some(lost) = lost => {
            Some(Err(format!("{lost} did not come back from its restart")))
        }
        Plan::Ask if global.non_interactive => {
            Some(Err("not asked with --non-interactive".to_string()))
        }
        Plan::Ask if restart::ask(config, &report, Palette::stderr(global.color)) => Some(Ok(())),
        Plan::Ask => Some(Err("not restarted now".to_string())),
        Plan::Restart => Some(Ok(())),
    };
    let owed = |settled: &mut Driven, why: &str| {
        let reasons = report
            .restart
            .as_ref()
            .map(restart::why)
            .unwrap_or_default();
        settled.outcome = Outcome::RestartOwed;
        add_message(
            settled,
            &format!(
                "restart needed ({reasons}): {why}; restart with `belay restart {}`",
                config.name
            ),
        );
    };
    host.restart = match decision {
        None => RestartStep::None,
        Some(Err(why)) => {
            owed(settled, &why);
            RestartStep::Owed
        }
        Some(Ok(())) => {
            let system = host.new.as_deref().unwrap_or(engine::CURRENT);
            match restart::restart(session, config, system, &report, &host.job) {
                Restarted::Done(after) => {
                    settled.report = Some(after);
                    RestartStep::Done
                }
                Restarted::Refused(why) => {
                    owed(settled, &why);
                    RestartStep::Owed
                }
                Restarted::NeedsHuman(after, why) => {
                    settled.outcome = Outcome::NeedsHuman;
                    settled.report = after;
                    add_message(
                        settled,
                        &format!("{why}; see `belay status {}`", config.name),
                    );
                    RestartStep::Failed
                }
                Restarted::Interrupted(why) => {
                    settled.outcome = Outcome::Interrupted;
                    settled.report = None;
                    add_message(
                        settled,
                        &format!("{why}; see `belay status {}`", config.name),
                    );
                    RestartStep::Interrupted
                }
            }
        }
    };
}

/// Waits for the checks that do not decide, on a host where this run activated or booted the new
/// system.
fn settle_host(session: &Session, host: &mut HostRun, since: Instant) {
    let restarted = host.restart == RestartStep::Done;
    let Some(settled) = host.settled.as_mut() else {
        return;
    };
    let runs_new = matches!(settled.outcome, Outcome::Done | Outcome::RestartOwed)
        && (settled.trial == "kept" || restarted);
    if runs_new && let Some(warning) = settle::wait(session, &host.reached.host, since, &host.job) {
        add_message(settled, &warning);
    }
}

fn add_message(settled: &mut Driven, text: &str) {
    settled.message = Some(match settled.message.take() {
        Some(message) => format!("{message}; {text}"),
        None => text.to_string(),
    });
}
