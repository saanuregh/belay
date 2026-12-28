//! What `belay plan` and `deploy --ask` show: a row per host, or a `--json` line.

use std::collections::BTreeMap;

use belay_protocol::{Protection, Report};
use itertools::Itertools;
use serde::Serialize;
use serde_json::json;

use super::word;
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
    /// Whether belay chose that side.
    #[serde(skip)]
    pub build_chosen: bool,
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

/// The plan table's rows, in the order the hosts were reached. `toplevels` are the systems a deploy
/// would build, by host.
pub fn rows(reached: &[Reached], toplevels: &BTreeMap<String, Toplevel>) -> Vec<PlanRow> {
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
            build_chosen: reached.build.chosen,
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

/// The table, then why belay builds on a host by its own choice (with `reasons` where it
/// builds each), then the counts, with the `left_out` hosts that are not in the plan.
pub fn render(rows: &[PlanRow], left_out: usize, reasons: bool, palette: Palette) -> String {
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            vec![
                row.wave.to_string(),
                palette.bold(&row.host),
                match row.change {
                    Some(Change::Yes) => palette.bold("yes"),
                    Some(Change::None) => "none".to_string(),
                    None => "unknown".to_string(),
                },
                row.address.clone(),
                row.build.words().to_string(),
                word(&row.restart),
                protection(row.protection, palette),
            ]
        })
        .collect();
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
        &["address", "restart"],
    );
    let told: String = rows
        .iter()
        .filter(|row| reasons || (row.build_chosen && row.build == BuildOn::Target))
        .filter_map(|row| {
            let reason = row.build_reason.as_ref()?;
            let line = format!("{}: {reason}", row.host);
            Some(if palette.styled {
                format!("{}\n", ui::wrap_indent(&line, 0, ui::terminal_width()))
            } else {
                line + "\n"
            })
        })
        .collect();
    if !told.is_empty() {
        out.push_str(&format!("\n{told}"));
    }
    if palette.styled && !rows.is_empty() {
        out.push_str(&counts(rows, left_out));
    }
    out
}

/// Whether a restart of the host falls back to the old system when the new one does not come up, and how.
fn protection(protection: Option<Protection>, palette: Palette) -> String {
    match protection {
        None => "not on belay yet".to_string(),
        Some(Protection::None) => palette.marked(&palette.warn_mark(), "none"),
        Some(
            protected @ (Protection::Counting
            | Protection::Oneshot
            | Protection::GrubReboot
            | Protection::Kexec),
        ) => format!("yes ({})", word(&protected)),
        Some(other) => word(&other),
    }
}

fn counts(rows: &[PlanRow], left_out: usize) -> String {
    let count = |change| rows.iter().filter(|row| row.change == change).count();
    let parts = [
        (count(Some(Change::Yes)), "to update"),
        (count(Some(Change::None)), "unchanged"),
        (count(None), "unknown"),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, words)| format!("{count} {words}"))
    .join(", ");
    let waves = rows.iter().map(|row| row.wave).unique().count();
    let waves = ui::counted(waves, "wave");
    if left_out == 0 {
        return format!(
            "\n{} in {waves}: {parts}\n",
            ui::counted(rows.len(), "host")
        );
    }
    let hosts = ui::counted(rows.len() + left_out, "host");
    format!("\n{hosts}: {parts} in {waves}, {left_out} not in this plan\n")
}

/// `plan --json`: one `{"type":"plan","hosts":[…]}` line, with the hosts that a deploy would refuse now
/// under `refused`.
pub fn json_line(rows: &[PlanRow], refused: &[(String, Error)]) -> String {
    let refused: Vec<_> = refused
        .iter()
        .map(|(host, error)| json!({"host": host, "error": error.to_string()}))
        .collect();
    json!({"type": "plan", "hosts": rows, "refused": refused}).to_string()
}

#[cfg(test)]
mod tests;
