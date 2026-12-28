//! `belay switch`, and `build` and `rollback` without a host: the machine belay runs on.
//!
//! No SSH and no `belaySettings`: a switch of one's own machine needs neither, and an installed
//! belay that is older than the flake can still install the newer one. The trial itself is the
//! engine's, run by the installed `belay-host local` through one sudo call. So the trial goes on
//! and settles when belay ends, and only Ctrl-C undoes it.

pub mod generations;
mod outcome;
mod show;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime};

use belay_protocol::{Phase, Report, exit};
use serde::Deserialize;

use crate::cli::{DeployGoal, Global, LocalBuild, SwitchOptions};
use crate::error::{Error, Result};
use crate::hooks::{self, RunDir};
use crate::inventory::Source;
use crate::left::{self, Standing};
use crate::reach::ENGINE;
use crate::source::{Flake, Place};
use crate::ui::{self, Palette};
use crate::ui::{errln, notice};
use crate::{engine, interrupt, setup, terminal};

use generations::{Generation, HostContext, Profile};
use outcome::Attempt;

const CURRENT: &str = "/run/current-system";

/// `belay switch`.
pub fn switch(global: &Global, options: &SwitchOptions) -> Result<i32> {
    let started = Instant::now();
    let err_palette = Palette::stderr(global.color);
    interrupt::only_ctrl_c()?;
    if options.ask && (global.non_interactive || !terminal::present()) {
        return Err(Error::refused(
            "`--ask` needs a terminal to ask on; nothing was built",
        ));
    }
    let helper = helper()?;
    refuse_while_pending(&helper)?;
    before(global, || folder(&global.source))?;
    let run_dir = RunDir::create(&hooks::run_id())?;
    let host = host_name(&options.build)?;
    heading(err_palette, &format!("Building configuration `{host}`"));
    let system = show::build(
        &global.source,
        &host,
        &options.build.nix_args,
        &run_dir,
        global.color,
        global.verbose > 0,
    )?;
    heading(err_palette, "Package changes");
    show::diff(
        Path::new(CURRENT),
        &system,
        global.verbose > 0,
        Palette::stdout(global.color),
    );
    let attempt = Attempt {
        system: &system,
        goal: options.goal,
        way_out: show::plain_switch(&global.source, &host, options.goal, &options.build.nix_args),
        at_next_boot: "belay switch --goal boot".to_string(),
    };
    if !Path::new(&system).join("bin/belay-host").exists() {
        return Err(Error::refused(format!(
            "{host}'s system has no belay engine (`belay.enable`), so belay cannot try it; nothing \
             changed. To switch without belay:\n  {}",
            attempt.way_out
        )));
    }
    let question = match options.goal {
        DeployGoal::Switch => "Switch to this system now?",
        DeployGoal::Boot => "Use this system from the next boot on?",
    };
    if options.ask && !terminal::yes(question) {
        interrupt::check()?;
        return Err(Error::declined("not switched; nothing changed"));
    }
    let step = match options.goal {
        DeployGoal::Switch => "Switching in a trial (Ctrl-C rolls back)",
        DeployGoal::Boot => "Installing for the next boot",
    };
    heading(err_palette, step);
    let code = activate(global, &helper, &attempt)?;
    if err_palette.styled && code == exit::OK {
        errln!(
            "{}",
            err_palette.dim(&format!(
                "finished in {}",
                ui::format_duration(started.elapsed())
            ))
        );
    }
    Ok(code)
}

/// Names the step that starts now, on a terminal only.
fn heading(palette: Palette, step: &str) {
    if palette.styled {
        errln!("{}", palette.step_heading(step));
    }
}

/// `belay build` of this machine's system. Changes nothing.
pub fn build(global: &Global, options: &LocalBuild) -> Result<i32> {
    let started = Instant::now();
    let err_palette = Palette::stderr(global.color);
    let run_dir = RunDir::create(&hooks::run_id())?;
    let host = host_name(options)?;
    heading(err_palette, &format!("Building configuration `{host}`"));
    let system = show::build(
        &global.source,
        &host,
        &options.nix_args,
        &run_dir,
        global.color,
        global.verbose > 0,
    )?;
    heading(err_palette, "Package changes");
    show::diff(
        Path::new(CURRENT),
        &system,
        global.verbose > 0,
        Palette::stdout(global.color),
    );
    ui::println_out(&system);
    if err_palette.styled {
        errln!(
            "{}",
            err_palette.dim(&format!(
                "built in {} · to switch: belay switch",
                ui::format_duration(started.elapsed())
            ))
        );
    }
    Ok(exit::OK)
}

/// `belay generations`: lists this machine's NixOS generations without sudo or a flake.
pub fn generations(global: &Global) -> Result<i32> {
    let (all, current) = generations::read()?;
    let report = own_report().ok();
    let context = HostContext::from_report(report.as_ref());
    if global.json {
        ui::println_out(&generations::render_json(&all, current, &context));
    } else {
        let palette = Palette::stdout(global.color);
        ui::print_out(&generations::render_table(
            &all,
            current,
            &context,
            SystemTime::now(),
            palette,
        ));
        if palette.styled && all.len() > 1 {
            ui::println_out(
                "to go back to one of them: belay rollback --to GEN, or belay rollback --pick",
            );
        }
    }
    Ok(exit::OK)
}

/// This machine's name when its running system is on belay, so its commands reach it without SSH.
pub fn here() -> Result<Option<String>> {
    if Path::new(ENGINE).exists() {
        this_host().map(Some)
    } else {
        Ok(None)
    }
}

/// This machine's state, from its running system's engine as on every other host. Needs no root.
pub fn own_report() -> Result<Report> {
    status(Path::new(ENGINE))
}

/// `belay rollback` of this machine: undoes the trial that runs, or goes back to the system
/// before the current one, or to the generation `to` (or lets the operator pick interactively).
pub fn rollback(
    global: &Global,
    source: Option<&Source>,
    to: Option<u64>,
    pick: bool,
) -> Result<i32> {
    interrupt::only_ctrl_c()?;
    let helper = helper()?;
    let found = status(&helper)?;
    if let Some(trial) = engine::open_trial(&found) {
        if to.is_some() || pick {
            return Err(Error::refused(
                "a switch still runs here; undo it with `belay rollback`, or wait for it, and then \
                 name the generation",
            ));
        }
        left::set(&this_host()?, Standing::told_to_roll_back(trial));
        let (code, report) = as_root(global, &helper, &["undo"])?;
        return outcome::tell_undone(
            code,
            report.as_ref(),
            &Profile::now(),
            Palette::stdout(global.color),
        );
    }
    let (all, current) = generations::read()?;
    let chosen_to = if pick {
        if global.non_interactive || !terminal::present() {
            return Err(Error::refused(
                "`--pick` needs an interactive terminal; pass `--to <GEN>` instead",
            ));
        }
        let context = HostContext::from_report(Some(&found));
        Some(generations::pick_interactive(&all, current, &context)?)
    } else {
        to
    };
    let staged = found.boot.as_ref().and_then(|boot| boot.staged.as_deref());
    let target = generations::choose(&all, current, &found.running, staged, chosen_to)?;
    let plain = generations::plain_rollback(target, "switch");
    if !Path::new(&target.system).join("bin/belay-host").exists() {
        return Err(Error::refused(format!(
            "generation {} has no belay engine, so belay cannot try it; go back without belay:\n  \
             {plain}",
            target.number
        )));
    }
    if chosen_to.is_none() && (global.non_interactive || !terminal::present()) {
        return Err(Error::refused(format!(
            "no terminal to ask on; pass `--to {}` to go back without a question",
            target.number
        )));
    }
    describe(&all, &found, target);
    show::diff(
        Path::new(CURRENT),
        &target.system,
        global.verbose > 0,
        Palette::stdout(global.color),
    );
    if chosen_to.is_none() && !terminal::yes(&format!("Go back to generation {}?", target.number)) {
        interrupt::check()?;
        return Err(Error::declined("not going back; nothing changed"));
    }
    // A broken flake is a reason to go back, so it only costs the steps their folder.
    before(global, || {
        source.map_or(Ok(None), folder).or_else(|error| {
            interrupt::check()?;
            notice!(
                Warning,
                None,
                "warning: {error}; `belay.switch.before` runs in this folder instead"
            );
            Ok(None)
        })
    })?;
    let attempt = Attempt {
        system: &target.system,
        // What runs already needs no trial, only the next boot back. A trial would be undone by
        // activating the boot default, which may never have run.
        goal: if target.system == found.running {
            DeployGoal::Boot
        } else {
            DeployGoal::Switch
        },
        way_out: plain,
        at_next_boot: generations::plain_rollback(target, "boot"),
    };
    activate(global, &helper, &attempt)
}

/// Says what runs, how the last trial ended, and what the rollback would start.
fn describe(all: &[Generation], found: &Report, target: &Generation) {
    let runs = all
        .iter()
        .rev()
        .find(|generation| generation.system == found.running)
        .map_or_else(
            || format!("{} (no generation)", found.running),
            Generation::describe,
        );
    ui::println_out(&format!("runs now:    {runs}"));
    if let Some(trial) = &found.trial
        && trial.phase == Phase::RolledBack
    {
        ui::println_out(&format!(
            "last switch: to {}, already rolled back (trial {})",
            trial.new, trial.id
        ));
    }
    ui::println_out(&format!("goes back to {}", target.describe()));
}

/// Runs the trial and says how it ended.
fn activate(global: &Global, helper: &Path, attempt: &Attempt) -> Result<i32> {
    let goal = match attempt.goal {
        DeployGoal::Switch => "switch",
        DeployGoal::Boot => "boot",
    };
    let arguments = ["switch", "--system", attempt.system, "--goal", goal];
    // It rolls back at the first Ctrl-C, and stops waiting for that at the second.
    interrupt::leave_second_to_child();
    let (code, report) = as_root(global, helper, &arguments)?;
    outcome::tell(
        code,
        report.as_ref(),
        attempt,
        &Profile::now(),
        Palette::stdout(global.color),
    )
}

/// `program` as root on this machine, through sudo when belay does not run as root, and which of the two
/// to name in messages.
pub fn root_command(global: &Global, program: &Path) -> (Command, &'static str) {
    if nix::unistd::geteuid().is_root() {
        return (Command::new(program), "belay-host");
    }
    let mut sudo = Command::new("sudo");
    if global.non_interactive {
        sudo.arg("--non-interactive");
    }
    sudo.arg("--").arg(program);
    (sudo, "sudo")
}

/// Runs `belay-host local …` as root. sudo asks for its password on the terminal; the trial's
/// journal goes to stderr.
fn as_root(global: &Global, helper: &Path, arguments: &[&str]) -> Result<(i32, Option<Report>)> {
    let (mut command, label) = root_command(global, helper);
    // The last moment at which Ctrl-C needs no undo: sudo may not ask for a password.
    interrupt::check()?;
    let output = command
        .arg("local")
        .args(arguments)
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|child| child.wait_with_output())
        .map_err(|source| {
            Error::refused(format!("cannot run `{label}`; nothing changed")).with_source(source)
        })?;
    let report = Report::last_in(&String::from_utf8_lossy(&output.stdout));
    let code = output.status.code().unwrap_or(exit::NEEDS_HUMAN);
    if report.is_none() && label == "sudo" && code == exit::FAILED {
        // The helper never exits 1 without a report, so this is sudo's own refusal.
        interrupt::check()?;
        return Err(Error::refused(
            "sudo did not run the switch; nothing changed",
        ));
    }
    Ok((code, report))
}

/// The installed `belay-host` beside this program. Root runs it, so it must be one that only Nix
/// can write.
fn helper() -> Result<PathBuf> {
    let own = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|source| Error::failed("cannot find belay's own path").with_source(source))?;
    let helper = own.with_file_name("belay-host");
    if !own.starts_with("/nix/store") || !helper.exists() {
        return Err(Error::refused(format!(
            "switching this machine needs a belay from the Nix store; this one is {}",
            own.display()
        )));
    }
    Ok(helper)
}

/// This machine's state, from the installed engine.
fn status(helper: &Path) -> Result<Report> {
    let output = Command::new(helper)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .output()
        .map_err(|source| {
            Error::failed(format!("cannot run {}", helper.display())).with_source(source)
        })?;
    Report::last_in(&String::from_utf8_lossy(&output.stdout)).ok_or_else(|| {
        Error::failed(format!(
            "cannot read this machine's state: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    })
}

/// Refuses early, because the engine would only refuse after the build.
fn refuse_while_pending(helper: &Path) -> Result<()> {
    if status(helper).is_ok_and(|report| engine::open_trial(&report).is_some()) {
        return Err(Error::refused(
            "another switch still runs here; wait for it (`belay status`), or undo it with `belay \
             rollback`",
        ));
    }
    Ok(())
}

fn this_host() -> Result<String> {
    let path = "/proc/sys/kernel/hostname";
    std::fs::read_to_string(path)
        .map(|name| name.trim().to_string())
        .map_err(|source| Error::failed(format!("cannot read {path}")).with_source(source))
}

fn host_name(options: &LocalBuild) -> Result<String> {
    options.host.clone().map_or_else(this_host, Ok)
}

/// One of `belay.switch.before`, as the system's `belay.json` lists them.
#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Step {
    name: String,
    command: Vec<String>,
}

/// The running system's steps; none on a system without belay, or with an older one.
fn steps(belay_json: &Path) -> Result<Vec<Step>> {
    #[derive(Deserialize)]
    struct Config {
        #[serde(rename = "switchBefore", default)]
        switch_before: Vec<Step>,
    }
    let unreadable = || Error::failed(format!("cannot read {}", belay_json.display()));
    let text = match std::fs::read_to_string(belay_json) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(unreadable().with_source(source)),
    };
    let config: Config =
        serde_json::from_str(&text).map_err(|source| unreadable().with_source(source))?;
    Ok(config.switch_before)
}

/// Runs the running system's `belay.switch.before` steps as the caller, on the terminal, in the
/// flake's folder, or in the current one when there is none. `folder` is asked only for a step.
fn before(global: &Global, folder: impl FnOnce() -> Result<Option<PathBuf>>) -> Result<()> {
    let steps = steps(&Path::new(CURRENT).join("belay.json"))?;
    if steps.is_empty() {
        return Ok(());
    }
    let folder = folder()?;
    for Step { name, command } in steps {
        interrupt::check()?;
        let Some((program, arguments)) = command.split_first() else {
            continue;
        };
        let mut command = Command::new(program);
        command.args(arguments);
        if global.non_interactive {
            command.stdin(Stdio::null());
        }
        if let Some(folder) = &folder {
            command.current_dir(folder).env("PWD", folder);
        }
        let status = command.status().map_err(|source| {
            Error::failed(format!(
                "`belay.switch.before.{name}` cannot run `{program}`; nothing changed"
            ))
            .with_source(source)
        })?;
        interrupt::check()?;
        if !status.success() {
            return Err(Error::failed(format!(
                "`belay.switch.before.{name}` stopped the switch ({status}); nothing changed"
            )));
        }
    }
    Ok(())
}

/// The absolute folder of a source on this machine; a remote flake has none.
fn folder(source: &Source) -> Result<Option<PathBuf>> {
    let folder = match source {
        Source::File { path, .. } => Some(setup::folder_of(path)),
        Source::Flake(_) | Source::Commit(_) => Flake::of(source)?
            .filter(|flake| !matches!(flake.place, Place::Remote { .. }))
            .map(|flake| flake.folder())
            .transpose()?,
    };
    folder
        .map(|folder| {
            std::fs::canonicalize(&folder).map_err(|source| {
                Error::failed(format!("cannot open {}", folder.display())).with_source(source)
            })
        })
        .transpose()
}

#[cfg(test)]
mod tests;
