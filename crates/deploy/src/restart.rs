//! Restarts a new system owes. The host's `restart.when` decides, overridden by `--restart`;
//! `auto` refuses a restart nothing protects unless the host chose `boot.protection = "none"`. One that
//! boots with the kernel and initrd of a boot before needs no protection.
//! A restart waits for the host to answer with a new boot ID, then for its boot check, and fails
//! when the host came back on another system than the new one.

use std::time::{Duration, Instant};

use belay_protocol::{
    BootCheckReport, BootCheckState, BootReport, CheckReport, CheckStatus, NOT_PROTECTED_YET,
    Protection, Reason, Report, RestartReport, exit,
};

use crate::drive::POLL;
use crate::engine;
use crate::interrupt;
use crate::inventory::{Host, RestartWhen};
use crate::left::{self, Standing};
use crate::report::word;
use crate::session::Session;
use crate::ssh::{self, Connection};
use crate::terminal;
use crate::ui::progress::{self, HostJob};
use crate::ui::{self, Palette, format_limit, format_seconds, notice};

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
    /// With the last report, or without one when the host did not come back.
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
        Protection::Counting if boot.staged.is_some() && !boot.armed => Some(
            "the restart is not protected: the boot loader does not count the new entry's tries"
                .to_string(),
        ),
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
        Protection::None
            if let Some(why) = boot
                .warnings
                .iter()
                .find(|w| w.starts_with(NOT_PROTECTED_YET)) =>
        {
            Some(why.clone())
        }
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

/// How a restart is protected, for the operator who decides when to do it.
pub fn protection_words(boot: Option<&BootReport>) -> String {
    match unprotected(boot) {
        Some(why) => format!("NOT protected: {why}"),
        None if boot.is_some_and(|boot| boot.protection == Protection::None) => {
            "not protected, as `belay.boot.protection` asks".to_string()
        }
        None if falls_back(boot) => "a failed boot goes back to the old system".to_string(),
        // Nothing is staged, because the new system changes nothing that a boot needs.
        None => "it boots with a kernel and initrd that this host has booted before".to_string(),
    }
}

/// The command that restarts the machine belay runs on into the system that `boot` is about.
pub fn command_here(boot: Option<&BootReport>) -> &'static str {
    match boot {
        // Only the engine can load it; a plain reboot starts the old system.
        Some(boot) if boot.protection == Protection::Kexec && boot.staged.is_some() => {
            "sudo belay-host restart"
        }
        _ => "systemctl reboot",
    }
}

/// Whether the boot loader still has the old system to go back to: only while the new one is staged.
fn falls_back(boot: Option<&BootReport>) -> bool {
    boot.is_some_and(|boot| boot.staged.is_some() && boot.protection != Protection::None)
}

/// Services named in a short text about a restart; more are counted.
const NAMED_SERVICES: usize = 3;

/// Why the restart is needed, with every service, e.g. `kernel, unit held.service changed`.
pub fn why(restart: &RestartReport) -> String {
    said(restart, usize::MAX)
}

/// [`why`] with many services counted: `kernel, 9 services changed`. `belay status HOST` names them.
pub fn summary(restart: &RestartReport) -> String {
    said(restart, NAMED_SERVICES)
}

fn said(restart: &RestartReport, named: usize) -> String {
    // The engine gives this reason only on its own.
    if restart.reasons == [Reason::NotActivated] {
        return "the next system never ran".to_string();
    }
    format!("{} changed", reasons(restart, named))
}

/// The restart reasons in words, the services last: by name, or counted when more than `named`.
fn reasons(restart: &RestartReport, named: usize) -> String {
    let mut words = Vec::new();
    let mut units = Vec::new();
    for reason in &restart.reasons {
        match reason {
            Reason::Unit { name } => units.push(format!("unit {name}")),
            Reason::Inhibitor { name } => words.push(format!("inhibitor {name}")),
            Reason::Trigger { name } => words.push(format!("trigger {name}")),
            Reason::KernelModules => words.push("kernel modules".to_string()),
            Reason::KernelParams => words.push("kernel parameters".to_string()),
            Reason::Dtbs => words.push("device trees".to_string()),
            Reason::InitInterface => words.push("init interface".to_string()),
            Reason::ModuleOptions => words.push("module options".to_string()),
            other @ (Reason::Kernel
            | Reason::Initrd
            | Reason::Firmware
            | Reason::Fstab
            | Reason::Crypttab
            | Reason::NotActivated
            | Reason::Unknown) => words.push(
                serde_json::to_value(other)
                    .ok()
                    .and_then(|value| value.get("kind")?.as_str().map(str::to_string))
                    .unwrap_or_else(|| "unknown".to_string()),
            ),
        }
    }
    if units.len() > named {
        words.push(ui::counted(units.len(), "service"));
    } else {
        words.extend(units);
    }
    words.join(", ")
}

/// What the operator should know about the restart `report` says the host owes, on a terminal.
pub fn block(palette: Palette, mark: &str, host: &str, text: &str, report: &Report) -> String {
    let boot = report.boot.as_ref();
    let mut rows = Vec::new();
    if let Some(owed) = engine::restart_owed(report) {
        rows.push(if owed.reasons == [Reason::NotActivated] {
            ("why".to_string(), summary(owed))
        } else {
            ("changed".to_string(), reasons(owed, NAMED_SERVICES))
        });
    }
    let label = if goes_back(boot) { "fallback" } else { "boot" };
    rows.push((label.to_string(), protection_words(boot)));
    ui::block(palette, mark, host, text, &rows)
}

/// Whether a failed boot goes back to the old system by itself.
fn goes_back(boot: Option<&BootReport>) -> bool {
    falls_back(boot) && unprotected(boot).is_none()
}

/// The question may come minutes after the operator last looked.
pub const BELL: char = '\x07';

/// What the operator says to a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    /// Yes, and to each later host that [`needs_no_question`].
    All,
}

/// Whether [`Answer::All`] covers this host's restart: a failed boot goes back by itself, and the host has
/// no `restart.message`, which is there to be read before the restart.
pub fn needs_no_question(host: &Host, report: &Report) -> bool {
    host.deploy.restart.message.is_none() && goes_back(report.boot.as_ref())
}

/// Asks on the terminal whether to restart `host` now. No terminal, or Ctrl-C, means no. With `offer_all`
/// the answer may be for later hosts too.
pub fn ask(host: &Host, report: &Report, offer_all: bool) -> Answer {
    if !terminal::present() {
        return Answer::No;
    }
    let palette = progress::marks();
    let message = host.deploy.restart.message.as_deref();
    let message = message.map_or_else(String::new, |message| format!("{message}\n"));
    let mark = palette.warn_mark();
    let block = block(palette, &mark, &host.name, "needs a restart", report);
    let choices = if offer_all {
        "[y]es, [N]o, [a]ll that are protected:"
    } else {
        "[y/N]"
    };
    let question = format!(
        "{BELL}\n{message}{block}\n  Restart {} now? {choices}",
        host.name
    );
    match terminal::answer(&question) {
        Some(reply) if terminal::is(&reply, "yes") => Answer::Yes,
        Some(reply) if offer_all && terminal::is(&reply, "all") => Answer::All,
        _ => Answer::No,
    }
}

/// Restarts the host with `<system>/bin/belay-host restart`, then waits for a new boot ID and
/// the boot check's verdict.
pub fn restart(
    session: &Session,
    host: &Host,
    system: &str,
    before: &Report,
    job: &HostJob,
) -> Restarted {
    let name = &host.name;
    if interrupt::interrupted() {
        return Restarted::Refused("interrupted before the restart".to_string());
    }
    job.message("restarting…");
    if !job.is_live() {
        notice!(Info, Some(name), "restarting");
    }
    left::set(name, Standing::Restarting);
    let answer = match engine::call(session, name, Connection::Fresh, system, &["restart"], true) {
        Ok(answer) => answer,
        Err(error) => {
            let why = format!("could not restart: {error}");
            return Restarted::NeedsHuman(Some(before.clone()), why);
        }
    };
    match answer.code() {
        // The connection may break as the host goes down.
        Some(exit::OK) | None => {}
        _ if ssh::unreachable(&answer.output) => {}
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
            // It answered, so it is as it was.
            return Restarted::NeedsHuman(
                answer.report.or_else(|| Some(before.clone())),
                format!("the engine did not restart the host ({why})"),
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
    let started = Instant::now();
    let come_back = started + Duration::from_secs(host.deploy.restart.timeout);
    let report = loop {
        job.message(&format!(
            "waiting for new boot · {} of {}",
            format_seconds(started.elapsed().as_secs()),
            format_limit(host.deploy.restart.timeout)
        ));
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
                    "the host did not answer with a new boot within {}; {}",
                    format_limit(host.deploy.restart.timeout),
                    if falls_back(before.boot.as_ref()) {
                        "a failed boot goes back to the old system by itself"
                    } else {
                        "belay cannot tell whether it goes back to the old system"
                    }
                ),
            );
        }
    };
    if !job.is_live() {
        notice!(
            Info,
            Some(name),
            "back with a new boot; waiting for its boot check"
        );
    }
    let check_started = Instant::now();
    let verdict = check_started + Duration::from_secs(host.boot_check_timeout + BOOT_CHECK_GRACE);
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
                let why = if report.boot_check.as_ref().is_some_and(all_passed) {
                    "the new system passed its boot check but could not be made the boot default"
                } else if falls_back(before.boot.as_ref()) {
                    "the boot check failed after the restart; the host goes back to the old \
                         system by itself if its boot loader can"
                } else {
                    "the boot check failed after the restart"
                };
                return Restarted::NeedsHuman(Some(report), why.to_string());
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
        job.message(&format!(
            "back with new boot · waiting for boot check · {}",
            format_seconds(check_started.elapsed().as_secs())
        ));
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

/// The engine calls a boot check failed also when keeping the system failed after it.
fn all_passed(check: &BootCheckReport) -> bool {
    let passed = |check: &CheckReport| check.state == CheckStatus::Passed;
    !check.checks.is_empty() && check.checks.iter().all(passed)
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
