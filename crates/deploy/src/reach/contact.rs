//! Logging in to the hosts and asking each how it stands.

use std::collections::BTreeMap;

use super::{ENGINE, PROBE, Probe, login, parse_probe};
use crate::child::Stderr;
use crate::error::{Error, Result};
use crate::inventory::Host;
use crate::ssh::{self, Connection, Target};
use crate::ui::progress::HostsStep;
use crate::ui::{self, errln};
use crate::{interrupt, parallel};

/// Several hosts' answers, in the hosts' order.
#[derive(Debug)]
pub struct Contacts {
    pub found: Vec<Result<(Target, Probe)>>,
    /// How many of them may be talked to at once: only one when a login asked for something, because
    /// the next call may ask again, and two questions, or one and a live row, would share the terminal.
    pub at_once: usize,
}

/// [`contact`]s every host, several at once. Those that SSH could not log in to without asking are
/// tried again one by one, so that it can ask for a passphrase or a new host key. A server that wants
/// something else first, such as an approval in a browser, is waited for.
pub fn contact_all(hosts: &[Host], addresses: &BTreeMap<String, String>) -> Contacts {
    let address = |host: &Host| addresses.get(&host.name).map(String::as_str);
    let contacting = contacting(hosts);
    let unattended = parallel::map(hosts.iter().collect(), parallel::HOSTS, |host| {
        let contacted = try_contact(host, address(host), Connection::UnattendedLogin);
        contacting.done(&host.name);
        contacted
    });
    drop(contacting);
    let mut at_once = parallel::HOSTS;
    let found = hosts
        .iter()
        .zip(unattended)
        .map(|(host, contacted)| match contacted? {
            Contact::Answered(target, probe) => Ok((target, *probe)),
            Contact::Silent { may_ask: true, .. } => {
                at_once = 1;
                contact(host, address(host))
            }
            Contact::Silent { why, .. } => Err(unreachable(host, address(host), Some(&why))),
        })
        .collect();
    Contacts { found, at_once }
}

/// The live row while several hosts are contacted.
pub fn contacting(hosts: &[Host]) -> HostsStep {
    let names = hosts.iter().map(|host| host.name.clone());
    HostsStep::start("contacting hosts", "no answer yet", names)
}

/// Logs in to one host over a fresh connection and runs the probe: the login's uid, its Nix
/// trust, and the current engine's status. Changes nothing. With `address` only there; otherwise
/// at the host's addresses in order, going on to the next only when SSH cannot connect.
fn contact(host: &Host, address: Option<&str>) -> Result<(Target, Probe)> {
    match try_contact(host, address, Connection::Login)? {
        Contact::Answered(target, probe) => Ok((target, *probe)),
        Contact::Silent { .. } => Err(unreachable(host, address, None)),
    }
}

/// Whether a host answered over SSH.
#[derive(Debug)]
pub enum Contact {
    Answered(Target, Box<Probe>),
    /// SSH logged in at none of its addresses. It `may_ask`, for a passphrase or about a host key,
    /// when at one of them the connection itself was not the reason.
    Silent {
        may_ask: bool,
        /// What ssh said.
        why: String,
    },
}

/// [`contact`] over the given `connection`.
pub fn try_contact(host: &Host, address: Option<&str>, connection: Connection) -> Result<Contact> {
    let mut asks = false;
    let mut reasons: Vec<String> = Vec::new();
    for address in addresses(host, address) {
        interrupt::check()?;
        match contact_at(host, address, connection)? {
            Contact::Silent { may_ask, why } => {
                asks |= may_ask;
                if !why.is_empty() && !reasons.contains(&why) {
                    reasons.push(why);
                }
            }
            answered => return Ok(answered),
        }
    }
    Ok(Contact::Silent {
        may_ask: asks,
        why: reasons.join("; "),
    })
}

/// The refusal of a host that SSH cannot connect to. Without `why`, ssh wrote it to the terminal.
fn unreachable(host: &Host, address: Option<&str>, why: Option<&str>) -> Error {
    let why = why.map_or_else(
        || "; ssh's messages are above".to_string(),
        |why| format!(": {why}"),
    );
    Error::refused(format!(
        "cannot reach {} at {} over SSH{why}",
        host.name,
        addresses(host, address).join(" or ")
    ))
}

fn addresses<'a>(host: &'a Host, address: Option<&'a str>) -> Vec<&'a str> {
    match address {
        Some(address) => vec![address],
        None => host.deploy.addresses.iter().map(String::as_str).collect(),
    }
}

/// The probe at one address.
fn contact_at(host: &Host, address: &str, connection: Connection) -> Result<Contact> {
    let name = &host.name;
    let target = Target {
        address: address.to_string(),
        user: host.deploy.user.clone(),
    };
    let script = ["sh", "-c", PROBE, "sh", ENGINE].map(str::to_string);
    let output = match connection {
        Connection::UnattendedLogin => login::run(name, &target, &script)?,
        // Several run at once, and what they say belongs to their host's line.
        Connection::Unattended => {
            ssh::run_until_stopped(&target, connection, &script, Stderr::Capture)?
        }
        Connection::Login | Connection::Fresh | Connection::Shared => {
            ssh::run_until_stopped(&target, connection, &script, Stderr::Forward(None))?
        }
    };
    interrupt::check()?;
    if ssh::unreachable(&output) {
        return Ok(Contact::Silent {
            may_ask: !ssh::no_connection(&output.stderr),
            why: ssh::reason(&output.stderr),
        });
    }
    if connection == Connection::Unattended {
        for line in output.stderr.lines() {
            errln!("{name} | {}", ui::plain_text(line));
        }
    }
    if !output.success() {
        return Err(Error::refused(format!(
            "cannot reach {name} at {address} over SSH ({}); its messages are above",
            output.status()
        )));
    }
    let probe = parse_probe(&ui::plain_text(&output.stdout)).map_err(|error| {
        Error::refused(format!("cannot read what {name} answered")).with_source(error)
    })?;
    Ok(Contact::Answered(target, Box::new(probe)))
}
