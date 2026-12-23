//! What `belay status` prints: a row per machine, with `-v` its details below, or a `--json` line.

use belay_protocol::{
    BootCheckState, BootReport, Phase, Protection, RefusalReason, Report, TrialReport, exit,
};
use serde_json::json;

use super::{table, word};
use crate::engine::restart_owed;
use crate::restart;

/// One machine, as far as it could be read.
#[derive(Debug)]
pub struct Status {
    pub host: String,
    /// The machine belay runs on.
    pub here: bool,
    /// The address that answered, or all that were tried.
    pub address: String,
    pub found: Found,
}

#[derive(Debug)]
pub enum Found {
    Report(Box<Report>),
    /// Its running system has no engine.
    NoEngine,
    /// SSH connected at none of its addresses; the message says so.
    Unreachable(String),
    /// It answered with something else than a report; the message says what.
    Unreadable(String),
}

/// The table, then with `details` what it leaves out of each machine that was read.
pub fn render(machines: &[Status], details: bool) -> String {
    let rows: Vec<Vec<String>> = machines.iter().map(row).collect();
    let mut text = table(&["host", "runs", "next boot", "restart", "notes"], &rows);
    if details {
        for machine in machines {
            if let Found::Report(report) = &machine.found {
                text.push_str(&format!("\n{}\n", machine.host));
                for (name, value) in detailed(report) {
                    text.push_str(&format!("  {name:<15}  {value}\n"));
                }
            }
        }
    }
    text
}

/// The `{"type":"status"}` line: the engine's report, or why there is none.
pub fn json(machine: &Status) -> String {
    let mut line = json!({"type": "status", "host": machine.host, "address": machine.address});
    match &machine.found {
        Found::Report(report) => line["report"] = json!(report),
        Found::NoEngine => line["report"] = json!(null),
        Found::Unreachable(error) | Found::Unreadable(error) => line["error"] = json!(error),
    }
    line.to_string()
}

fn row(machine: &Status) -> Vec<String> {
    let host = if machine.here {
        format!("{} (here)", machine.host)
    } else {
        machine.host.clone()
    };
    let without_report = |note: &str| ["-", "-", "-", note].map(str::to_string);
    let cells = match &machine.found {
        Found::Report(report) => [
            short(&report.running).to_string(),
            match next_boot(report) {
                Some(next) if next == report.running => "same".to_string(),
                Some(next) => short(next).to_string(),
                None => "unknown".to_string(),
            },
            match restart_owed(report) {
                Some(_) => "needed".to_string(),
                None => "no".to_string(),
            },
            notes(report).join("; "),
        ],
        Found::NoEngine => without_report("not on belay yet"),
        Found::Unreachable(_) => without_report("unreachable"),
        Found::Unreadable(_) => without_report("not readable; see above"),
    };
    std::iter::once(host).chain(cells).collect()
}

/// The start of a store path's hash, enough to tell systems apart by eye.
fn short(system: &str) -> &str {
    system
        .strip_prefix("/nix/store/")
        .and_then(|name| name.get(..8))
        .unwrap_or(system)
}

/// The system the next boot starts: the staged one once its one-time entry is armed, else the
/// default.
fn next_boot(report: &Report) -> Option<&str> {
    report
        .boot
        .as_ref()
        .filter(|boot| boot.armed)
        .and_then(|boot| boot.staged.as_deref())
        .or(report.boot_default.as_deref())
}

/// Only what needs attention.
fn notes(report: &Report) -> Vec<String> {
    let mut notes = Vec::new();
    if let Some(trial) = &report.trial {
        match trial.phase {
            Phase::Confirmed if trial.confirm_exit.is_some_and(|code| code != exit::OK) => {
                notes.push("last switch not kept for the next boot; see `-v`".to_string());
            }
            Phase::Confirmed => {}
            // Old news once something else was switched to without belay.
            Phase::RolledBack if ended_well(report, trial) && report.running != trial.old => {}
            Phase::RolledBack
                if report
                    .refusal
                    .as_ref()
                    .is_some_and(|refusal| refusal.reason == RefusalReason::InitInterface) =>
            {
                notes.push("kept for next boot".to_string());
            }
            Phase::RolledBack if report.refusal.is_some() => {
                notes.push("last switch refused".to_string());
            }
            Phase::RolledBack if ended_well(report, trial) => {
                notes.push("last switch undone".to_string());
            }
            Phase::RolledBack => notes.push("last switch undone, but not cleanly".to_string()),
            _ => notes.push(format!("switch in progress: {}", phase(trial))),
        }
    }
    if let Some(owed) = restart_owed(report) {
        notes.push(restart::why(owed));
    }
    match report.boot_check.as_ref().map(|check| check.state) {
        Some(BootCheckState::Pending) => notes.push("boot check still running".to_string()),
        Some(BootCheckState::Failed) => notes.push("boot check failed".to_string()),
        _ => {}
    }
    if report
        .boot
        .as_ref()
        .is_some_and(|boot| boot.warnings.len() > usize::from(unprotected_but_idle(report, boot)))
    {
        notes.push("boot warning; see `-v`".to_string());
    }
    match report.failed_units.as_slice() {
        [] => {}
        [unit] => notes.push(format!("1 failed unit: {unit}")),
        units => notes.push(format!(
            "{} failed units: {}",
            units.len(),
            units.join(", ")
        )),
    }
    notes
}

/// Whether one of the boot warnings only says why this host has no protection, while no restart is
/// needed. The engine gives exactly one when the configured protection resolves to `none`.
fn unprotected_but_idle(report: &Report, boot: &BootReport) -> bool {
    boot.protection == Protection::None
        && boot.resolved_from.is_some()
        && restart_owed(report).is_none()
}

/// Whether a trial that is over left the old system as it was: refused before it changed anything,
/// or cleanly rolled back.
fn ended_well(report: &Report, trial: &TrialReport) -> bool {
    report.refusal.is_some() || trial.rollback.as_ref().is_some_and(|back| back.clean)
}

/// Where the trial is, and how long until it is undone without a decision.
fn phase(trial: &TrialReport) -> String {
    let left = trial
        .seconds_left
        .map_or_else(String::new, |left| format!(", {left} s left"));
    format!("{}{left}", word(&trial.phase))
}

fn detailed(report: &Report) -> Vec<(&'static str, String)> {
    let mut lines = vec![
        ("runs", report.running.clone()),
        (
            "next boot",
            next_boot(report).unwrap_or("unknown").to_string(),
        ),
        (
            "restart",
            restart_owed(report).map_or_else(
                || "not needed".to_string(),
                |owed| format!("needed: {}", restart::why(owed)),
            ),
        ),
    ];
    if let Some(trial) = &report.trial {
        lines.push(("last switch", format!("{}, {}", trial.id, phase(trial))));
        lines.push(("  from", trial.old.clone()));
        lines.push(("  to", trial.new.clone()));
        lines.extend(trial.message.clone().map(|message| ("  message", message)));
        let refusal = report.refusal.as_ref();
        lines.extend(refusal.map(|refusal| ("  refused", refusal.output.trim().to_string())));
    }
    if let Some(boot) = &report.boot {
        lines.push(("boot protection", word(&boot.protection)));
        if let Some(staged) = &boot.staged {
            let starts = if boot.armed {
                "the next boot tries it once"
            } else {
                "without an armed one-time entry"
            };
            lines.push(("staged", format!("{staged} ({starts})")));
        }
        lines.extend(boot.proof.iter().map(|proof| ("  proof", proof.clone())));
        let warnings = boot.warnings.iter();
        lines.extend(warnings.map(|warning| ("  warning", warning.clone())));
    }
    if let Some(check) = &report.boot_check {
        lines.push(("boot check", word(&check.state)));
    }
    if !report.failed_units.is_empty() {
        lines.push(("failed units", report.failed_units.join(", ")));
    }
    lines
}

#[cfg(test)]
mod tests;
