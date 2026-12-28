//! What `belay doctor` prints: machines that stand the same way together, the worst last, each problem with
//! what to do; with `-v` every check of every machine; in a log or with `--json` a line for each.

use std::time::Duration;

use itertools::Itertools;
use serde_json::json;

use super::next::Typed;
use crate::doctor::checks::{Advice, Check, Finding, Level, Machine, Part};
use crate::ui::{self, Palette};

/// Everything that was found.
#[derive(Debug)]
pub struct Diagnosis {
    pub belay: Finding,
    /// Whether a newer belay was looked for, with an answer.
    pub looked_up: bool,
    pub machines: Vec<Machine>,
    pub took: Duration,
}

impl Diagnosis {
    fn all_fine(&self) -> bool {
        let levels = self.machines.iter().map(Machine::level);
        levels
            .chain([self.belay.level])
            .all(|level| level == Level::Fine)
    }

    pub fn ready(&self) -> bool {
        self.machines.iter().all(Machine::ready)
    }

    /// Such as `5 machines: 3 ready, 2 not ready`.
    fn counts(&self) -> String {
        let ready = self
            .machines
            .iter()
            .filter(|machine| machine.ready())
            .count();
        let parts = [(ready, "ready"), (self.machines.len() - ready, "not ready")];
        let parts = parts
            .iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, words)| format!("{count} {words}"))
            .join(", ");
        format!("{}: {parts}", ui::counted(self.machines.len(), "machine"))
    }

    /// How to deploy the hosts that are ready when others are not.
    fn without_the_others(&self, typed: &Typed) -> Option<String> {
        let (ready, not): (Vec<&Machine>, Vec<&Machine>) = self
            .machines
            .iter()
            .filter(|machine| !machine.here)
            .partition(|machine| machine.ready());
        let names: Vec<&str> = ready.iter().map(|machine| machine.name.as_str()).collect();
        (!ready.is_empty() && !not.is_empty()).then(|| typed.deploy(&names))
    }

    fn checked(&self) -> String {
        let hosts = self.machines.iter().any(|machine| !machine.here);
        let checks = [
            (self.looked_up, "newest belay"),
            (hosts, "login"),
            (true, "open trials"),
            (hosts, "builds"),
            (hosts, "sudo"),
            (true, "failed boot"),
        ];
        let done = checks.iter().filter(|(done, _)| *done);
        format!("checked: {}", done.map(|(_, check)| check).join(", "))
    }
}

fn mark(level: Level, palette: Palette) -> String {
    match level {
        Level::Fine => palette.check_mark(),
        Level::Unknown => palette.idle_mark(),
        Level::Warning => palette.warn_mark(),
        Level::Problem => palette.cross_mark(),
    }
}

fn state(machine: &Machine) -> &'static str {
    if machine.ready() {
        "ready"
    } else {
        "not ready"
    }
}

fn name(machine: &Machine) -> String {
    if machine.here {
        format!("{} (here)", machine.name)
    } else {
        machine.name.clone()
    }
}

/// What there is to say, the worst first.
fn remarks(machine: &Machine) -> Vec<&Finding> {
    let mut remarks: Vec<&Finding> = machine
        .findings
        .iter()
        .filter(|finding| finding.level != Level::Fine)
        .collect();
    remarks.sort_by_key(|finding| std::cmp::Reverse(finding.level));
    remarks
}

/// A line of advice. One with a command is not wrapped, so that the command can be copied.
fn advice_line(advice: &Advice, indent: usize, width: usize, palette: Palette) -> String {
    let is_command = |part: &Part| matches!(part, Part::Command(_));
    let text = if advice.parts.iter().any(is_command) {
        let parts = advice.parts.iter().map(|part| match part {
            Part::Text(text) => text.clone(),
            Part::Command(command) => palette.bold(command),
        });
        format!("{}: {}", advice.label, parts.collect::<String>())
    } else {
        ui::wrap_indent(&advice.plain(), indent, width)
    };
    format!("{}{text}\n", " ".repeat(indent))
}

/// The report on a terminal.
pub fn render(diagnosis: &Diagnosis, typed: &Typed, width: usize, palette: Palette) -> String {
    const BELAY: &str = "this belay";
    let mut groups: Vec<(Level, Vec<&Finding>, Vec<&Machine>)> = Vec::new();
    for machine in &diagnosis.machines {
        let remarks = remarks(machine);
        match groups.iter_mut().find(|(_, others, _)| *others == remarks) {
            Some((.., machines)) => machines.push(machine),
            None => groups.push((machine.level(), remarks, vec![machine])),
        }
    }
    // Stable, so hosts stay in wave order.
    groups.sort_by_key(|(level, ..)| *level);
    let says_belay = diagnosis.belay.level != Level::Fine;
    let labels = groups.iter().map(|(.., machines)| state(machines[0]).len());
    let column = labels
        .chain(says_belay.then_some(BELAY.len()))
        .max()
        .unwrap_or(0);
    let line = |level, label: &str, text: &str| {
        format!(
            "{} {}  {}\n",
            mark(level, palette),
            palette.bold(&format!("{label:column$}")),
            ui::wrap_indent(text, column + 4, width)
        )
    };
    let advice = |finding: &Finding| -> String {
        let lines = finding.advice.iter();
        lines
            .map(|advice| advice_line(advice, 4, width, palette))
            .collect()
    };
    let mut out = String::new();
    if says_belay {
        out.push_str(&line(diagnosis.belay.level, BELAY, &diagnosis.belay.text));
        out.push_str(&advice(&diagnosis.belay));
    }
    for (level, remarks, machines) in &groups {
        let names = machines.iter().map(|machine| name(machine)).join(", ");
        out.push_str(&line(*level, state(machines[0]), &names));
        for finding in remarks {
            out.push_str(&format!(
                "    {}\n",
                ui::wrap_indent(&finding.text, 4, width)
            ));
            out.push_str(&advice(finding));
        }
    }
    out.push_str(&end(diagnosis, typed, palette));
    if diagnosis.all_fine() {
        let checked = ui::wrap_indent(&diagnosis.checked(), 0, width);
        out.push_str(&format!("{}\n", palette.dim(&checked)));
    }
    out
}

/// The counts, and how to go on.
fn end(diagnosis: &Diagnosis, typed: &Typed, palette: Palette) -> String {
    let took = format!(" · {}", ui::format_duration(diagnosis.took));
    let mut out = format!("{}{}\n", diagnosis.counts(), palette.dim(&took));
    if let Some(command) = diagnosis.without_the_others(typed) {
        let command = palette.bold(&command);
        out.push_str(&format!("to go on without them: {command}\n"));
    }
    out
}

/// Every check of every machine, for `-v` on a terminal.
pub fn checklist(diagnosis: &Diagnosis, typed: &Typed, width: usize, palette: Palette) -> String {
    let column = Check::FailedBoot.label().len();
    let indent = column + 6;
    let line = |level, label: &str, text: &str| {
        let text = ui::wrap_indent(text, indent, width);
        format!("  {} {label:column$}  {text}\n", mark(level, palette))
    };
    let row = |finding: &Finding| -> String {
        let advice = finding.advice.iter();
        let advice = advice.map(|advice| advice_line(advice, indent, width, palette));
        line(finding.level, finding.check.label(), &finding.text) + &advice.collect::<String>()
    };
    let mut out = format!(
        "{}\n{}\n",
        palette.bold("this belay"),
        row(&diagnosis.belay)
    );
    for machine in &diagnosis.machines {
        out.push_str(&format!("{}\n", palette.bold(&name(machine))));
        out.extend(machine.findings.iter().map(row));
        if machine.without_login() {
            out.push_str(&line(
                Level::Unknown,
                "the rest",
                "not checked without a login",
            ));
        }
        out.push('\n');
    }
    out + &end(diagnosis, typed, palette)
}

/// A line for each machine, and a last one with the counts. With `details` also what is fine.
pub fn log(diagnosis: &Diagnosis, details: bool, typed: &Typed) -> String {
    let said = |finding: &Finding| -> Vec<String> {
        let text = match finding.level {
            Level::Fine => format!("{}: {}", finding.check.label(), finding.text),
            _ => finding.text.clone(),
        };
        let advice = finding.advice.iter().map(Advice::plain);
        std::iter::once(text).chain(advice).collect()
    };
    let mut out = String::new();
    let mut line = |who: &str, parts: Vec<String>| {
        let parts = parts.join("; ").replace('\n', " | ");
        out.push_str(&format!("{who}: {parts}\n"));
    };
    let belay = &diagnosis.belay;
    if belay.level != Level::Fine {
        let mut parts = said(belay);
        parts[0] = format!("this belay {}", parts[0]);
        line("belay", parts);
    } else if details {
        line("belay", said(belay));
    }
    for machine in &diagnosis.machines {
        let findings = machine.findings.iter();
        let shown = findings.filter(|finding| details || finding.level != Level::Fine);
        let parts = std::iter::once(state(machine).to_string()).chain(shown.flat_map(said));
        line(&machine.name, parts.collect());
    }
    let mut parts = vec![diagnosis.counts(), ui::format_duration(diagnosis.took)];
    let go_on = diagnosis.without_the_others(typed);
    parts.extend(go_on.map(|command| format!("to go on without them: {command}")));
    line("summary", parts);
    out
}

/// The `{"type":"belay"}` line, then a `{"type":"doctor"}` line for each machine, with what is not fine.
pub fn json_lines(diagnosis: &Diagnosis) -> Vec<String> {
    let findings = |findings: &[&Finding]| -> Vec<serde_json::Value> {
        let findings = findings.iter();
        findings
            .map(|finding| {
                let level = match finding.level {
                    Level::Fine => "ok",
                    Level::Unknown => "unknown",
                    Level::Warning => "warning",
                    Level::Problem => "problem",
                };
                let fix = finding.advice.iter().find(|advice| advice.label == "fix");
                json!({
                    "check": finding.check.label().replace(' ', "-"),
                    "level": level,
                    "message": finding.text,
                    "fix": fix.map(Advice::what),
                })
            })
            .collect()
    };
    let belay = Some(&diagnosis.belay).filter(|belay| belay.level != Level::Fine);
    let belay: Vec<&Finding> = belay.into_iter().collect();
    let mut lines = vec![json!({"type": "belay", "findings": findings(&belay)}).to_string()];
    lines.extend(diagnosis.machines.iter().map(|machine| {
        json!({
            "type": "doctor",
            "host": machine.name,
            "ready": machine.ready(),
            "findings": findings(&remarks(machine)),
        })
        .to_string()
    }));
    lines
}

#[cfg(test)]
mod tests;
