//! What the command prints: the plan table, a line per settled host, the summary table, the
//! `--json` lines, and the run's exit code. Pure: callers print the returned text.

pub mod status;

use std::collections::BTreeMap;

use belay_protocol::{Protection, Report, exit};
use itertools::Itertools;
use serde::Serialize;
use serde_json::json;

use crate::build::Toplevel;
use crate::error::Error;
use crate::inventory::{BuildOn, RestartWhen};
use crate::reach::Reached;
use crate::ui::{self, Palette};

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

#[cfg(test)]
pub fn render_plan(rows: &[PlanRow]) -> String {
    render_plan_styled(rows, Palette::plain())
}

pub fn render_plan_styled(rows: &[PlanRow], palette: Palette) -> String {
    let body = rows
        .iter()
        .map(|row| {
            let build = match &row.build_reason {
                Some(reason) => {
                    if palette.styled {
                        format!(
                            "{} {}",
                            word(&row.build),
                            palette.dim(&format!("({reason})"))
                        )
                    } else {
                        format!("{} ({reason})", word(&row.build))
                    }
                }
                None => word(&row.build),
            };
            let change = match row.change {
                Some(Change::Yes) => palette.warn_bold("yes"),
                Some(Change::None) => palette.dim("none"),
                None => palette.warn("unknown"),
            };
            let protection = match row.protection {
                Some(
                    Protection::Counting
                    | Protection::Oneshot
                    | Protection::GrubReboot
                    | Protection::Kexec,
                ) => palette.ok(&word_or_unknown(row.protection.as_ref())),
                Some(Protection::None) => palette.warn("none"),
                _ => palette.dim(&word_or_unknown(row.protection.as_ref())),
            };
            vec![
                palette.info(&row.wave.to_string()),
                palette.bold(&row.host),
                change,
                row.address.clone(),
                build,
                word(&row.restart),
                protection,
            ]
        })
        .collect::<Vec<_>>();
    let mut out = ui::table(
        palette,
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
    );
    if palette.styled && !rows.is_empty() {
        out.push_str(&plan_footer(rows, palette));
    }
    out
}

fn plan_footer(rows: &[PlanRow], palette: Palette) -> String {
    let waves = rows.iter().map(|row| row.wave).unique().count();
    let updating = rows
        .iter()
        .filter(|r| r.change == Some(Change::Yes))
        .count();
    let unchanged = rows
        .iter()
        .filter(|r| r.change == Some(Change::None))
        .count();
    let unknown = rows.iter().filter(|r| r.change.is_none()).count();
    let mut parts = Vec::new();
    if updating > 0 {
        parts.push(palette.warn(&format!("{updating} to update")));
    }
    if unchanged > 0 {
        parts.push(palette.dim(&format!("{unchanged} unchanged")));
    }
    if unknown > 0 {
        parts.push(palette.warn(&format!("{unknown} unknown")));
    }
    let host_word = if rows.len() == 1 { "host" } else { "hosts" };
    let wave_word = if waves == 1 { "wave" } else { "waves" };
    format!(
        "\n{} {} across {} {}: {}\n",
        palette.bold(&rows.len().to_string()),
        host_word,
        waves,
        wave_word,
        parts.join(&palette.dim(", "))
    )
}

/// `plan --json`: one `{"type":"plan","hosts":[…]}` line, with the hosts that a deploy would refuse now
/// under `refused`.
pub fn plan_json(rows: &[PlanRow], refused: &[(String, Error)]) -> String {
    let refused: Vec<_> = refused
        .iter()
        .map(|(host, error)| json!({"host": host, "error": error.to_string()}))
        .collect();
    json!({"type": "plan", "hosts": rows, "refused": refused}).to_string()
}

#[cfg(test)]
pub fn render_build(rows: &[BuildRow]) -> String {
    render_build_styled(rows, Palette::plain())
}

pub fn render_build_styled(rows: &[BuildRow], palette: Palette) -> String {
    let body = rows
        .iter()
        .map(|row| {
            let system = match &row.toplevel {
                Some(path) => {
                    if palette.styled {
                        format!("{} {}", palette.check_mark(), palette.dim(path))
                    } else {
                        path.clone()
                    }
                }
                None => {
                    if palette.styled {
                        format!("{} {}", palette.cross_mark(), palette.err("failed"))
                    } else {
                        "failed".to_string()
                    }
                }
            };
            vec![palette.bold(&row.host), word(&row.build), system]
        })
        .collect::<Vec<_>>();
    ui::table(palette, &["host", "build", "system"], &body)
}

/// `build --json`: one `{"type":"build","hosts":[…]}` line.
pub fn build_json(rows: &[BuildRow]) -> String {
    json!({"type": "build", "hosts": rows}).to_string()
}

#[cfg(test)]
pub fn render_outcome(outcome: &HostOutcome) -> String {
    render_outcome_styled(outcome, Palette::plain())
}

pub fn render_outcome_styled(outcome: &HostOutcome, palette: Palette) -> String {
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
    if !palette.styled {
        return match &outcome.message {
            Some(message) => format!("{}: {what}; {message}", outcome.host),
            None => format!("{}: {what}", outcome.host),
        };
    }
    let (mark, styled_what) = match outcome.outcome {
        Outcome::Done => (palette.check_mark(), palette.ok(what)),
        Outcome::RestartOwed => (palette.warn_mark(), palette.warn(what)),
        Outcome::RolledBack | Outcome::BuildFailed | Outcome::NeedsHuman => {
            (palette.cross_mark(), palette.err(what))
        }
        Outcome::Refused | Outcome::Interrupted => (palette.warn_mark(), palette.warn(what)),
        Outcome::Skipped => (palette.dim("–"), palette.dim(what)),
    };
    match &outcome.message {
        Some(message) => format!(
            "{mark} {}: {styled_what}{}",
            palette.bold(&outcome.host),
            palette.dim(&format!("; {message}"))
        ),
        None => format!("{mark} {}: {styled_what}", palette.bold(&outcome.host)),
    }
}

#[cfg(test)]
pub fn render_summary(outcomes: &[HostOutcome]) -> String {
    render_summary_styled(outcomes, Palette::plain())
}

pub fn render_summary_styled(outcomes: &[HostOutcome], palette: Palette) -> String {
    let body = outcomes
        .iter()
        .map(|outcome| {
            let trial = match outcome.trial.as_str() {
                "kept" => palette.ok(&outcome.trial),
                "unchanged" => palette.dim(&outcome.trial),
                "staged" => palette.info(&outcome.trial),
                "rolled-back" | "build-failed" | "needs-human" => palette.err(&outcome.trial),
                "refused" | "interrupted" => palette.warn(&outcome.trial),
                "skipped" => palette.dim(&outcome.trial),
                _ => outcome.trial.clone(),
            };
            let restart = match outcome.restart {
                RestartStep::Owed => palette.warn_bold("needed"),
                RestartStep::Done => palette.ok("done"),
                RestartStep::Failed => palette.err("failed"),
                RestartStep::Interrupted => palette.warn("interrupted"),
                RestartStep::None => palette.dim("none"),
                RestartStep::Untried => palette.dim("-"),
            };
            let paint_sys = |s: &str| match s {
                "new" => palette.ok(s),
                "old" | "-" => palette.dim(s),
                _ => palette.warn(s),
            };
            vec![
                palette.bold(&outcome.host),
                outcome.build.clone(),
                trial,
                restart,
                paint_sys(&outcome.runs),
                paint_sys(&outcome.boots),
            ]
        })
        .collect::<Vec<_>>();
    ui::table(
        palette,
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
/// 4 when any host needs a human, else 130 when interrupted, else 1 when any host rolled back or
/// failed to build, else 3 when any host was refused before a change, else 0 (an owed restart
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

fn word_or_unknown(value: Option<&impl Serialize>) -> String {
    value.map_or_else(|| "unknown".to_string(), word)
}

#[cfg(test)]
mod tests;
