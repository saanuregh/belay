//! `belay status`: this machine, read without SSH, and the hosts belay deploys. Needs no sudo and no
//! settings.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use belay_protocol::exit;

use crate::cli::Global;
use crate::error::{Error, Result};
use crate::inventory::{self, Host, Inventory, Selection, Selector, Source};
use crate::report::status::{self, Found, Status};
use crate::ssh::Connection;
use crate::ui::{self, Palette};
use crate::{interrupt, local, parallel, reach};

/// How many hosts are read at once. By default sshd starts to drop logins when more than ten are
/// under way, which matters for a bastion in front of the hosts.
const READERS: usize = 8;
/// Refresh interval for `belay status --watch`.
const WATCH_INTERVAL: Duration = Duration::from_secs(3);

/// Shows every machine, or the selected ones. `here` is this machine's name when it is on belay.
/// Without a `source` only this machine is known. Exit 1 when a machine could not be read.
pub fn show(
    global: &Global,
    source: Option<&Source>,
    selection: &Selection,
    here: Option<&str>,
    watch: bool,
) -> Result<i32> {
    let mut eval_failed = false;
    let (shows_here, hosts) = match source.filter(|_| !only_here(selection, here)) {
        None => (true, Vec::new()),
        Some(source) => match inventory::evaluate(source, selection.names_only().as_deref()) {
            Ok(inventory) => pick(&inventory, selection, here)?,
            Err(error) if asks_for(selection, here) => {
                interrupt::check()?;
                eprintln!("belay: showing only this machine: {error}");
                eval_failed = true;
                (true, Vec::new())
            }
            Err(error) => return Err(error),
        },
    };
    let palette = Palette::stdout(global.color);
    let is_tty = std::io::stdout().is_terminal();
    loop {
        let mut code = if eval_failed { exit::FAILED } else { exit::OK };
        let mut machines: Vec<Status> = here
            .filter(|_| shows_here)
            .map(read_here)
            .into_iter()
            .collect();
        let connection = if hosts.len() > 1 {
            Connection::Unattended
        } else {
            Connection::Fresh
        };
        machines.extend(parallel::map(hosts.clone(), READERS, |host| {
            read(&host, connection)
        }));
        interrupt::check()?;
        if machines
            .iter()
            .any(|machine| matches!(machine.found, Found::Unreachable(_) | Found::Unreadable(_)))
        {
            code = exit::FAILED;
        }
        if global.json {
            for machine in &machines {
                ui::println_out(&status::json(machine));
            }
        } else {
            if watch && is_tty {
                let mut stdout = std::io::stdout().lock();
                let _ = write!(
                    stdout,
                    "\x1b[2J\x1b[H{}\n\n",
                    palette.dim("belay status --watch (every 3s · Ctrl-C to stop)")
                );
            }
            ui::print_out(&status::render_styled(
                &machines,
                global.verbose > 0,
                palette,
            ));
            let _ = std::io::stdout().flush();
        }
        if !watch {
            return Ok(code);
        }
        if !interrupt::sleep(WATCH_INTERVAL) {
            return Ok(exit::INTERRUPTED);
        }
    }
}

/// Whether `selection` names this machine and nothing else, so that no flake is needed.
pub fn only_here(selection: &Selection, here: Option<&str>) -> bool {
    !selection.selectors.is_empty()
        && selection
            .selectors
            .iter()
            .all(|selector| matches!(selector, Selector::Name(name) if Some(name.as_str()) == here))
}

/// Whether to show this machine, and the other selected hosts in wave order.
fn pick(
    inventory: &Inventory,
    selection: &Selection,
    here: Option<&str>,
) -> Result<(bool, Vec<Host>)> {
    let mut shows_here = asks_for(selection, here);
    // This machine satisfies a selector alone, because it need not be deployed.
    let matches_only_this_machine = |selector: &Selector| {
        here.is_some_and(|here| selector.matches_name(here))
            && !inventory
                .hosts
                .iter()
                .any(|host| selector.matches_name(&host.name))
    };
    let rest = Selection {
        selectors: selection
            .selectors
            .iter()
            .filter(|selector| !matches_only_this_machine(selector))
            .cloned()
            .collect(),
        all: selection.selectors.is_empty(),
    };
    let nothing_else = if rest.all {
        inventory.hosts.is_empty()
    } else {
        rest.selectors.is_empty()
    };
    if shows_here && nothing_else {
        return Ok((true, Vec::new()));
    }
    let mut hosts = inventory::in_wave_order(inventory::select(inventory, &rest)?);
    hosts.retain(|host| {
        let is_here = Some(host.name.as_str()) == here;
        shows_here |= is_here;
        !is_here
    });
    Ok((shows_here, hosts))
}

/// Whether `selection` is every machine, or names this one.
fn asks_for(selection: &Selection, here: Option<&str>) -> bool {
    here.is_some_and(|here| {
        selection.selectors.is_empty()
            || selection
                .selectors
                .iter()
                .any(|selector| selector.matches_name(here))
    })
}

fn read_here(name: &str) -> Status {
    Status {
        host: name.to_string(),
        here: true,
        address: name.to_string(),
        found: match local::own_report() {
            Ok(report) => Found::Report(Box::new(report)),
            Err(error) => Found::Unreadable(tell(&error)),
        },
    }
}

fn read(host: &Host, connection: Connection) -> Status {
    let contacted = reach::try_contact(host, None, connection);
    let mut address = host.deploy.addresses.join(" ");
    let found = match contacted {
        Ok(Some((target, probe))) => {
            address = target.address;
            match probe.engine {
                Some((_, report)) => Found::Report(Box::new(report)),
                None => Found::NoEngine,
            }
        }
        Ok(None) => Found::Unreachable(tell(&reach::unreachable(host, None))),
        Err(error) => Found::Unreadable(tell(&error)),
    };
    Status {
        host: host.name.clone(),
        here: false,
        address,
        found,
    }
}

/// Prints why a machine could not be read, and returns it for the `--json` line.
fn tell(error: &Error) -> String {
    if !interrupt::interrupted() {
        eprintln!("belay: {error}");
    }
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `gw` and `web-1` are deployed, and so is this machine when it is called `web-2`.
    fn picked(selectors: &[&str], here: Option<&str>) -> Result<(bool, Vec<String>)> {
        let host = |wave: i64| {
            format!(
                r#"{{"enable":true,"protocols":[1],"system":"x86_64-linux","deploy":{{
                    "addresses":[],"user":null,"tags":["all"],"wave":{wave},"buildOn":"auto",
                    "checks":{{}},"restart":{{"when":"ask","message":null,"timeout":300}}}}}}"#
            )
        };
        let json = format!(
            r#"{{"gw":{},"web-1":{},"web-2":{},"desk":{{"enable":false,"switchesItself":true}}}}"#,
            host(900),
            host(0),
            host(1)
        );
        let inventory = inventory::parse(&json, &Source::default()).unwrap();
        let (shows_here, hosts) = pick(&inventory, &selection(selectors), here)?;
        let names = hosts.into_iter().map(|host| host.name).collect();
        Ok((shows_here, names))
    }

    fn selection(selectors: &[&str]) -> Selection {
        Selection {
            selectors: selectors.iter().map(|text| Selector::parse(text)).collect(),
            all: false,
        }
    }

    #[test]
    fn picks_this_machine_and_the_others_in_wave_order() {
        type Case<'a> = (&'a [&'a str], Option<&'a str>, bool, &'a [&'a str]);
        let cases: [Case; 10] = [
            (&[], None, false, &["web-1", "web-2", "gw"]),
            (&[], Some("desk"), true, &["web-1", "web-2", "gw"]),
            // Also deployed: read here, not over SSH.
            (&[], Some("web-2"), true, &["web-1", "gw"]),
            (&["gw"], Some("desk"), false, &["gw"]),
            (&["desk", "gw"], Some("desk"), true, &["gw"]),
            (&["*"], Some("desk"), true, &["web-1", "web-2", "gw"]),
            // Matches only this machine.
            (&["des*"], Some("desk"), true, &[]),
            (&["web-*"], Some("web-2"), true, &["web-1"]),
            (&["@all"], Some("web-2"), true, &["web-1", "gw"]),
            (&["@all"], Some("desk"), false, &["web-1", "web-2", "gw"]),
        ];
        for (selectors, here, shows_here, hosts) in cases {
            let (shown, names) = picked(selectors, here).unwrap();
            assert_eq!(shown, shows_here, "{selectors:?} on {here:?}");
            assert_eq!(names, hosts, "{selectors:?} on {here:?}");
        }
        for selectors in [&["nope"][..], &["desk", "nope"], &["des*", "nope*"]] {
            let error = picked(selectors, Some("desk")).unwrap_err();
            assert_eq!(error.exit, exit::USAGE, "{selectors:?}");
        }
        assert!(picked(&["desk"], None).is_err());
    }

    #[test]
    fn only_this_machines_name_needs_no_flake() {
        assert!(only_here(&selection(&["desk"]), Some("desk")));
        for selectors in [&[][..], &["gw"], &["desk", "gw"], &["des*"]] {
            assert!(
                !only_here(&selection(selectors), Some("desk")),
                "{selectors:?}"
            );
        }
        assert!(!only_here(&selection(&["desk"]), None));
    }
}
