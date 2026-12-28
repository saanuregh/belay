//! `belay doctor`: whether a deploy could start on each machine now, and what to do where it could not.
//! Changes nothing, and never asks for a sudo password: that would only try what a deploy tries itself
//! before it changes anything.

pub mod checks;
mod newest;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use belay_protocol::exit;
use serde::Deserialize;

use crate::child::{self, Stderr};
use crate::cli::Global;
use crate::error::{Error, Result};
use crate::hooks::{self, RunDir};
use crate::inventory::{self, Host, Inventory, Outputs, Selection, Source, nix_string};
use crate::reach::{self, Contact, Operator, Probe};
use crate::report::doctor::{self as report, Diagnosis};
use crate::report::next::Typed;
use crate::setup::Setup;
use crate::source::{Flake, Place};
use crate::ssh::{self, Connection, Target};
use crate::ui::progress::Step;
use crate::ui::{self, Palette};
use crate::{engine, interrupt, local, parallel, status, sudo};

use checks::{Advice, Finding, Here, Machine};
use newest::{Calendar, Known, Newest, Remedies};

const LOOK: Duration = Duration::from_millis(50);

/// What the evaluation found (`doctor.nix`).
struct Evaluated {
    inventory: Inventory,
    here: Here,
    /// The source of the command that the flake installs.
    command: Option<String>,
    /// Where each host's next engine is in the store.
    engines: BTreeMap<String, String>,
}

/// Checks the selected machines, or every one. `here` is this machine's name when it is on belay. Exit 1
/// when a deploy could not start on one of them.
pub fn doctor(global: &Global, selection: &Selection, here: Option<&str>) -> Result<i32> {
    let started = Instant::now();
    let source = &global.source;
    let details = global.verbose > 0 && !global.json;
    let flake = Flake::of(source)?;
    let Evaluated {
        inventory,
        here: configured,
        command,
        engines,
    } = evaluate(source, selection.names_only().as_deref(), here, details)?;
    let (shows_here, hosts) = status::pick(&inventory, selection, here)?;
    inventory::check_protocols(source, &hosts)?;
    let typed = Typed::now();
    let locked = flake.as_ref().and_then(|flake| flake.belay.clone());
    let switches_here = here.is_some() && matches!(configured, Here::Unread | Here::WithCommand);
    let remedies = remedies(source, flake.as_ref(), switches_here, &typed)?;

    let mut machines: Vec<Machine> = here
        .filter(|_| shows_here)
        .map(|name| examine_here(name, configured, engines.get(name), &typed))
        .into_iter()
        .collect();
    let stop = AtomicBool::new(false);
    let (newest, examined) = std::thread::scope(|scope| {
        let looks_up = locked
            .as_ref()
            .map(|input| scope.spawn(|| newest::look_up(input, &stop)));
        let examined = if hosts.is_empty() {
            Ok(Vec::new())
        } else {
            examine_all(source, flake, &hosts, &engines, &typed)
        };
        // Nobody will read what it finds.
        if examined.is_err() {
            stop.store(true, Ordering::Release);
        }
        let _step = Step::start("looking up the newest belay");
        let newest = looks_up.map_or(Newest::NoInput, |looks_up| {
            // Nix does not see the terminal's Ctrl-C there.
            while !looks_up.is_finished() {
                if !interrupt::sleep(LOOK) {
                    stop.store(true, Ordering::Release);
                    break;
                }
            }
            child::joined(looks_up)
        });
        (newest, examined)
    });
    interrupt::check()?;
    machines.extend(examined?);

    let known = Known {
        installed: newest::INSTALLED,
        locked: command.as_deref(),
        newest,
    };
    let diagnosis = Diagnosis {
        looked_up: matches!(known.newest, Newest::Found { .. }),
        belay: newest::compare(&known, remedies, &Calendar::here()),
        machines,
        took: started.elapsed(),
    };
    let palette = Palette::stdout(global.color);
    if global.json {
        for line in report::json_lines(&diagnosis) {
            ui::println_out(&line);
        }
    } else if !palette.styled {
        ui::print_out(&report::log(&diagnosis, details, &typed));
    } else {
        let render = if details {
            report::checklist
        } else {
            report::render
        };
        ui::print_out(&render(&diagnosis, &typed, ui::terminal_width(), palette));
    }
    Ok(if diagnosis.ready() {
        exit::OK
    } else {
        exit::FAILED
    })
}

fn evaluate(
    source: &Source,
    names: Option<&[String]>,
    here: Option<&str>,
    engines: bool,
) -> Result<Evaluated> {
    #[derive(Deserialize)]
    struct Printed {
        here: Here,
        hosts: serde_json::Value,
        command: Option<String>,
        engines: BTreeMap<String, String>,
    }
    let argv = inventory::eval_with(
        source,
        Outputs::Configurations,
        expression(names, here, engines),
    );
    let json = inventory::run_evaluation(source, argv)?;
    let printed: Printed = serde_json::from_str(&json).map_err(|source| {
        Error::failed("cannot read the evaluated host configurations").with_source(source)
    })?;
    Ok(Evaluated {
        inventory: inventory::read(&printed.hosts.to_string(), source, names)?,
        here: printed.here,
        command: printed.command,
        engines: printed.engines,
    })
}

fn expression(names: Option<&[String]>, here: Option<&str>, engines: bool) -> String {
    format!(
        "configurations: ({}) {{ inventory = {}; sourceId = {}; here = {}; engines = {engines}; }} \
         configurations ({})",
        include_str!("doctor.nix"),
        include_str!("inventory.nix"),
        include_str!("source-id.nix"),
        here.map_or_else(|| "null".to_string(), nix_string),
        inventory::chosen(names)
    )
}

/// How to get the newest belay into the flake, and the flake's onto this machine.
fn remedies(
    source: &Source,
    flake: Option<&Flake>,
    switches_here: bool,
    typed: &Typed,
) -> Result<Remedies> {
    let update = match flake {
        None => Vec::new(),
        Some(flake) if matches!(flake.place, Place::Remote { .. }) => {
            let text = format!("update the input `belay` of {source}");
            vec![Advice::text("fix", text)]
        }
        Some(flake) => {
            let folder = flake.folder()?.display().to_string();
            let folder = folder.trim_end_matches('/');
            let words = ["nix", "flake", "update", "belay", "--flake", folder];
            let command = ssh::quote(&words.map(str::to_string));
            vec![Advice::command("fix", command)]
        }
    };
    Ok(Remedies {
        update,
        switch: switches_here.then(|| typed.switch()),
    })
}

fn examine_here(
    name: &str,
    configured: Here,
    next_engine: Option<&String>,
    typed: &Typed,
) -> Machine {
    let mut findings = match local::own_report() {
        Err(error) => vec![checks::no_report(&error)],
        Ok(report) => {
            let busy = engine::open_trial(&report).map(reach::Busy::Trial);
            let mut findings = vec![checks::open_trial(name, true, busy, typed)];
            let runs = Path::new(reach::LINKED_ENGINE).canonicalize().ok();
            if let Some((runs, next)) = runs.zip(next_engine) {
                findings.push(checks::engine(&runs.display().to_string(), next));
            }
            findings.push(checks::failed_boot(Some(&report)));
            findings
        }
    };
    findings.extend(checks::configuration(configured));
    Machine {
        name: name.to_string(),
        here: true,
        findings,
    }
}

/// Contacts the hosts, then checks those that answered, several at once.
fn examine_all(
    source: &Source,
    flake: Option<Flake>,
    hosts: &[Host],
    engines: &BTreeMap<String, String>,
    typed: &Typed,
) -> Result<Vec<Machine>> {
    // The setup, not only the settings: Nix may have to build the signing key's file.
    let run_dir = RunDir::create(&hooks::run_id())?;
    let setup = Setup::load(source, flake, &run_dir)?;
    let examiner = Examiner {
        operator: reach::operator(&setup.settings)?,
        password_command: setup.settings.sudo.password_command.is_some(),
        typed,
    };
    let (contacts, at_once) = reach::contact_each(hosts, &BTreeMap::new());
    interrupt::check()?;
    // A login that may ask something needs the terminal to itself.
    let _step = (at_once > 1).then(|| Step::start("checking the hosts"));
    let connection = if at_once > 1 {
        Connection::Unattended
    } else {
        Connection::Fresh
    };
    let contacted: Vec<_> = hosts.iter().zip(contacts).collect();
    let machines = parallel::map(contacted, at_once, |(host, contact)| {
        interrupt::check()?;
        let findings = match contact {
            Err(error) => vec![checks::unreadable(host, &error)],
            Ok(Contact::Silent {
                may_ask,
                why,
                ran_out,
                ..
            }) => {
                vec![checks::silent(
                    host,
                    &why,
                    &may_ask,
                    ran_out.as_ref(),
                    typed,
                )]
            }
            Ok(Contact::Answered(target, probe)) => {
                examiner.examine(host, &target, &probe, engines.get(&host.name), connection)?
            }
        };
        Ok(Machine {
            name: host.name.clone(),
            here: false,
            findings,
        })
    });
    machines.into_iter().collect()
}

/// What the checks of every host need.
struct Examiner<'a> {
    operator: Operator,
    password_command: bool,
    typed: &'a Typed,
}

impl Examiner<'_> {
    /// Checks a host that answered.
    fn examine(
        &self,
        host: &Host,
        target: &Target,
        probe: &Probe,
        next_engine: Option<&String>,
        connection: Connection,
    ) -> Result<Vec<Finding>> {
        let root = probe.uid == 0;
        // A login of its own, as each step of a deploy needs one.
        let ask: &[&str] = if root {
            &["true"]
        } else {
            &sudo::PASSWORDLESS_PROBE
        };
        let ask: Vec<String> = ask.iter().map(ToString::to_string).collect();
        let output = ssh::run_until_stopped(target, connection, &ask, Stderr::Capture)?;
        if ssh::unreachable(&output) {
            return Ok(vec![checks::no_second_login(
                host,
                &target.address,
                &output.stderr,
            )]);
        }
        interrupt::check()?;
        let report = probe.engine.as_ref().map(|(_, report)| report);
        let mut findings = vec![checks::logged_in(host, &target.address)];
        if let Some((code, report)) = &probe.engine {
            let busy = reach::busy(*code, report);
            findings.push(checks::open_trial(&host.name, false, busy, self.typed));
        }
        findings.push(checks::builds(&reach::plan_build(
            host,
            target,
            root,
            &probe.trusted_keys,
            host.deploy.build_on,
            &self.operator,
        )));
        findings.push(checks::sudo(root, &output, self.password_command));
        if let Some((runs, next)) = probe.engine_path.as_ref().zip(next_engine) {
            findings.push(checks::engine(runs, next));
        }
        findings.push(checks::failed_boot(report));
        Ok(findings)
    }
}
