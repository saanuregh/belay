//! What `belay status` prints: a row per machine, with `-v` its details below, or a `--json` line.

use belay_protocol::{
    BootCheckState, BootReport, Phase, Protection, RefusalReason, Report, TrialReport, exit,
};
use itertools::Itertools;
use serde_json::json;

use super::next::Typed;
use super::word;
use crate::drive::words;
use crate::engine::{open_trial, restart_owed};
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
    /// SSH connected at none of its addresses; what ssh said.
    Unreachable(String),
    /// It answered with something else than a report; the message says what.
    Unreadable(String),
}

/// How a machine stands, from the best to the worst: its mark, and what it counts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Condition {
    Ok,
    NotOnBelay,
    RestartNeeded,
    OnTrial,
    NeedsAttention,
    Unreadable,
    Unreachable,
}

impl Condition {
    pub fn of(machine: &Status) -> Condition {
        match &machine.found {
            Found::Report(report) => notes(report)
                .into_iter()
                .map(|(condition, _)| condition)
                .max()
                .unwrap_or(Condition::Ok),
            Found::NoEngine => Condition::NotOnBelay,
            Found::Unreachable(_) => Condition::Unreachable,
            Found::Unreadable(_) => Condition::Unreadable,
        }
    }

    fn mark(self, palette: Palette) -> String {
        match self {
            Condition::Ok => palette.check_mark(),
            Condition::NotOnBelay => palette.idle_mark(),
            Condition::RestartNeeded => palette.warn_mark(),
            Condition::OnTrial => palette.active_mark(),
            Condition::NeedsAttention | Condition::Unreadable | Condition::Unreachable => {
                palette.cross_mark()
            }
        }
    }

    fn counted(self, count: usize) -> String {
        let words = match self {
            Condition::Ok => "ok",
            Condition::NotOnBelay => "not on belay yet",
            Condition::RestartNeeded => "restart needed",
            Condition::OnTrial => "on trial",
            Condition::NeedsAttention if count == 1 => "needs attention",
            Condition::NeedsAttention => "need attention",
            Condition::Unreadable => "not readable",
            Condition::Unreachable => "unreachable",
        };
        format!("{count} {words}")
    }
}

/// The table; then with `details` what it leaves out of each machine that was read; on a terminal also
/// the counts and what to run next.
pub fn render(machines: &[Status], details: bool, typed: &Typed, palette: Palette) -> String {
    let all: Vec<&Status> = machines.iter().collect();
    render_some(machines, &all, details, typed, palette)
}

/// The rows and details of the `shown` machines, and what to say about all of them.
fn render_some(
    machines: &[Status],
    shown: &[&Status],
    details: bool,
    typed: &Typed,
    palette: Palette,
) -> String {
    let rows: Vec<Vec<String>> = shown.iter().map(|machine| row(machine, palette)).collect();
    let host = if palette.styled { "  host" } else { "host" };
    let mut text = ui::table(
        palette,
        &[host, "runs", "next boot", "restart", "notes"],
        &rows,
        &["runs", "next boot"],
    );
    if details {
        for machine in shown {
            if let Found::Report(report) = &machine.found {
                text.push_str(&format!("\n{}\n", palette.bold(&name(machine))));
                for (name, value) in detailed(machine, report, typed, palette) {
                    text.push_str(&format!("  {name:<15}  {value}\n"));
                }
            }
        }
    }
    if palette.styled {
        text.push('\n');
        if machines.len() > 1 {
            text.push_str(&format!("{}\n", counts(machines)));
        }
        for (when, command) in next_steps(machines, details, typed) {
            text.push_str(&format!("{when}: {}\n", palette.bold(&command)));
        }
        if text.ends_with("\n\n") {
            text.pop();
        }
    }
    text
}

/// [`render`] in at most `height` lines: without machines that are ok as far as needed, which it says.
pub fn render_within(
    machines: &[Status],
    details: bool,
    typed: &Typed,
    palette: Palette,
    height: usize,
) -> String {
    let mut shown: Vec<&Status> = machines.iter().collect();
    loop {
        let hidden = machines.len() - shown.len();
        let mut text = render_some(machines, &shown, details, typed, palette);
        if hidden > 0 {
            text.push_str(&format!("… {hidden} ok machines not shown\n"));
        }
        let ok = shown
            .iter()
            .rposition(|machine| Condition::of(machine) == Condition::Ok);
        match ok {
            Some(ok) if text.lines().count() > height => shown.remove(ok),
            _ => return text,
        };
    }
}

/// The machines in words, such as `4 machines: 3 ok, 1 unreachable`.
fn counts(machines: &[Status]) -> String {
    let parts = machines
        .iter()
        .map(Condition::of)
        .sorted()
        .dedup_with_count()
        .map(|(count, condition)| condition.counted(count))
        .join(", ");
    format!("{} machines: {parts}", machines.len())
}

/// What to run next, each with when to run it.
fn next_steps(machines: &[Status], details: bool, typed: &Typed) -> Vec<(&'static str, String)> {
    let mut steps = Vec::new();
    let hosts = |wanted: &dyn Fn(&Report) -> bool| -> Vec<&Status> {
        machines
            .iter()
            .filter(|machine| matches!(&machine.found, Found::Report(report) if wanted(report)))
            .collect()
    };
    fn names<'a>(machines: &[&'a Status]) -> Vec<&'a str> {
        machines.iter().map(|on| on.host.as_str()).collect()
    }
    let attention: Vec<&Status> = machines
        .iter()
        .filter(|machine| Condition::of(machine) == Condition::NeedsAttention)
        .collect();
    if !attention.is_empty() && !details {
        steps.push(("look", typed.status(&names(&attention))));
    }
    for machine in hosts(&awaits_confirm) {
        if !machine.here {
            steps.push(("to keep it", typed.confirm(&machine.host)));
        }
    }
    let owed = hosts(&|report| open_trial(report).is_none() && restart_owed(report).is_some());
    let (here, others): (Vec<&Status>, Vec<&Status>) =
        owed.into_iter().partition(|machine| machine.here);
    if !others.is_empty() {
        steps.push(("when ready", typed.restart(&names(&others))));
    }
    for machine in here {
        if let Found::Report(report) = &machine.found {
            let command = restart::command_here(report.boot.as_ref());
            steps.push(("when ready", command.to_string()));
        }
    }
    steps
}

fn awaits_confirm(report: &Report) -> bool {
    report
        .trial
        .as_ref()
        .is_some_and(|trial| trial.phase == Phase::AwaitingConfirm)
}

fn name(machine: &Status) -> String {
    if machine.here {
        format!("{} (here)", machine.host)
    } else {
        machine.host.clone()
    }
}

/// The `{"type":"status"}` line: the engine's report, or why there is none.
pub fn json(machine: &Status) -> String {
    let mut line = json!({"type": "status", "host": machine.host, "address": machine.address});
    match &machine.found {
        Found::Report(report) => line["report"] = json!(report),
        Found::NoEngine => line["report"] = json!(null),
        Found::Unreachable(why) => {
            let (host, address) = (&machine.host, &machine.address);
            line["error"] = json!(format!("cannot reach {host} at {address} over SSH: {why}"));
        }
        Found::Unreadable(error) => line["error"] = json!(error),
    }
    line.to_string()
}

fn row(machine: &Status, palette: Palette) -> Vec<String> {
    let mark = Condition::of(machine).mark(palette);
    let host = palette.marked(&mark, &palette.bold(&name(machine)));
    let without_report = |note: String| ["-".to_string(), "-".into(), "-".into(), note];
    let cells = match &machine.found {
        Found::Report(report) => {
            let next = match words::next_boot(report) {
                Some(next) if next == report.running => "same",
                Some(next) => words::short(next),
                None => "unknown",
            };
            let restart = match restart_owed(report) {
                Some(_) => "needed",
                None => "no",
            };
            let notes = notes(report).into_iter().map(|(_, note)| note).join("; ");
            [
                words::short(&report.running).to_string(),
                next.to_string(),
                restart.to_string(),
                notes,
            ]
        }
        Found::NoEngine => without_report("not on belay yet".to_string()),
        Found::Unreachable(why) => without_report(noted("unreachable", why)),
        Found::Unreadable(why) => without_report(noted("not readable", why)),
    };
    std::iter::once(host).chain(cells).collect()
}

fn noted(what: &str, why: &str) -> String {
    match why {
        "" => what.to_string(),
        why => format!("{what}: {}", why.replace('\n', " ")),
    }
}

/// Only what is worth a look, each with how the machine stands because of it.
fn notes(report: &Report) -> Vec<(Condition, String)> {
    use Condition::{NeedsAttention, OnTrial, RestartNeeded};
    let mut notes = Vec::new();
    let mut note = |condition, text: &str| notes.push((condition, text.to_string()));
    if let Some(trial) = &report.trial {
        let refusal = report.refusal.as_ref().map(|refusal| &refusal.reason);
        match trial.phase {
            Phase::Confirmed if trial.confirm_exit.is_some_and(|code| code != exit::OK) => {
                note(
                    NeedsAttention,
                    "last switch not kept for the next boot; see `-v`",
                );
            }
            Phase::Confirmed => {}
            // Old news once something else was switched to without belay.
            Phase::RolledBack if ended_well(report, trial) && report.running != trial.old => {}
            Phase::RolledBack if refusal == Some(&RefusalReason::InitInterface) => {
                note(RestartNeeded, "kept for next boot");
            }
            Phase::RolledBack if refusal.is_some() => {
                note(NeedsAttention, "last switch refused");
            }
            Phase::RolledBack if ended_well(report, trial) => {
                note(NeedsAttention, "last switch rolled back");
            }
            Phase::RolledBack => {
                note(NeedsAttention, "last switch rolled back, but not cleanly");
            }
            _ => note(OnTrial, &format!("on trial: {}", words::phase(trial))),
        }
    }
    if let Some(owed) = restart_owed(report) {
        note(RestartNeeded, &restart::summary(owed));
    }
    match report.boot_check.as_ref().map(|check| check.state) {
        Some(BootCheckState::Pending) => note(OnTrial, "boot check still running"),
        Some(BootCheckState::Failed) => note(NeedsAttention, "boot check failed"),
        _ => {}
    }
    if let Some(boot) = &report.boot {
        let unprotected = usize::from(says_unprotected(boot));
        if boot.warnings.len() > unprotected {
            note(NeedsAttention, "boot warning; see `-v`");
        } else if unprotected > 0 && restart_owed(report).is_some() {
            note(RestartNeeded, "no boot protection; see `-v`");
        }
    }
    match report.failed_units.as_slice() {
        [] => {}
        [unit] => note(NeedsAttention, &format!("1 failed unit: {unit}")),
        units => note(
            NeedsAttention,
            &format!("{} failed units: {}", units.len(), units.join(", ")),
        ),
    }
    notes
}

/// Whether one of the boot warnings only says why this host has no protection, which matters while a
/// restart is needed. The engine gives exactly one when the configured protection resolves to `none`.
fn says_unprotected(boot: &BootReport) -> bool {
    boot.protection == Protection::None && boot.resolved_from.is_some() && !boot.warnings.is_empty()
}

/// Whether a trial that is over left the old system as it was: refused before it changed anything,
/// or cleanly rolled back.
fn ended_well(report: &Report, trial: &TrialReport) -> bool {
    report.refusal.is_some() || trial.rollback.as_ref().is_some_and(|back| back.clean)
}

fn detailed(
    machine: &Status,
    report: &Report,
    typed: &Typed,
    palette: Palette,
) -> Vec<(&'static str, String)> {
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
        words::next_boot(report).map_or_else(|| "unknown".to_string(), path_display),
    ));
    lines.push((
        "restart",
        restart_owed(report).map_or_else(
            || "not needed".to_string(),
            |owed| wrap(&format!("needed: {}", restart::why(owed))),
        ),
    ));
    if let Some(trial) = &report.trial {
        lines.push((
            "last switch",
            format!("{}, {}", trial.id, words::phase(trial)),
        ));
        lines.push(("  from", path_display(&trial.old)));
        lines.push(("  to", path_display(&trial.new)));
        for check in &trial.checks {
            let state = word(&check.state);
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
        lines.extend(warnings.map(|warning| ("  warning", wrap(warning))));
    }
    if let Some(check) = &report.boot_check {
        lines.push(("boot check", word(&check.state)));
    }
    if !report.failed_units.is_empty() {
        lines.push(("failed units", wrap(&report.failed_units.join(", "))));
    }
    if open_trial(report).is_some() {
        let hosts: &[&str] = if machine.here { &[] } else { &[&machine.host] };
        lines.push(("to undo it", typed.rollback(hosts)));
    }
    lines
}

#[cfg(test)]
mod tests;
