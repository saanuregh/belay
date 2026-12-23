//! What the command prints: the plan table, a line per settled host, the summary table, the
//! `--json` lines, and the run's exit code. Pure: callers print the returned text.

pub mod status;

use std::collections::BTreeMap;

use belay_protocol::{Protection, Report, exit};
use serde::Serialize;
use serde_json::json;

use crate::build::Toplevel;
use crate::inventory::{BuildOn, RestartWhen};
use crate::reach::Reached;

/// One row of `belay plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanRow {
    pub wave: i64,
    pub host: String,
    /// `None` when the system a deploy would build is not known.
    pub change: Option<Change>,
    /// The address that starts and confirms the trial.
    pub address: String,
    /// Where the system is built.
    pub build: BuildOn,
    /// Why the build runs there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_reason: Option<String>,
    pub restart: RestartWhen,
    /// From the current engine's `status`; `None` on a host not yet on belay.
    pub protection: Option<Protection>,
}

/// Whether a deploy would change a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change {
    Yes,
    /// The host runs that system, and the next boot starts it.
    None,
}

/// One host's line of `belay build`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuildRow {
    pub host: String,
    pub build: BuildOn,
    pub reason: String,
    /// The built system, now in the host's store.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toplevel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// How one host's run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// Runs the new system as asked.
    Done,
    /// Runs the new system; a restart it needs is owed and reported.
    RestartOwed,
    /// The trial failed and the host is cleanly back on the old system.
    RolledBack,
    BuildFailed,
    /// Refused before anything changed on the host.
    Refused,
    /// Skipped because an earlier wave failed.
    Skipped,
    /// The host's state needs a person: a rollback that was not clean, a loader mismatch.
    NeedsHuman,
    Interrupted,
}

/// What a deploy did about the restart a host needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartStep {
    /// The run did not get that far.
    #[serde(rename = "-")]
    Untried,
    /// None is needed.
    None,
    /// Needed, and left to the operator.
    Owed,
    Done,
    Failed,
    Interrupted,
}

/// One host's result, as a line, a summary row and a `{"type":"host"}` JSON line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostOutcome {
    pub host: String,
    pub outcome: Outcome,
    pub build: String,
    pub trial: String,
    pub restart: RestartStep,
    /// What the host runs now.
    pub runs: String,
    /// What the host boots by default.
    pub boots: String,
    /// The system this run deployed, when it got that far.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    /// What happened and the one command to act on it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The plan table's rows, in the order the hosts were reached. `toplevels` are the systems a deploy
/// would build, by host.
pub fn plan_rows(reached: &[Reached], toplevels: &BTreeMap<String, Toplevel>) -> Vec<PlanRow> {
    reached
        .iter()
        .map(|reached| PlanRow {
            wave: reached.host.deploy.wave,
            host: reached.host.name.clone(),
            change: toplevels
                .get(&reached.host.name)
                .map(|toplevel| change(reached.engine.as_ref(), &toplevel.out)),
            address: reached.target.address.clone(),
            build: reached.build.side.into(),
            build_reason: Some(reached.build.reason.clone()),
            restart: reached.host.deploy.restart.when,
            protection: reached.protection(),
        })
        .collect()
}

/// Whether the engine would find `system` unchanged: it runs, and it is the staged system or, with
/// nothing staged, the boot default.
fn change(engine: Option<&Report>, system: &str) -> Change {
    let unchanged = engine.is_some_and(|report| {
        let staged = report.boot.as_ref().and_then(|boot| boot.staged.as_deref());
        report.running == system && staged.or(report.boot_default.as_deref()) == Some(system)
    });
    if unchanged { Change::None } else { Change::Yes }
}

pub fn render_plan(rows: &[PlanRow]) -> String {
    let body = rows
        .iter()
        .map(|row| {
            let build = match &row.build_reason {
                Some(reason) => format!("{} ({reason})", word(&row.build)),
                None => word(&row.build),
            };
            vec![
                row.wave.to_string(),
                row.host.clone(),
                word_or_unknown(row.change.as_ref()),
                row.address.clone(),
                build,
                word(&row.restart),
                word_or_unknown(row.protection.as_ref()),
            ]
        })
        .collect::<Vec<_>>();
    table(
        &[
            "wave",
            "host",
            "change",
            "address",
            "build",
            "restart",
            "boot protection",
        ],
        &body,
    )
}

/// `plan --json`: one `{"type":"plan","hosts":[…]}` line.
pub fn plan_json(rows: &[PlanRow]) -> String {
    json!({"type": "plan", "hosts": rows}).to_string()
}

pub fn render_build(rows: &[BuildRow]) -> String {
    let body = rows
        .iter()
        .map(|row| {
            vec![
                row.host.clone(),
                word(&row.build),
                row.toplevel.clone().unwrap_or_else(|| "failed".to_string()),
            ]
        })
        .collect::<Vec<_>>();
    table(&["host", "build", "system"], &body)
}

/// `build --json`: one `{"type":"build","hosts":[…]}` line.
pub fn build_json(rows: &[BuildRow]) -> String {
    json!({"type": "build", "hosts": rows}).to_string()
}

pub fn render_outcome(outcome: &HostOutcome) -> String {
    let what = match outcome.outcome {
        Outcome::Done => "done",
        Outcome::RestartOwed => "done, restart needed",
        Outcome::RolledBack => "failed, rolled back to the old system",
        Outcome::BuildFailed => "build failed, nothing changed",
        Outcome::Refused => "refused, nothing changed",
        Outcome::Skipped => "skipped, nothing changed",
        Outcome::NeedsHuman => "needs a human",
        Outcome::Interrupted => "interrupted",
    };
    match &outcome.message {
        Some(message) => format!("{}: {what}; {message}", outcome.host),
        None => format!("{}: {what}", outcome.host),
    }
}

pub fn render_summary(outcomes: &[HostOutcome]) -> String {
    let body = outcomes
        .iter()
        .map(|outcome| {
            vec![
                outcome.host.clone(),
                outcome.build.clone(),
                outcome.trial.clone(),
                match outcome.restart {
                    RestartStep::Owed => "needed".to_string(),
                    step => word(&step),
                },
                outcome.runs.clone(),
                outcome.boots.clone(),
            ]
        })
        .collect::<Vec<_>>();
    table(
        &["host", "build", "trial", "restart", "runs", "boots"],
        &body,
    )
}

/// The `{"type":"host",…}` line printed as a host settles.
pub fn host_json(outcome: &HostOutcome) -> String {
    let mut value = json!({"type": "host"});
    if let (Some(line), serde_json::Value::Object(fields)) = (
        value.as_object_mut(),
        serde_json::to_value(outcome).unwrap_or_default(),
    ) {
        line.extend(fields);
    }
    value.to_string()
}

/// The last `--json` line.
pub fn summary_json(outcomes: &[HostOutcome], exit: i32) -> String {
    json!({"type": "summary", "hosts": outcomes, "exit": exit}).to_string()
}

/// The run's exit code. The most urgent outcome wins:
/// 130 when interrupted, else 4 when any host needs a human, else 1 when any host rolled back or
/// failed to build, else 3 when any host was refused before a change, else 0 (an owed restart
/// and hosts skipped after an earlier failure count as 0 on their own).
pub fn exit_code(outcomes: &[HostOutcome], interrupted: bool) -> i32 {
    let any = |kinds: &[Outcome]| {
        outcomes
            .iter()
            .any(|outcome| kinds.contains(&outcome.outcome))
    };
    if interrupted || any(&[Outcome::Interrupted]) {
        exit::INTERRUPTED
    } else if any(&[Outcome::NeedsHuman]) {
        exit::NEEDS_HUMAN
    } else if any(&[Outcome::RolledBack, Outcome::BuildFailed]) {
        exit::FAILED
    } else if any(&[Outcome::Refused]) {
        exit::REFUSED
    } else {
        exit::OK
    }
}

/// An enum's JSON name, e.g. `grub-reboot`.
pub fn word(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        other => format!("{other:?}"),
    }
}

fn word_or_unknown(value: Option<&impl Serialize>) -> String {
    value.map_or_else(|| "unknown".to_string(), word)
}

/// Left-aligned columns two spaces apart, a header line first, every line ending in `\n`.
fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|title| title.chars().count()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let header: Vec<String> = header.iter().map(|title| title.to_string()).collect();
    let mut text = String::new();
    for row in std::iter::once(&header).chain(rows) {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(&widths) {
            line.push_str(cell);
            line.extend(std::iter::repeat_n(' ', width - cell.chars().count() + 2));
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests;
