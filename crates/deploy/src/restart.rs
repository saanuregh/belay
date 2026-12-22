//! Restarts a new system owes. The host's `restart.when` decides, overridden by `--restart`;
//! `auto` refuses a restart nothing protects unless the host chose `boot.protection = "none"`.
//! A restart waits for the host to answer with a new boot ID, then for its boot check, and fails
//! when the host came back on another system than the new one.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use belay_protocol::{BootCheckState, BootReport, Protection, Reason, Report, RestartReport, exit};

use crate::drive::POLL;
use crate::engine;
use crate::interrupt;
use crate::inventory::{Host, RestartWhen};
use crate::report::word;
use crate::session::Session;
use crate::ssh::Connection;

/// How long past `bootCheck.timeout` the deployer waits for the boot check's verdict.
const BOOT_CHECK_GRACE: u64 = 30;

/// What to do about a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// The new system owes no restart.
    NotNeeded,
    /// Leave it owed, and why.
    Owed(String),
    /// Ask the operator.
    Ask,
    Restart,
}

/// How a restart ended.
#[derive(Debug)]
pub enum Restarted {
    /// The host booted the new system and its boot check passed; the last report.
    Done(Report),
    /// The engine refused to restart; nothing changed.
    Refused(String),
    NeedsHuman(Option<Report>, String),
    Interrupted(String),
}

/// Decides what to do about the restart `report` says the host owes.
pub fn plan(when: RestartWhen, report: &Report) -> Plan {
    if engine::restart_owed(report).is_none() {
        return Plan::NotNeeded;
    }
    match when {
        RestartWhen::Never => Plan::Owed("restart.when is never".to_string()),
        RestartWhen::Ask => Plan::Ask,
        RestartWhen::Auto => match unprotected(report.boot.as_ref()) {
            None => Plan::Restart,
            Some(why) => Plan::Owed(format!("not restarting automatically: {why}")),
        },
    }
}

/// Why a restart would not be protected, or `None` when it is, or when the host chose
/// `protection = "none"` itself.
pub fn unprotected(boot: Option<&BootReport>) -> Option<String> {
    let Some(boot) = boot else {
        return Some(
            "this restart is not protected yet (the engine reports no boot protection)".into(),
        );
    };
    match boot.protection {
        Protection::Oneshot | Protection::GrubReboot if boot.staged.is_some() && !boot.armed => {
            Some(format!(
                "the restart is not protected: the one-time boot entry ({}) is not armed",
                word(&boot.protection)
            ))
        }
        Protection::Counting | Protection::Oneshot | Protection::GrubReboot | Protection::Kexec => {
            None
        }
        Protection::None if boot.resolved_from.is_none() => None,
        Protection::None => Some(format!(
            "the restart is not protected (boot protection {} resolved to none); set \
             `belay.boot.protection = \"none\"` to accept that",
            boot.resolved_from.as_ref().map_or_else(String::new, word)
        )),
        Protection::Auto | Protection::Unknown => Some(format!(
            "the restart is not protected (boot protection {})",
            word(&boot.protection)
        )),
    }
}

/// The restart reasons in words, e.g. `kernel, unit held.service`.
pub fn reasons(restart: &RestartReport) -> String {
    let words: Vec<String> = restart
        .reasons
        .iter()
        .map(|reason| match reason {
            Reason::Inhibitor { name } => format!("inhibitor {name}"),
            Reason::Trigger { name } => format!("trigger {name}"),
            Reason::Unit { name } => format!("unit {name}"),
            Reason::Unknown => "unknown".to_string(),
            other => serde_json::to_value(other)
                .ok()
                .and_then(|value| value.get("kind")?.as_str().map(str::to_string))
                .unwrap_or_default(),
        })
        .collect();
    words.join(", ")
}

/// Asks on the terminal whether to restart `host` now. No terminal, or Ctrl-C, means no.
pub fn ask(host: &Host, report: &Report) -> bool {
    let Ok(mut tty) = OpenOptions::new().read(true).write(true).open("/dev/tty") else {
        return false;
    };
    let mut text = String::new();
    if let Some(message) = &host.deploy.restart.message {
        text.push_str(&format!("{message}\n"));
    }
    if let Some(restart) = engine::restart_owed(report) {
        text.push_str(&format!(
            "{} owes a restart: {}\n",
            host.name,
            reasons(restart)
        ));
    }
    match unprotected(report.boot.as_ref()) {
        Some(why) => text.push_str(&format!("warning: {why}\n")),
        None => {
            let protection = report
                .boot
                .as_ref()
                .map_or_else(String::new, |boot| word(&boot.protection));
            text.push_str(&format!("boot protection: {protection}\n"));
        }
    }
    text.push_str(&format!("Restart {} now? [y/N] ", host.name));
    if tty
        .write_all(text.as_bytes())
        .and_then(|()| tty.flush())
        .is_err()
    {
        return false;
    }
    let mut answer = String::new();
    if BufReader::new(&tty).read_line(&mut answer).is_err() || interrupt::interrupted() {
        return false;
    }
    matches!(answer.trim(), "y" | "Y" | "yes")
}

/// Restarts the host with `<system>/bin/belay-host restart`, then waits for a new boot ID and
/// the boot check's verdict.
pub fn restart(session: &Session, host: &Host, system: &str, before: &Report) -> Restarted {
    let name = &host.name;
    eprintln!("belay: {name}: restarting");
    let answer = match engine::call(session, name, Connection::Fresh, system, &["restart"], true) {
        Ok(answer) => answer,
        Err(error) => return Restarted::NeedsHuman(None, format!("could not restart: {error}")),
    };
    match answer.code() {
        // The connection may break as the host goes down.
        Some(exit::OK) | None => {}
        _ if answer.output.unreachable() => {}
        Some(exit::REFUSED) => {
            let why = answer
                .report
                .as_ref()
                .and_then(|report| report.refusal.as_ref())
                .map_or_else(|| answer.why(), |refusal| refusal.output.trim().to_string());
            return Restarted::Refused(format!("the engine refused the restart: {why}"));
        }
        Some(_) => {
            let why = answer.why();
            return Restarted::NeedsHuman(
                answer.report,
                format!("the engine could not restart the host ({why})"),
            );
        }
    }
    let status = || {
        engine::call(
            session,
            name,
            Connection::Fresh,
            engine::CURRENT,
            &["status"],
            false,
        )
        .ok()
        .and_then(|answer| answer.report)
    };
    let come_back = Instant::now() + Duration::from_secs(host.deploy.restart.timeout);
    let report = loop {
        if !interrupt::sleep(POLL) {
            return Restarted::Interrupted("interrupted while the host restarted".to_string());
        }
        if let Some(report) = status().filter(|report| report.boot_id != before.boot_id) {
            break report;
        }
        if Instant::now() > come_back {
            return Restarted::NeedsHuman(
                None,
                format!(
                    "the host did not answer with a new boot within {} s",
                    host.deploy.restart.timeout
                ),
            );
        }
    };
    eprintln!("belay: {name}: back with a new boot; waiting for its boot check");
    let verdict = Instant::now() + Duration::from_secs(host.boot_check_timeout + BOOT_CHECK_GRACE);
    let expected = expected_boot(system, before);
    let mut report = report;
    loop {
        if let Some(why) = fell_back(&expected, &report) {
            return Restarted::NeedsHuman(Some(report), why);
        }
        let state = report.boot_check.as_ref().map(|check| check.state);
        match state {
            Some(BootCheckState::Passed | BootCheckState::None) | None => {
                return Restarted::Done(report);
            }
            Some(BootCheckState::Failed) => {
                return Restarted::NeedsHuman(
                    Some(report),
                    "the boot check failed after the restart; the host falls back to the old \
                     system"
                        .to_string(),
                );
            }
            Some(BootCheckState::Skipped) => {
                return Restarted::NeedsHuman(
                    Some(report),
                    "the boot check was skipped because a trial was pending at boot".to_string(),
                );
            }
            Some(BootCheckState::Pending | BootCheckState::Unknown) => {}
        }
        if Instant::now() > verdict {
            return Restarted::NeedsHuman(
                Some(report),
                "the boot check gave no verdict in time".to_string(),
            );
        }
        if !interrupt::sleep(POLL) {
            return Restarted::Interrupted(
                "interrupted while waiting for the boot check".to_string(),
            );
        }
        if let Some(next) = status() {
            report = next;
        }
    }
}

/// The system the restart should boot: the one staged for the next boot; else the new system
/// the deploy activated; else, for a restart owed before this run, the boot default, then the
/// running system.
fn expected_boot(system: &str, before: &Report) -> String {
    if let Some(staged) = before.boot.as_ref().and_then(|boot| boot.staged.as_ref()) {
        return staged.clone();
    }
    if system == engine::CURRENT {
        before
            .boot_default
            .clone()
            .unwrap_or_else(|| before.running.clone())
    } else {
        system.to_string()
    }
}

/// Why the host came back on another system than `expected`: the new boot failed or failed its
/// boot check, and the host fell back. The old system's own boot check may still pass.
fn fell_back(expected: &str, report: &Report) -> Option<String> {
    (report.booted != expected).then(|| {
        format!(
            "the host came back on {}, not the new system {expected}: the new system failed to \
             boot or failed its boot check",
            report.booted
        )
    })
}

#[cfg(test)]
mod tests;
