//! `belay`: deploys NixOS hosts through the on-host engine's trial.

mod build;
mod check;
mod child;
mod cli;
mod commands;
mod doctor;
mod drive;
mod engine;
mod error;
mod exec;
mod hooks;
mod interrupt;
mod inventory;
mod left;
mod local;
mod nix_ui;
mod parallel;
mod programs;
mod reach;
mod report;
mod restart;
mod root;
mod run;
mod session;
mod settings;
mod settle;
mod setup;
mod snapshot;
mod source;
mod ssh;
mod status;
mod sudo;
mod terminal;
mod ui;

use std::collections::BTreeMap;

use belay_protocol::exit;

use crate::cli::{Cli, Command, Global};
use crate::error::{Error, Result};
use crate::inventory::{Selection, Source};
use crate::reach::{Reach, Reached};
use crate::report::BuildRow;
use crate::setup::{OnDemand, Setup};
use crate::ui::notice;
use crate::ui::{ColorMode, Palette};

fn main() {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some(reply) = cli::handle_protocol_requests(&raw_args) {
        ui::print_out(&reply);
        return;
    }
    if raw_args.is_empty() {
        let help = cli::render_help(None, false, Palette::stderr(ColorMode::Auto));
        let _ = calm_io::stderr!("{help}");
        std::process::exit(exit::USAGE);
    }
    let color = cli::extract_color_os(&raw_args);
    let json = cli::asks_for_json(&raw_args);
    ui::progress::allow(color, json);
    let result = sudo::protect_process()
        .and_then(|()| interrupt::install())
        .and_then(|()| interrupt::on_second(move || leave(color, json), give_up))
        .and_then(|()| run(raw_args));
    let code = match &result {
        // A host that needs a human does so also after a Ctrl-C.
        Ok(exit::NEEDS_HUMAN) => exit::NEEDS_HUMAN,
        // Ctrl-C also ends the programs belay runs, and their failures are its consequence.
        _ if interrupt::interrupted() => exit::INTERRUPTED,
        Ok(code) => *code,
        Err(error) => error.exit,
    };
    if let Err(error) = &result {
        tell(error, code, color, json);
    }
    std::process::exit(code);
}

fn tell(error: &Error, code: i32, color: ColorMode, json: bool) {
    let _ = calm_io::stderr!("{}", error.render(Palette::stderr(color)));
    if json {
        ui::println_out(&error.json(code));
    }
}

/// Ends belay at a second Ctrl-C, whatever it waits for. The calls to the hosts go on without it, so a
/// rollback that a host was just told to do still reaches it.
fn leave(color: ColorMode, json: bool) {
    let error = left::error();
    let code = error.exit;
    ui::patiently(move || {
        ui::screen::leave();
        ui::progress::leave();
        tell(&error, code, color, json);
    });
    hooks::RunDir::remove_all();
    std::process::exit(code);
}

/// Ends belay without a word, because its stdout or stderr is stuck. What it started goes on by itself, and
/// may need the run's folder, whose link keeps a system that is being installed from garbage collection.
fn give_up() {
    std::process::exit(exit::INTERRUPTED);
}

fn run(raw_args: Vec<std::ffi::OsString>) -> Result<i32> {
    let args = raw_args
        .into_iter()
        .map(|arg| {
            arg.into_string()
                .map_err(|arg| Error::usage(format!("argument {arg:?} is not valid UTF-8")))
        })
        .collect::<Result<Vec<String>>>()?;
    let here = local::here()?;
    let here = here.as_deref();
    let Cli {
        source_given,
        mut global,
        command,
    } = cli::parse(&args, here)?;
    match command {
        Command::Help { topic, long } => {
            ui::print_out(&cli::render_help(
                topic.as_deref(),
                long,
                Palette::stdout(global.color),
            ));
            return Ok(exit::OK);
        }
        Command::Version => {
            ui::println_out(&format!(
                "belay {} (protocol {})",
                env!("CARGO_PKG_VERSION"),
                belay_protocol::PROTOCOL
            ));
            return Ok(exit::OK);
        }
        Command::Completions(options) => {
            options
                .into_usage()
                .run_split("belay", &mut std::io::stdout(), &mut std::io::stderr())
                .map_err(|err| Error::failed(format!("cannot generate completions: {err}")))?;
            return Ok(exit::OK);
        }
        _ => {}
    }
    let reads_flake = match &command {
        // Inside a hook it goes through the running deploy.
        Command::Exec { .. } => std::env::var_os(exec::ENV).is_none(),
        Command::Status { selection, .. } => !status::only_here(selection, here),
        Command::Help { .. }
        | Command::Version
        | Command::Completions(_)
        | Command::Generations
        | Command::CheckHere => false,
        _ => true,
    };
    let mut source_known = source_given;
    if !source_given && reads_flake {
        let cwd = std::env::current_dir().ok();
        let variable = std::env::var_os(source::FLAKE_ENV).filter(|value| !value.is_empty());
        // A wrong name is a mistake to report, unlike a machine without a flake.
        let flake_named = variable.is_some();
        let found = source::default_source(
            variable.as_deref(),
            cwd.as_deref().and_then(source::flake_above),
        );
        match (found, &command) {
            (Ok((source, note)), _) => {
                if let Some(note) = note {
                    notice!(Info, None, "{note}");
                }
                global.source = source;
                source_known = true;
            }
            // Only the folder of its `belay.switch.before` steps comes from the flake.
            (Err(_), Command::RollbackHere { .. }) => {}
            (Err(error), Command::Status { selection, .. })
                if here.is_some() && selection.selectors.is_empty() && !flake_named =>
            {
                notice!(Warning, None, "showing only this machine: {error}");
            }
            (Err(error), _) => return Err(error),
        }
    }
    let source = source_known.then_some(&global.source);
    match command {
        Command::Help { .. } | Command::Version | Command::Completions(_) => Ok(exit::OK),
        Command::Generations => local::generations(&global),
        Command::CheckHere => check::local(&global),
        Command::Check(selection) => check::remote(&global, &selection),
        Command::Switch(options) => local::switch(&global, &options),
        Command::BuildHere(options) => local::build(&global, &options),
        Command::RollbackHere { to, pick } => local::rollback(&global, source, to, pick),
        Command::Doctor(selection) => doctor::doctor(&global, &selection, here),
        Command::Plan { selection, diff } => plan(&global, &selection, diff),
        Command::Build(selection) => build(&global, &selection),
        Command::Deploy(selection, options) => run::deploy(&global, &selection, &options),
        Command::Status { selection, watch } => {
            status::show(&global, source, &selection, here, watch)
        }
        Command::Restart(selection, options) => commands::restart(&global, &selection, &options),
        Command::Confirm { host, address } => commands::confirm(&global, &host, address.as_deref()),
        Command::Rollback { host } => commands::rollback(&global, &host),
        Command::Exec {
            selection,
            sudo,
            argv,
        } => exec::exec(&global, &selection, sudo, &argv),
    }
}

/// Evaluates, selects and orders the hosts, then reaches each one (fresh SSH, its engine's
/// status, the trust probe). Changes nothing.
fn reach_selected(global: &Global, selection: &Selection, on_demand: &OnDemand) -> Result<Reach> {
    let hosts = inventory::selected(&global.source, selection)?;
    inventory::check_protocols(&global.source, &hosts)?;
    // The setup, not only the settings: Nix may have to build the signing key's file.
    let setup = on_demand.get(true)?;
    let ordered = inventory::in_wave_order(hosts);
    let operator = reach::operator(&setup.settings)?;
    reach::reach_all(&ordered, &operator, None, &BTreeMap::new())
}

/// Prints what a deploy would do: per host its wave, whether it changes the host, the address, build
/// side and reason, restart policy and current boot protection. A host that cannot be deployed now is
/// named below. Exit 1 when it cannot tell for a host what would change.
fn plan(global: &Global, selection: &Selection, diff: bool) -> Result<i32> {
    let on_demand = OnDemand::new(&global.source);
    let mut reach = reach_selected(global, selection, &on_demand)?;
    if reach.reached.is_empty() {
        reach.complete()?;
        return Ok(exit::OK);
    }
    let refused = std::mem::take(&mut reach.refused);
    let reached = reach.reached;
    let toplevels = build::known_or_say(
        deployed_source(global, on_demand.get(true)?),
        &names(&reached),
    );
    interrupt::check()?;
    let rows = report::plan::rows(&reached, &toplevels);
    if global.json {
        ui::println_out(&report::plan::json_line(&rows, &refused));
    } else {
        let palette = Palette::stdout(global.color);
        ui::print_out(&report::plan::render(
            &rows,
            refused.len(),
            global.verbose > 0,
            palette,
        ));
        if diff {
            nix_ui::print_plan_diffs(&reached, &toplevels, global.verbose > 0, true, palette);
        }
    }
    let palette = Palette::stderr(global.color);
    // Whether the count on the same terminal says that these are not in the plan.
    let counted =
        palette.styled && Palette::stdout(global.color).styled && !global.json && !rows.is_empty();
    for (host, error) in &refused {
        if counted {
            notice!(Warning, Some(host), "{error}");
        } else {
            let host = palette.styled.then_some(host.as_str());
            notice!(Warning, host, "not in this plan: {error}");
        }
    }
    let known = refused.is_empty() && rows.iter().all(|row| row.change.is_some());
    Ok(if known { exit::OK } else { exit::FAILED })
}

/// What a deploy started now would build: the source, or with `requireCommitted` its last commit.
fn deployed_source(global: &Global, setup: &Setup) -> Result<Source> {
    let committed = match &setup.flake {
        Some(flake) if setup.settings.require_committed => snapshot::last_commit(flake)?,
        _ => None,
    };
    Ok(committed.unwrap_or_else(|| global.source.clone()))
}

fn names(reached: &[Reached]) -> Vec<String> {
    reached
        .iter()
        .map(|reached| reached.host.name.clone())
        .collect()
}

/// Builds every selected host's system and puts it in the host's store. Activates nothing and
/// needs no sudo: copies and target builds run as the login user.
fn build(global: &Global, selection: &Selection) -> Result<i32> {
    let (reached, at_once) =
        reach_selected(global, selection, &OnDemand::new(&global.source))?.complete()?;
    let toplevels = build::evaluate(&global.source, &names(&reached));
    let mut results = build::build_and_copy(
        &reached,
        toplevels,
        at_once,
        global.color,
        global.verbose > 0,
    );
    let mut failed = false;
    let rows: Vec<BuildRow> = reached
        .iter()
        .map(|reached| {
            let name = &reached.host.name;
            let result = results.remove(name).unwrap_or_else(|| {
                Err(Error::failed(format!(
                    "{name} was neither built nor failed"
                )))
            });
            match result {
                Ok(built) => BuildRow {
                    host: name.clone(),
                    build: built.side.into(),
                    reason: built.reason,
                    toplevel: Some(built.toplevel),
                    error: None,
                },
                Err(error) => {
                    failed = true;
                    notice!(Error, Some(name), "{error}");
                    BuildRow {
                        host: name.clone(),
                        build: reached.build.side.into(),
                        reason: reached.build.reason.clone(),
                        toplevel: None,
                        error: Some(error.to_string()),
                    }
                }
            }
        })
        .collect();
    if global.json {
        ui::println_out(&report::build_json(&rows));
    } else {
        ui::print_out(&report::render_build(&rows, Palette::stdout(global.color)));
    }
    Ok(if failed { exit::FAILED } else { exit::OK })
}
