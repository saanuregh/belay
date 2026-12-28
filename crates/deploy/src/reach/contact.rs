//! Logging in to the hosts and asking each how it stands.

use std::collections::BTreeMap;

use super::{ENGINE, LINKED_ENGINE, PROBE, Probe, login, parse_probe};
use crate::child::Stderr;
use crate::error::{Error, Result};
use crate::inventory::Host;
use crate::ssh::{self, Connection, RanOut, Target};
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

/// [`contact_each`], where a host that did not answer is a refusal.
pub fn contact_all(hosts: &[Host], addresses: &BTreeMap<String, String>) -> Contacts {
    let (found, at_once) = contact_each(hosts, addresses);
    let found = hosts
        .iter()
        .zip(found)
        .map(|(host, contact)| match contact? {
            Contact::Answered(target, probe) => Ok((target, *probe)),
            Contact::Silent { why, told, .. } => {
                let why = if told {
                    "; ssh's messages are above".to_string()
                } else {
                    format!(": {why}")
                };
                Err(unreachable(host, &addresses_of(host, addresses), &why))
            }
        })
        .collect();
    Contacts { found, at_once }
}

fn addresses_of(host: &Host, addresses: &BTreeMap<String, String>) -> Vec<String> {
    match addresses.get(&host.name) {
        Some(address) => vec![address.clone()],
        None => host.deploy.addresses.clone(),
    }
}

/// Contacts every host, several at once, and says how many may be talked to at once after that
/// ([`Contacts::at_once`]). Those that SSH could not log in to without asking are
/// tried again one by one, so that it can ask for a passphrase or a new host key. A server that wants
/// something else first, such as an approval in a browser, is waited for.
pub fn contact_each(
    hosts: &[Host],
    addresses: &BTreeMap<String, String>,
) -> (Vec<Result<Contact>>, usize) {
    let contacting = contacting(hosts);
    let unattended = parallel::map(hosts.iter().collect(), parallel::HOSTS, |host| {
        let contacted = try_contact(
            host,
            &addresses_of(host, addresses),
            Connection::UnattendedLogin,
        );
        contacting.done(&host.name);
        contacted
    });
    drop(contacting);
    let mut at_once = parallel::HOSTS;
    let found = hosts
        .iter()
        .zip(unattended)
        .map(|(host, contacted)| match contacted? {
            Contact::Silent {
                may_ask,
                ran_out: first,
                ..
            } if !may_ask.is_empty() => {
                at_once = 1;
                let mut contact = try_contact(host, &may_ask, Connection::Login)?;
                // The retry leaves out the addresses that ran out of time, but one of them may have asked
                // for an approval.
                if let Contact::Silent { ran_out, .. } = &mut contact
                    && ran_out.is_none()
                {
                    *ran_out = first.filter(|(_, how)| how.asked);
                }
                Ok(contact)
            }
            settled => Ok(settled),
        })
        .collect();
    (found, at_once)
}

/// The live row while several hosts are contacted.
pub fn contacting(hosts: &[Host]) -> HostsStep {
    let names = hosts.iter().map(|host| host.name.clone());
    HostsStep::start("contacting hosts", "no answer yet", names)
}

/// Whether a host answered over SSH.
#[derive(Debug)]
pub enum Contact {
    Answered(Target, Box<Probe>),
    /// SSH logged in at none of its addresses.
    Silent {
        /// Those where the connection itself was not the reason, so that ssh may want to ask for a
        /// passphrase or about a host key.
        may_ask: Vec<String>,
        /// What ssh said.
        why: String,
        /// Where a login ran out of time, and how.
        ran_out: Option<(String, RanOut)>,
        /// Whether ssh's messages were shown as they came.
        told: bool,
    },
}

/// Logs in to one host over the given `connection` and runs the probe: the login's uid, its Nix trust,
/// and the current engine's status. Changes nothing. Goes on to the next address only when SSH cannot
/// connect.
pub fn try_contact(host: &Host, addresses: &[String], connection: Connection) -> Result<Contact> {
    let mut may_ask = Vec::new();
    let mut reasons: Vec<String> = Vec::new();
    let mut held: Option<(String, RanOut)> = None;
    for address in addresses {
        interrupt::check()?;
        match contact_at(host, address, connection)? {
            At::Answered(target, probe) => return Ok(Contact::Answered(target, probe)),
            At::Silent { asks, why, ran_out } => {
                if let Some(ran_out) = ran_out
                    && !held.as_ref().is_some_and(|(_, held)| held.asked)
                {
                    held = Some((address.clone(), ran_out));
                }
                if asks {
                    may_ask.push(address.clone());
                }
                if !why.is_empty() && !reasons.contains(&why) {
                    reasons.push(why);
                }
            }
        }
    }
    Ok(Contact::Silent {
        may_ask,
        why: reasons.join("; "),
        ran_out: held,
        told: connection == Connection::Login,
    })
}

/// The refusal of a host that SSH cannot connect to; `why` ends the sentence.
fn unreachable(host: &Host, addresses: &[String], why: &str) -> Error {
    let name = &host.name;
    let at = written_at(name, addresses);
    Error::refused(format!("cannot reach {name}{at} over SSH{why}"))
}

/// ` at A or B`, or nothing when that is the host's name.
pub fn written_at(name: &str, addresses: &[String]) -> String {
    if addresses == [name] {
        String::new()
    } else {
        format!(" at {}", addresses.join(" or "))
    }
}

/// Whether one address answered.
enum At {
    Answered(Target, Box<Probe>),
    Silent {
        asks: bool,
        why: String,
        ran_out: Option<RanOut>,
    },
}

/// The probe at one address.
fn contact_at(host: &Host, address: &str, connection: Connection) -> Result<At> {
    let name = &host.name;
    let target = Target {
        address: address.to_string(),
        user: host.deploy.user.clone(),
    };
    let script = ["sh", "-c", PROBE, "sh", ENGINE, LINKED_ENGINE].map(str::to_string);
    let output = match connection {
        Connection::Login => login::attended(&target, &script)?,
        Connection::UnattendedLogin => login::unattended(name, &target, &script)?,
        // Several run at once, and what they say belongs to their host's line.
        Connection::Unattended => {
            ssh::run_until_stopped(&target, connection, &script, Stderr::Capture)?
        }
        Connection::Fresh | Connection::Shared => {
            ssh::run_until_stopped(&target, connection, &script, Stderr::Forward(None))?
        }
    };
    interrupt::check()?;
    if ssh::unreachable(&output) {
        return Ok(At::Silent {
            asks: !ssh::no_connection(&output.stderr),
            why: ssh::reason(&output.stderr),
            ran_out: ssh::ran_out(&output.stderr),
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
    Ok(At::Answered(target, Box::new(probe)))
}
