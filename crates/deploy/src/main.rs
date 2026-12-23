//! `belay`: deploys NixOS hosts through the on-host engine's trial.

mod build;
mod cli;
mod commands;
mod drive;
mod engine;
mod error;
mod exec;
mod hooks;
mod interrupt;
mod inventory;
mod local;
mod programs;
mod reach;
mod report;
mod restart;
mod run;
mod session;
mod settings;
mod settle;
mod setup;
mod snapshot;
mod source;
mod ssh;
mod sudo;
mod terminal;

use std::collections::BTreeMap;

use belay_protocol::exit;

use crate::cli::{Cli, Command, Global};
use crate::error::{Error, Result};
use crate::inventory::Selection;
use crate::reach::Reached;
use crate::report::BuildRow;
use crate::setup::OnDemand;

fn main() {
    let code = match sudo::protect_process()
        .and_then(|()| interrupt::install())
        .and_then(|()| run())
    {
        Ok(code) => code,
        Err(error) => {
            eprintln!("belay: {error}");
            if error.exit == exit::USAGE {
                eprintln!("run `belay --help` for usage");
            }
            error.exit
        }
    };
    // Ctrl-C also ends the programs belay runs, and their failures are its consequence.
    std::process::exit(if interrupt::interrupted() {
        exit::INTERRUPTED
    } else {
        code
    });
}

fn run() -> Result<i32> {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|arg| Error::usage(format!("argument {arg:?} is not valid UTF-8")))
        })
        .collect::<Result<Vec<String>>>()?;
    let Cli {
        source_given,
        mut global,
        command,
    } = cli::parse(&args)?;
    if command == Command::Help {
        print!("{}", cli::USAGE);
        return Ok(exit::OK);
    }
    // `belay exec` inside a hook goes through the running deploy and reads no flake.
    let in_session =
        matches!(command, Command::Exec { .. }) && std::env::var_os(exec::ENV).is_some();
    let mut source_known = source_given;
    if !source_given && !in_session && command != Command::StatusHere {
        let here = std::env::current_dir().ok();
        let found = source::default_source(
            std::env::var_os(source::FLAKE_ENV).as_deref(),
            here.as_deref().and_then(source::flake_above),
        );
        match (found, &command) {
            (Ok((source, note)), _) => {
                if let Some(note) = note {
                    eprintln!("belay: {note}");
                }
                global.source = source;
                source_known = true;
            }
            // Only the folder of its `belay.switch.before` steps comes from the flake.
            (Err(_), Command::RollbackHere { .. }) => {}
            (Err(error), _) => return Err(error),
        }
    }
    match command {
        Command::Help => Ok(exit::OK),
        Command::Switch(options) => local::switch(&global, &options),
        Command::BuildHere(options) => local::build(&global, &options),
        Command::StatusHere => local::show_status(&global),
        Command::RollbackHere { to } => {
            local::rollback(&global, source_known.then_some(&global.source), to)
        }
        Command::Plan(selection) => plan(&global, &selection),
        Command::Build(selection) => build(&global, &selection),
        Command::Deploy(selection, options) => run::deploy(&global, &selection, &options),
        Command::Status(selection) => commands::status(&global, &selection),
        Command::Restart(selection) => commands::restart(&global, &selection),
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
fn reach_selected(global: &Global, selection: &Selection) -> Result<Vec<Reached>> {
    let hosts = inventory::selected(&global.source, selection)?;
    inventory::check_protocols(&global.source, &hosts)?;
    // The setup, not only the settings: Nix may have to build the signing key's file.
    let on_demand = OnDemand::new(&global.source);
    let setup = on_demand.get(true)?;
    let ordered = inventory::in_wave_order(hosts);
    let operator = reach::operator(&setup.settings)?;
    reach::reach_all(&ordered, &operator, None, &BTreeMap::new())
}

/// Prints what a deploy would do: per host its wave, address, build side and reason, restart
/// policy and current boot protection.
fn plan(global: &Global, selection: &Selection) -> Result<i32> {
    let reached = reach_selected(global, selection)?;
    let rows = report::plan_rows(&reached);
    if global.json {
        println!("{}", report::plan_json(&rows));
    } else {
        print!("{}", report::render_plan(&rows));
    }
    Ok(exit::OK)
}

/// Builds every selected host's system and puts it in the host's store. Activates nothing and
/// needs no sudo: copies and target builds run as the login user.
fn build(global: &Global, selection: &Selection) -> Result<i32> {
    let reached = reach_selected(global, selection)?;
    let names: Vec<String> = reached
        .iter()
        .map(|reached| reached.host.name.clone())
        .collect();
    let toplevels = build::evaluate(&global.source, &names)?;
    let mut results = build::build_and_copy(&reached, &toplevels);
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
                    eprintln!("belay: {name}: {error}");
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
        println!("{}", report::build_json(&rows));
    } else {
        print!("{}", report::render_build(&rows));
    }
    Ok(if failed { exit::FAILED } else { exit::OK })
}
