//! `belay switch`, and `build` and `rollback` without a host: the machine belay runs on.
//!
//! No SSH and no `belaySettings`: a switch of one's own machine needs neither, and an installed
//! belay that is older than the flake can still install the newer one. The trial itself is the
//! engine's, run by the installed `belay-host local` through one sudo call. So the trial goes on
//! and settles when belay ends, and only Ctrl-C undoes it.

mod activation;
pub mod generations;
mod helper;
mod live;
mod outcome;
mod show;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use belay_protocol::{Phase, Report, exit};
use serde::Deserialize;

use crate::cli::{DeployGoal, Global, LocalBuild, SwitchOptions};
use crate::drive::words::phase;
use crate::error::{Error, Result};
use crate::hooks::{self, RunDir};
use crate::inventory::Source;
use crate::left::{self, Standing};
use crate::reach::ENGINE;
use crate::report::next::Typed;
use crate::source::{Flake, Place};
use crate::ui::{self, Palette};
use crate::ui::{errln, notice};
use crate::{engine, interrupt, restart, setup, terminal};

use generations::{Generation, HostContext, Profile};
pub use helper::root_command;
use live::{Live, Wait};
use outcome::Attempt;

const CURRENT: &str = "/run/current-system";

/// A build this long is one that the operator walks away from.
const LONG_BUILD: Duration = Duration::from_secs(60);

/// `belay switch`.
pub fn switch(global: &Global, options: &SwitchOptions) -> Result<i32> {
    interrupt::only_ctrl_c()?;
    if options.ask && (global.non_interactive || !terminal::present()) {
        return Err(Error::refused(
            "`--ask` needs a terminal to ask on; nothing was built",
        ));
    }
    let helper = helper::installed()?;
    let found = idle(&helper)?;
    before(global, || folder(&global.source))?;
    let run_dir = RunDir::create(&hooks::run_id())?;
    let host = host_name(&options.build)?;
    let built = show::build(global, &host, &options.build, &run_dir)?;
    let system = &built.system;
    let runs = found.as_ref().is_some_and(|found| found.running == *system);
    if runs && Palette::stdout(global.color).styled {
        let check = if nix::unistd::geteuid().is_root() {
            "checking"
        } else {
            "sudo is for checking"
        };
        ui::println_out(&format!(
            "  {} runs already; {check} that it also boots next",
            Profile::now().short(system)
        ));
    } else {
        show::changes(global, system);
    }
    let typed = Typed::now();
    let goal = match options.goal {
        DeployGoal::Switch => &[][..],
        DeployGoal::Boot => &["--goal", "boot"],
    };
    let attempt = Attempt {
        system,
        goal: options.goal,
        way_out: show::plain_switch(&global.source, &host, options.goal, &options.build.nix_args),
        at_next_boot: typed.switch_again(&["--goal", "boot"]),
        again: typed.switch_again(goal),
        back_to: None,
        owed_before: found.and_then(|found| found.restart),
    };
    if !Path::new(system).join("bin/belay-host").exists() {
        return Err(Error::refused(format!(
            "{host}'s system has no belay engine (`belay.enable`), so belay cannot try it; nothing \
             changed. To switch without belay:\n  {}",
            attempt.way_out
        )));
    }
    if built.took >= LONG_BUILD && !global.non_interactive && terminal::present() {
        // Before whichever question comes first: belay's own, or sudo's, which gives up after a while.
        let _ = calm_io::stderr!("{}", restart::BELL);
    }
    let question = match options.goal {
        DeployGoal::Switch => "Switch to this system now?",
        DeployGoal::Boot => "Use this system from the next boot on?",
    };
    if options.ask && !terminal::yes(question) {
        interrupt::check()?;
        return Err(Error::declined("not switched; nothing changed"));
    }
    activate(global, &helper, &attempt)
}

/// `belay build` of this machine's system. Changes nothing.
pub fn build(global: &Global, options: &LocalBuild) -> Result<i32> {
    let run_dir = RunDir::create(&hooks::run_id())?;
    let host = host_name(options)?;
    let built = show::build(global, &host, options, &run_dir)?;
    show::changes(global, &built.system);
    ui::println_out(&built.system);
    let palette = Palette::stderr(global.color);
    if palette.styled {
        errln!(
            "to switch: {}",
            palette.bold(&Typed::now().switch_again(&[]))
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
    helper::status(Path::new(ENGINE))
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
    let helper = helper::installed()?;
    let found = helper::status(&helper)?;
    if let Some(trial) = engine::open_trial(&found) {
        if to.is_some() || pick {
            return Err(Error::refused(
                "a switch still runs here; undo it with `belay rollback`, or wait for it, and then \
                 name the generation",
            ));
        }
        left::set(&this_host()?, Standing::told_to_roll_back(trial));
        let live = helper::shows_live(global).then(|| Live::new(Wait::Undo, trial.old.clone()));
        let again = Typed::now().rollback_here(None);
        let ran = helper::as_root(global, &helper, &["undo"], live, &again)?;
        return outcome::tell_undone(&ran, &Profile::now(), Palette::stdout(global.color));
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
    describe(&all, &found, target, Palette::stdout(global.color));
    show::changes(global, &target.system);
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
        again: Typed::now().rollback_here(chosen_to),
        back_to: Some(target.number),
        owed_before: found.restart.clone(),
    };
    activate(global, &helper, &attempt)
}

/// Says what runs, how the last trial ended, and what the rollback would start.
fn describe(all: &[Generation], found: &Report, target: &Generation, palette: Palette) {
    let runs = all
        .iter()
        .rev()
        .find(|generation| generation.system == found.running);
    let undone = found
        .trial
        .as_ref()
        .filter(|trial| trial.phase == Phase::RolledBack);
    if palette.styled {
        let row = |label: &str, text: &str| {
            let label = palette.bold(&format!("{label:<12}"));
            ui::println_out(&format!("  {label}  {text}"));
        };
        row(
            "runs now",
            &runs.map_or_else(
                || format!("{} (no generation)", found.running),
                Generation::brief,
            ),
        );
        if undone.is_some() {
            row("last switch", "already rolled back");
        }
        row("goes back to", &target.brief());
        return;
    }
    let runs = runs.map_or_else(
        || format!("{} (no generation)", found.running),
        Generation::describe,
    );
    ui::println_out(&format!("runs now:    {runs}"));
    if let Some(trial) = undone {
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
    let palette = Palette::stderr(global.color);
    let live = helper::shows_live(global).then(|| {
        let running = std::fs::canonicalize(CURRENT).map_or_else(
            |_| CURRENT.to_string(),
            |system| system.to_string_lossy().into_owned(),
        );
        let wait = match attempt.goal {
            DeployGoal::Switch => Wait::Trial {
                undoes: running != attempt.system,
            },
            DeployGoal::Boot => Wait::NextBoot,
        };
        Live::new(wait, running)
    });
    if live.is_none() && palette.styled {
        let step = match attempt.goal {
            DeployGoal::Switch => "Switching in a trial (Ctrl-C rolls back)",
            DeployGoal::Boot => "Installing for the next boot",
        };
        errln!("{}", palette.step_heading(step));
    }
    let arguments = ["switch", "--system", attempt.system, "--goal", goal];
    // It rolls back at the first Ctrl-C, and stops waiting for that at the second.
    interrupt::leave_second_to_child();
    let ran = helper::as_root(global, helper, &arguments, live, &attempt.again)?;
    outcome::tell(
        &ran,
        attempt,
        &Profile::now(),
        Palette::stdout(global.color),
    )
}

/// This machine's state while no trial runs here; `None` when it cannot be read, which the engine then
/// tells. Refuses early, because the engine would only refuse after the build.
fn idle(helper: &Path) -> Result<Option<Report>> {
    let Ok(report) = helper::status(helper) else {
        return Ok(None);
    };
    let Some(trial) = engine::open_trial(&report) else {
        return Ok(Some(report));
    };
    Err(Error::refused(format!(
        "another switch still runs here ({}); wait for it (`belay status`), or undo it with `belay \
         rollback`",
        phase(trial)
    )))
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
