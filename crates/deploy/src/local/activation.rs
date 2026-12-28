//! What an activation prints, in words: what it does now, which services it restarted, and what a unit
//! that failed said. The lines come from `belay-host local … --entries`.
//!
//! The words are those of nixpkgs' `switch-to-configuration`. A line that is not known is only kept for a
//! failure, so another wording costs detail here and never a switch.

use std::collections::{BTreeSet, VecDeque};

use belay_protocol::units;
use serde::Deserialize;

use crate::ui::plain_text;

/// Names in a list of services; more are counted.
const NAMED: usize = 3;
/// Lines that a failure shows.
const SHOWN: usize = 15;
/// Lines kept of a unit, for a failure.
const KEPT: usize = 400;
/// How the engine begins its own words.
const ENGINE: &str = "belay-host: ";
/// Every switch restarts these, so they say nothing about this one.
const ALWAYS: [&str; 2] = ["nixos-activation.service", "sysinit-reactivation.target"];

/// A line of the trial's journal, or of the helper itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub from: From,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    /// systemd, about belay's own units.
    Systemd,
    Activation,
    /// The unit that keeps the new system.
    Confirm,
    Rollback,
    /// `belay-host local`, or the engine it called.
    Helper,
}

impl Entry {
    /// The entry in a line of the helper's stdout; `None` for its other lines, such as the report.
    pub fn parse(line: &str) -> Option<Entry> {
        /// journalctl prints a message that is not UTF-8 as its bytes.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Message {
            Text(String),
            Bytes(Vec<u8>),
        }
        #[derive(Deserialize)]
        struct Line {
            #[serde(rename = "MESSAGE")]
            message: Message,
            #[serde(rename = "_PID")]
            pid: Option<String>,
            #[serde(rename = "_SYSTEMD_UNIT")]
            unit: Option<String>,
        }
        let line: Line = serde_json::from_str(line).ok()?;
        let text = match line.message {
            Message::Text(text) => text,
            Message::Bytes(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        };
        let from = match (line.pid.as_deref(), line.unit.as_deref()) {
            (Some("1"), _) => From::Systemd,
            (_, Some(unit)) if units::is_rollback(unit) => From::Rollback,
            (_, Some(unit)) if units::is_confirm(unit) => From::Confirm,
            (None, None) => From::Helper,
            _ => From::Activation,
        };
        Some(Entry {
            from,
            text: plain_text(&text),
        })
    }
}

/// A unit, and whether it is one of a user's.
type Unit = (String, bool);

/// What one run of `switch-to-configuration` said.
#[derive(Debug, Default)]
struct Run {
    stopped: BTreeSet<Unit>,
    started: BTreeSet<Unit>,
    restarted: BTreeSet<Unit>,
    failed: BTreeSet<Unit>,
    /// It ended well, so its last lines explain no failure.
    finished: bool,
    now: Option<String>,
    lines: VecDeque<String>,
}

/// What the activation said, and the rollback's own activation.
#[derive(Debug, Default)]
pub struct Activation {
    new: Run,
    back: Run,
    /// The way back began before any Ctrl-C.
    pub back_first: bool,
    /// What the helper said: why there was no trial, or how the boot loader was installed.
    pub helper: Vec<String>,
    /// The warnings of the engine that it called.
    pub warnings: Vec<String>,
}

impl Activation {
    pub fn take(&mut self, entry: &Entry) {
        let run = match entry.from {
            From::Systemd | From::Confirm => return,
            From::Helper => {
                let mut warns = false;
                for line in entry.text.lines() {
                    if let Some(warning) = line.strip_prefix(ENGINE) {
                        warns = true;
                        self.warnings.push(warning.to_string());
                    } else if let (true, Some(warning)) = (warns, self.warnings.last_mut()) {
                        // It has more than one line.
                        warning.push('\n');
                        warning.push_str(line);
                    } else {
                        let line = line.strip_prefix("belay: ").unwrap_or(line);
                        self.helper.push(line.to_string());
                    }
                }
                return;
            }
            From::Activation => &mut self.new,
            From::Rollback => &mut self.back,
        };
        for line in entry.text.lines() {
            run.take(line);
        }
    }

    /// What it does now, such as `restarting nginx`.
    pub fn now(&self) -> Option<&str> {
        self.new.now.as_deref()
    }

    /// `restarted a, b (user); started c; stopped d`. What was only reloaded kept running, so it is left out.
    pub fn services(&self) -> Option<String> {
        self.new.services()
    }

    /// What the units that failed said, or else the last lines of an activation that did not end well. Each
    /// with its label.
    pub fn failure(&self) -> Vec<(String, String)> {
        let mut told = self.new.failed_units();
        if told.is_empty() && !self.new.finished {
            told.extend(self.new.last_lines("activation"));
        }
        told
    }

    /// The last lines of a way back that did not end well. Its activation may have, and what came after
    /// that says what is wrong.
    pub fn rollback_failure(&self) -> Vec<(String, String)> {
        self.back.last_lines("rollback").into_iter().collect()
    }
}

impl Run {
    fn take(&mut self, line: &str) {
        // The worker's own words, which the report has too.
        if line.starts_with(ENGINE) {
            return;
        }
        if self.lines.len() == KEPT {
            self.lines.pop_front();
        }
        self.lines.push_back(line.to_string());
        if let Some((verb, user, names)) = units_line(line) {
            let units: Vec<Unit> = names
                .split(", ")
                .filter(|name| !ALWAYS.contains(name))
                .map(|name| (name.to_string(), user))
                .collect();
            if units.is_empty() {
                return;
            }
            let into = match verb {
                "stopping" => &mut self.stopped,
                "starting" | "started" => &mut self.started,
                "restarting" => &mut self.restarted,
                "failed" => &mut self.failed,
                _ => return,
            };
            into.extend(units.iter().cloned());
            if verb != "started" && verb != "failed" {
                self.now = Some(format!("{verb} {}", names_of(&units)));
            }
            return;
        }
        self.finished |= line.starts_with("finished switching to system configuration");
        let step = [
            (
                "activating the configuration",
                "running the activation script",
            ),
            ("setting up /etc", "setting up /etc"),
            ("restarting systemd", "restarting systemd"),
            ("reloading user units for", "reloading user units"),
            // From here on it starts what the new system wants, and names only some of it.
            (
                "restarting sysinit-reactivation.target",
                "starting services",
            ),
        ];
        if let Some((_, step)) = step.iter().find(|(start, _)| line.starts_with(start)) {
            self.now = Some((*step).to_string());
        }
    }

    fn services(&self) -> Option<String> {
        // A service whose socket starts again comes back once someone needs it.
        let socket = |(name, user): &Unit| {
            let stem = name.strip_suffix(".service")?;
            Some((format!("{stem}.socket"), *user))
        };
        let comes_back = |unit: &Unit| {
            self.started.contains(unit)
                || socket(unit).is_some_and(|socket| {
                    self.started.contains(&socket) || self.restarted.contains(&socket)
                })
        };
        let restarted: BTreeSet<&Unit> = self
            .restarted
            .iter()
            .chain(self.stopped.iter().filter(|unit| comes_back(unit)))
            .collect();
        let sockets: BTreeSet<Unit> = restarted.iter().filter_map(|unit| socket(unit)).collect();
        let part = |verb: &str, units: Vec<Unit>| {
            (!units.is_empty()).then(|| {
                let count = if units.len() > NAMED {
                    format!(" {}:", units.len())
                } else {
                    String::new()
                };
                format!("{verb}{count} {}", names_of(&units))
            })
        };
        let of = |units: &BTreeSet<Unit>| -> Vec<Unit> {
            units
                .iter()
                .filter(|unit| !restarted.contains(unit) && !sockets.contains(unit))
                .cloned()
                .collect()
        };
        let parts: Vec<String> = [
            part(
                "restarted",
                restarted
                    .iter()
                    .filter(|unit| !sockets.contains(unit))
                    .map(|unit| (*unit).clone())
                    .collect(),
            ),
            part("started", of(&self.started)),
            part("stopped", of(&self.stopped)),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    fn failed_units(&self) -> Vec<(String, String)> {
        let mut left = SHOWN;
        let mut told = Vec::new();
        for (unit, _) in &self.failed {
            let mut lines = said_by(&self.lines, unit);
            lines.drain(..lines.len().saturating_sub(left));
            left -= lines.len();
            if !lines.is_empty() {
                told.push((short(unit).to_string(), lines.join("\n")));
            }
        }
        told
    }

    fn last_lines(&self, label: &str) -> Option<(String, String)> {
        let from = self.lines.len().saturating_sub(SHOWN);
        let lines: Vec<&str> = self.lines.range(from..).map(String::as_str).collect();
        (!lines.is_empty()).then(|| (label.to_string(), lines.join("\n")))
    }
}

/// The verb of a line about units, whether they are a user's, and their names.
fn units_line(line: &str) -> Option<(&'static str, bool, &str)> {
    const STARTS: [(&str, &str, bool); 11] = [
        ("stopping the following units: ", "stopping", false),
        ("starting the following units: ", "starting", false),
        ("restarting the following units: ", "restarting", false),
        ("reloading the following units: ", "reloading", false),
        ("the following new units were started: ", "started", false),
        ("warning: the following units failed: ", "failed", false),
        ("stopping the following user units: ", "stopping", true),
        ("starting the following user units: ", "starting", true),
        ("restarting the following user units: ", "restarting", true),
        ("reloading the following user units: ", "reloading", true),
        ("warning: the following user units failed: ", "failed", true),
    ];
    STARTS.iter().find_map(|(start, verb, user)| {
        let names = line.strip_prefix(start)?;
        Some((*verb, *user, names))
    })
}

fn short(unit: &str) -> &str {
    unit.strip_suffix(".service").unwrap_or(unit)
}

/// `a, b (user), c, +63 more`.
fn names_of(units: &[Unit]) -> String {
    let mut names: Vec<String> = units
        .iter()
        .take(NAMED)
        .map(|(name, user)| {
            let whose = if *user { " (user)" } else { "" };
            format!("{}{whose}", short(name))
        })
        .collect();
    if units.len() > NAMED {
        names.push(format!("+{} more", units.len() - NAMED));
    }
    names.join(", ")
}

/// The journal lines of `unit` in what `systemctl status` printed about it, without the time, the host
/// and the program: its own ones, or systemd's when it said nothing itself.
fn said_by(lines: &VecDeque<String>, unit: &str) -> Vec<String> {
    let about = |line: &&String| {
        // `× caddy.service - Caddy`
        let mut words = line.split(' ');
        words.next().is_some_and(|mark| mark.chars().count() == 1) && words.next() == Some(unit)
    };
    let Some(at) = lines.iter().position(|line| about(&line)) else {
        return Vec::new();
    };
    let block = lines.iter().skip(at + 1);
    let logged: Vec<(bool, &str)> = block
        .take_while(|line| !line.starts_with(['×', '●', '○', '↻']))
        .filter_map(|line| journal_line(line))
        .collect();
    let own: Vec<String> = logged
        .iter()
        .filter(|(systemd, _)| !systemd)
        .map(|(_, text)| (*text).to_string())
        .collect();
    if own.is_empty() {
        logged
            .iter()
            .filter(|(_, text)| !text.starts_with("Starting "))
            .map(|(_, text)| (*text).to_string())
            .collect()
    } else {
        own
    }
}

/// `Dec 28 15:53:49 desk caddy[123]: text`: whether systemd said it, and the text.
fn journal_line(line: &str) -> Option<(bool, &str)> {
    let mut rest = line;
    let mut words = [""; 4];
    for word in &mut words {
        let (first, after) = rest.trim_start().split_once(' ')?;
        (*word, rest) = (first, after);
    }
    let time = words[2];
    if time.len() != 8 || time.bytes().filter(|byte| *byte == b':').count() != 2 {
        return None;
    }
    let (program, text) = rest.split_once(": ")?;
    Some((program == "systemd[1]", text))
}

#[cfg(test)]
mod tests;
