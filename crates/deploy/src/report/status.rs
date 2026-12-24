//! What `belay status` prints: a row per machine, with `-v` its details below, or a `--json` line.

use belay_protocol::{
    BootCheckState, BootReport, CheckStatus, Phase, Protection, RefusalReason, Report, TrialReport,
    exit,
};
use serde_json::json;

use super::word;
use crate::engine::restart_owed;
use crate::restart;
use crate::ui::{self, Palette};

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

/// The plain table, then with `details` what it leaves out of each machine that was read.
#[cfg(test)]
pub fn render(machines: &[Status], details: bool) -> String {
    render_styled(machines, details, Palette::plain())
}

/// The styled (or plain) table, optional `-v` details, and a fleet summary footer on TTY.
pub fn render_styled(machines: &[Status], details: bool, palette: Palette) -> String {
    let rows: Vec<Vec<String>> = machines
        .iter()
        .map(|machine| row(machine, palette))
        .collect();
    let mut text = ui::table(
        palette,
        &["host", "runs", "next boot", "restart", "notes"],
        &rows,
    );
    if details {
        for machine in machines {
            if let Found::Report(report) = &machine.found {
                let heading = if machine.here {
                    palette.bold(&format!("{} (here)", machine.host))
                } else {
                    palette.bold(&machine.host)
                };
                text.push_str(&format!("\n{heading}\n"));
                for (name, value) in detailed(machine, report, palette) {
                    text.push_str(&format!(
                        "  {}  {value}\n",
                        palette.dim(&format!("{name:<15}"))
                    ));
                }
            }
        }
    } else if palette.styled && machines.len() > 1 {
        text.push_str(&fleet_footer(machines, palette));
    }
    text
}

fn fleet_footer(machines: &[Status], palette: Palette) -> String {
    let mut healthy = 0usize;
    let mut restarts = 0usize;
    let mut attention = 0usize;
    let mut unreachable = 0usize;
    for machine in machines {
        match &machine.found {
            Found::Report(report) => {
                let owed = restart_owed(report).is_some();
                let notes = notes(report);
                if owed {
                    restarts += 1;
                }
                if notes.is_empty() {
                    healthy += 1;
                } else if !owed || notes.len() > 1 {
                    attention += 1;
                }
            }
            Found::Unreachable(_) | Found::Unreadable(_) => unreachable += 1,
            Found::NoEngine => attention += 1,
        }
    }
    let mut parts = Vec::new();
    if healthy > 0 {
        parts.push(palette.ok(&format!("{healthy} healthy")));
    }
    if restarts > 0 {
        parts.push(palette.warn(&format!("{restarts} restart needed")));
    }
    if attention > 0 {
        parts.push(palette.warn(&format!("{attention} needing attention")));
    }
    if unreachable > 0 {
        parts.push(palette.err(&format!("{unreachable} unreachable")));
    }
    format!(
        "\n{} machines: {}\n",
        palette.bold(&machines.len().to_string()),
        parts.join(&palette.dim(" · "))
    )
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

fn row(machine: &Status, palette: Palette) -> Vec<String> {
    let host = if machine.here {
        palette.bold(&format!("{} (here)", machine.host))
    } else {
        palette.bold(&machine.host)
    };
    let without_report =
        |note: String| [palette.dim("-"), palette.dim("-"), palette.dim("-"), note];
    let cells = match &machine.found {
        Found::Report(report) => {
            let next = match next_boot(report) {
                Some(next) if next == report.running => palette.dim("same"),
                Some(next) => palette.warn(short(next)),
                None => palette.warn("unknown"),
            };
            let restart = match restart_owed(report) {
                Some(_) => palette.warn_bold("needed"),
                None => palette.ok("no"),
            };
            let raw_notes = notes(report);
            let styled_notes = style_notes(&raw_notes, report, palette);
            [
                short(&report.running).to_string(),
                next,
                restart,
                styled_notes,
            ]
        }
        Found::NoEngine => without_report(palette.dim("not on belay yet")),
        Found::Unreachable(_) => without_report(palette.err("unreachable")),
        Found::Unreadable(_) => without_report(palette.err("not readable; see above")),
    };
    std::iter::once(host).chain(cells).collect()
}

fn style_notes(notes: &[String], report: &Report, palette: Palette) -> String {
    let joined = notes.join("; ");
    if !palette.styled || joined.is_empty() {
        return joined;
    }
    let severe = !report.failed_units.is_empty()
        || report
            .boot_check
            .as_ref()
            .is_some_and(|c| c.state == BootCheckState::Failed)
        || report.trial.as_ref().is_some_and(|t| {
            t.phase == Phase::RolledBack && !ended_well(report, t)
                || t.confirm_exit.is_some_and(|c| c != exit::OK)
        });
    let active = report
        .trial
        .as_ref()
        .is_some_and(|t| !matches!(t.phase, Phase::Confirmed | Phase::RolledBack));
    if severe {
        palette.err(&joined)
    } else if active {
        format!("{} {}", palette.active_mark(), palette.info(&joined))
    } else {
        palette.warn(&joined)
    }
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

fn detailed(machine: &Status, report: &Report, palette: Palette) -> Vec<(&'static str, String)> {
    let width = ui::terminal_width();
    let wrap = |text: &str| {
        if palette.styled {
            ui::wrap_indent(text, 19, width)
        } else {
            text.to_string()
        }
    };
    let path_display = |path: &str| {
        if machine.here && path.starts_with('/') {
            ui::hyperlink(palette, &format!("file://{path}"), path)
        } else {
            path.to_string()
        }
    };
    let mut lines = vec![("runs", path_display(&report.running))];
    if !report.booted.is_empty() && report.booted != report.running {
        lines.push(("booted", path_display(&report.booted)));
    }
    lines.push((
        "next boot",
        next_boot(report).map_or_else(|| "unknown".to_string(), path_display),
    ));
    lines.push((
        "restart",
        restart_owed(report).map_or_else(
            || palette.ok("not needed"),
            |owed| palette.warn(&wrap(&format!("needed: {}", restart::why(owed)))),
        ),
    ));
    if let Some(trial) = &report.trial {
        lines.push(("last switch", format!("{}, {}", trial.id, phase(trial))));
        lines.push(("  from", path_display(&trial.old)));
        lines.push(("  to", path_display(&trial.new)));
        for check in &trial.checks {
            let state = match check.state {
                CheckStatus::Passed => palette.ok("passed"),
                CheckStatus::Pending => palette.warn("pending"),
                CheckStatus::Failed => palette.err("failed"),
                CheckStatus::Unknown => "unknown".to_string(),
            };
            let detail = check
                .message
                .as_deref()
                .map(|m| format!(": {}", m.lines().next().unwrap_or(m).trim()))
                .unwrap_or_default();
            lines.push(("  check", format!("{} ({state}){detail}", check.name)));
        }
        lines.extend(
            trial
                .message
                .as_deref()
                .map(|message| ("  message", wrap(message))),
        );
        let refusal = report.refusal.as_ref();
        lines.extend(refusal.map(|refusal| ("  refused", wrap(refusal.output.trim()))));
    }
    if let Some(boot) = &report.boot {
        lines.push(("boot protection", word(&boot.protection)));
        if let Some(staged) = &boot.staged {
            let starts = if boot.armed {
                "the next boot tries it once"
            } else {
                "without an armed one-time entry"
            };
            lines.push(("staged", format!("{} ({starts})", path_display(staged))));
        }
        lines.extend(boot.proof.iter().map(|proof| ("  proof", wrap(proof))));
        let warnings = boot.warnings.iter();
        lines.extend(warnings.map(|warning| ("  warning", palette.warn(&wrap(warning)))));
    }
    if let Some(check) = &report.boot_check {
        let state = match check.state {
            BootCheckState::Passed => palette.ok(&word(&check.state)),
            BootCheckState::Failed => palette.err(&word(&check.state)),
            BootCheckState::Pending => palette.warn(&word(&check.state)),
            _ => word(&check.state),
        };
        lines.push(("boot check", state));
    }
    if !report.failed_units.is_empty() {
        lines.push(("failed units", palette.err(&report.failed_units.join(", "))));
    }
    if let Some(action) = next_action(machine, report) {
        lines.push(("next step", palette.accent(&action)));
    }
    lines
}

fn next_action(machine: &Status, report: &Report) -> Option<String> {
    if let Some(trial) = &report.trial {
        match trial.phase {
            Phase::AwaitingConfirm if !machine.here => {
                return Some(format!(
                    "belay confirm {}  (or `belay rollback {}`)",
                    machine.host, machine.host
                ));
            }
            Phase::Activating | Phase::Checking | Phase::Confirming | Phase::RollingBack => {
                return Some(if machine.here {
                    "belay rollback  (to undo)".to_string()
                } else {
                    format!("belay rollback {}  (to undo)", machine.host)
                });
            }
            _ => {}
        }
    }
    if restart_owed(report).is_some() {
        return Some(if machine.here {
            "reboot when ready".to_string()
        } else {
            format!("belay restart {}", machine.host)
        });
    }
    None
}

#[cfg(test)]
mod tests;
