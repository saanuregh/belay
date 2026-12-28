//! What the command prints: the table of `belay build`, the `--json` lines, and the run's exit code. Pure: callers print the returned text.

pub mod doctor;
pub mod ending;
pub mod next;
pub mod plan;
pub mod status;

use belay_protocol::exit;
use serde::Serialize;
use serde_json::json;

use self::ending::Look;
use crate::inventory::BuildOn;
use crate::ui::{self, Palette};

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
    /// What happened, the cause first, for the report on a terminal.
    #[serde(skip)]
    pub details: Vec<String>,
    #[serde(skip)]
    pub look: Option<Look>,
}

pub fn render_build(rows: &[BuildRow], palette: Palette) -> String {
    let body = rows
        .iter()
        .map(|row| {
            let system = match &row.toplevel {
                Some(path) => palette.marked(&palette.check_mark(), path),
                None => palette.marked(&palette.cross_mark(), "failed"),
            };
            vec![
                palette.bold(&row.host),
                row.build.words().to_string(),
                system,
            ]
        })
        .collect::<Vec<_>>();
    ui::table(palette, &["host", "build", "system"], &body, &["build"])
}

/// `build --json`: one `{"type":"build","hosts":[…]}` line.
pub fn build_json(rows: &[BuildRow]) -> String {
    json!({"type": "build", "hosts": rows}).to_string()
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
/// 4 when any host needs a human, else 130 when interrupted, else 1 when any host rolled back or
/// failed to build, else 3 when any host was refused before a change on it (others may have
/// switched), else 0 (an owed restart
/// and hosts skipped after an earlier failure count as 0 on their own).
pub fn exit_code(outcomes: &[HostOutcome], interrupted: bool) -> i32 {
    let any = |kinds: &[Outcome]| {
        outcomes
            .iter()
            .any(|outcome| kinds.contains(&outcome.outcome))
    };
    if any(&[Outcome::NeedsHuman]) {
        exit::NEEDS_HUMAN
    } else if interrupted || any(&[Outcome::Interrupted]) {
        exit::INTERRUPTED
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

#[cfg(test)]
mod tests;
