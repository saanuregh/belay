//! How a switch of this machine ended, in words, and belay's exit code for it.
//!
//! A terminal gets a head and a row for each fact and command. A log gets a line for each, and the
//! activation's own lines, which were printed as they came.

use belay_protocol::{
    Phase, RefusalReason, Report, RestartReport, ResultKind, RollbackCause, TrialReport, exit,
    units,
};

use crate::cli::DeployGoal;
use crate::drive::words::{ASKED_FOR, not_passing, unclean};
use crate::engine::restart_owed;
use crate::error::{Error, Result};
use crate::interrupt;
use crate::restart::{command_here, summary};
use crate::ui::{self, Palette, Value, notice};

use super::activation::Activation;
use super::generations::Profile;
use super::helper::Ran;

/// What was tried, and how to do the same without belay.
pub struct Attempt<'a> {
    pub system: &'a str,
    pub goal: DeployGoal,
    /// The command that does the same without belay.
    pub way_out: String,
    /// The command that uses the system from the next boot on.
    pub at_next_boot: String,
    /// The command that tries it once more.
    pub again: String,
    /// The generation that a rollback goes back to.
    pub back_to: Option<u64>,
    /// The restart that this machine owed before.
    pub owed_before: Option<RestartReport>,
}

/// How it ended.
#[derive(Debug, Default)]
struct Told {
    code: i32,
    mark: Mark,
    head: String,
    /// What stands after the head, not in bold.
    rest: String,
    rows: Vec<(String, Value)>,
    /// The same in lines.
    log: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Mark {
    #[default]
    Good,
    Look,
    Bad,
}

impl Told {
    /// The same head on a terminal and in a log.
    fn new(code: i32, head: impl Into<String>) -> Told {
        let head = head.into();
        Told {
            code,
            mark: match code {
                exit::OK => Mark::Good,
                exit::REFUSED | exit::NEEDS_REBOOT | exit::PENDING | exit::INTERRUPTED => {
                    Mark::Look
                }
                _ => Mark::Bad,
            },
            log: vec![head.clone()],
            head,
            ..Told::default()
        }
    }

    /// Another head on a terminal.
    fn headed(mut self, head: impl Into<String>, rest: impl Into<String>) -> Told {
        (self.head, self.rest) = (head.into(), rest.into());
        self
    }

    fn row(&mut self, label: &str, value: Value) {
        self.rows.push((label.to_string(), value));
    }

    fn words(&mut self, label: &str, text: impl Into<String>) {
        self.row(label, Value::Words(text.into()));
    }

    /// Facts from lines that were not printed as they came, so a log lacks them too.
    fn swallowed(&mut self, rows: Vec<(String, String)>) {
        for (label, text) in rows {
            self.log.push(format!("{label}: {text}"));
            self.words(&label, text);
        }
    }

    fn print(&self, took: &str, palette: Palette) {
        if !palette.styled {
            for line in &self.log {
                ui::println_out(&format!("belay: {line}"));
            }
            return;
        }
        let mark = match self.mark {
            Mark::Good => palette.check_mark(),
            Mark::Look => palette.warn_mark(),
            Mark::Bad => palette.cross_mark(),
        };
        let rest = format!("{}{}", self.rest, palette.dim(took));
        ui::println_out(&ui::facts(palette, &mark, &self.head, &rest, &self.rows));
    }
}

/// Says how the attempt ended, and returns the exit code.
pub fn tell(ran: &Ran, attempt: &Attempt, profile: &Profile, palette: Palette) -> Result<i32> {
    let Some(report) = &ran.report else {
        return Err(without_report(ran));
    };
    let told = verdict(ran.code, report, ran.activation.as_ref(), attempt, profile);
    finish(ran, &told, palette)
}

/// Says how undoing the switch that ran ended. The old system back is what was asked for: 0.
pub fn tell_undone(ran: &Ran, profile: &Profile, palette: Palette) -> Result<i32> {
    let Some(trial) = ran.report.as_ref().and_then(|report| report.trial.as_ref()) else {
        return Err(without_report(ran));
    };
    let clean = trial.rollback.as_ref().is_some_and(|back| back.clean);
    let told = if trial.phase == Phase::RolledBack {
        let code = if clean { exit::OK } else { ran.code };
        rolled_back(code, trial, ran.activation.as_ref(), profile, true)
    } else {
        Told::new(
            ran.code,
            format!(
                "too late to undo it: {} runs; `belay rollback` again goes back",
                profile.name(&trial.new)
            ),
        )
    };
    finish(ran, &told, palette)
}

fn finish(ran: &Ran, told: &Told, palette: Palette) -> Result<i32> {
    // The live row stood in for them.
    for warning in ran.activation.iter().flat_map(|said| &said.warnings) {
        notice!(Warning, None, "warning: {warning}");
    }
    let took = ran.took.map_or_else(String::new, |took| {
        format!(" · {}", ui::format_seconds(took.as_secs()))
    });
    told.print(&took, palette);
    Ok(told.code)
}

/// The helper has said why, except when something ended it.
fn without_report(ran: &Ran) -> Error {
    if ran.code == exit::PENDING && interrupt::interrupted() {
        // Left at a second Ctrl-C.
        return Error::new(
            exit::INTERRUPTED,
            "stopped at once; the rollback goes on by itself; see `belay status`",
        );
    }
    let ended = match ran.code {
        exit::REFUSED | exit::INTERRUPTED => "nothing changed",
        exit::PENDING => GOES_ON,
        _ => "the switch ended without a report; see `belay status`",
    };
    let said = ran.activation.iter();
    let mut lines: Vec<&str> = said
        .flat_map(|said| said.helper.iter().chain(&said.warnings))
        .map(String::as_str)
        .collect();
    lines.push(ended);
    Error::new(ran.code, lines.join("\n  "))
}

const GOES_ON: &str = "the switch goes on by itself; see `belay status`";

/// `code` is the helper's exit status: the engine's, 100 when the system waits for a restart, or
/// 130 after a Ctrl-C.
fn verdict(
    code: i32,
    report: &Report,
    activation: Option<&Activation>,
    attempt: &Attempt,
    profile: &Profile,
) -> Told {
    let staged = report.boot.as_ref().and_then(|boot| boot.staged.as_deref());
    let before = profile.before(&report.running, staged);
    if code == exit::NEEDS_REBOOT {
        let mut told = Told::new(
            code,
            "the new system cannot replace the running one; it starts at the next boot",
        )
        .headed(
            "kept for the next boot:",
            format!(
                " {} cannot replace the running system",
                profile.short(attempt.system)
            ),
        );
        told.row(
            "when ready",
            Value::command(command_here(report.boot.as_ref())),
        );
        go_back(&mut told, "go back", before);
        return told;
    }
    if let Some(refusal) = &report.refusal {
        let output = refusal.output.trim();
        let mut told = Told::new(
            exit::REFUSED,
            if output.is_empty() {
                "refused; nothing changed".to_string()
            } else {
                format!("refused; nothing changed: {output}")
            },
        )
        .headed("refused; nothing changed", "");
        if !output.is_empty() {
            told.words("why", output);
        }
        if refusal.reason == RefusalReason::Inhibitors {
            told.log.push(format!(
                "to use the system from the next boot on:\n  {}",
                attempt.at_next_boot
            ));
            told.row("at next boot", Value::command(&attempt.at_next_boot));
        }
        return told;
    }
    let Some(trial) = &report.trial else {
        return without_trial(code, report, attempt, profile, before);
    };
    match trial.phase {
        Phase::Confirmed => kept(code, report, trial, activation, attempt, profile, before),
        Phase::RolledBack => {
            let here = code == exit::INTERRUPTED;
            let mut told = rolled_back(code, trial, activation, profile, here);
            if !here {
                told.log.push(format!(
                    "to switch anyway, without belay:\n  {}",
                    attempt.way_out
                ));
                told.row("without belay", Value::command(&attempt.way_out));
            }
            told
        }
        _ => Told::new(code, GOES_ON),
    }
}

/// Nothing was tried: the system runs already, or it was only kept for the next boot.
fn without_trial(
    code: i32,
    report: &Report,
    attempt: &Attempt,
    profile: &Profile,
    before: Option<u64>,
) -> Told {
    let system = profile.name(attempt.system);
    let short = profile.short(attempt.system);
    match code {
        exit::OK if report.result == ResultKind::Unchanged => Told::new(
            code,
            format!("{system} already runs and boots next; nothing to do"),
        )
        .headed("nothing to do:", format!(" {short} runs and boots next")),
        exit::OK if report.running == attempt.system => {
            Told::new(code, format!("{system} runs, and boots next again"))
                .headed(format!("{short} runs, and boots next again"), "")
        }
        exit::OK => {
            let mut told = Told::new(code, format!("{system} starts at the next boot"));
            go_back(&mut told, "go back", before);
            told
        }
        // Installing the boot loader is never cut short.
        exit::INTERRUPTED => Told::new(
            code,
            format!(
                "too late to stop: {system} starts at the next boot; `belay rollback` takes it back"
            ),
        ),
        _ => Told::new(code, "the switch did not finish; see `belay status`"),
    }
}

/// The new system runs.
fn kept(
    code: i32,
    report: &Report,
    trial: &TrialReport,
    activation: Option<&Activation>,
    attempt: &Attempt,
    profile: &Profile,
    before: Option<u64>,
) -> Told {
    let new = profile.name(&trial.new);
    let short = profile.short(&trial.new);
    let (head, mut rest) = match attempt.back_to {
        Some(number) => {
            let now = profile.number(&trial.new).filter(|now| *now != number);
            (
                format!("went back to generation {number}"),
                now.map_or_else(String::new, |now| format!(", now also generation {now}")),
            )
        }
        None => (format!("switched to {short}"), profile.version(&trial.new)),
    };
    let mut told = if code == exit::INTERRUPTED {
        Told::new(code, format!("too late to stop: switched to {new}"))
    } else {
        Told::new(code, format!("switched to {new}"))
    };
    let owed = restart_owed(report);
    // One that could not be kept may have broken the next boot.
    if owed.is_none() && code != exit::NEEDS_HUMAN {
        rest.push_str(" · no restart needed");
    }
    let too_late = if code == exit::INTERRUPTED {
        "too late to stop: "
    } else {
        ""
    };
    told = told.headed(format!("{too_late}{head}"), rest);
    if let Some(message) = &trial.message {
        told.log.push(message.clone());
        told.words(if code == exit::OK { "warning" } else { "why" }, message);
    }
    if let Some(services) = activation.and_then(Activation::services) {
        told.swallowed(vec![("services".to_string(), services)]);
    }
    match owed {
        Some(owed) => {
            let summary = summary(owed);
            told.log.push(format!("restart needed: {summary}"));
            let known = attempt.owed_before.as_ref().is_some_and(|before| {
                let was = |reason| before.reasons.contains(reason);
                before.needed && owed.reasons.iter().all(was)
            });
            let news = if known {
                "still needed, nothing new"
            } else {
                "needed"
            };
            told.words("restart", format!("{news}: {summary}"));
        }
        None => told.log.push("no restart needed".into()),
    }
    told.log.push(match before {
        Some(number) => format!("to go back to generation {number}: belay rollback"),
        None => "to go back: belay rollback".to_string(),
    });
    let label = if attempt.back_to.is_some() {
        "return"
    } else {
        "go back"
    };
    go_back(&mut told, label, before);
    told
}

fn go_back(told: &mut Told, label: &str, before: Option<u64>) {
    told.row(
        label,
        Value::Command {
            line: "belay rollback".to_string(),
            note: before.map_or_else(String::new, |number| format!("to generation {number}")),
        },
    );
}

/// `here` is whether this run of belay asked for it too.
fn rolled_back(
    code: i32,
    trial: &TrialReport,
    activation: Option<&Activation>,
    profile: &Profile,
    here: bool,
) -> Told {
    let old = profile.name(&trial.old);
    let short = profile.short(&trial.old);
    let clean = trial.rollback.as_ref().is_some_and(|back| back.clean);
    let cause = trial.rollback.as_ref().and_then(|back| back.cause);
    let asked = cause == Some(RollbackCause::Request);
    let checks = not_passing(&trial.checks);
    let stopped = code == exit::INTERRUPTED
        && match cause {
            // An engine that does not say. With a message the trial most likely decided it by itself, before
            // the Ctrl-C, and with checks that did not pass the time may have been up.
            None | Some(RollbackCause::Unknown) => trial.message.is_none() && checks.is_empty(),
            Some(_) => asked,
        };
    let mut told = if clean {
        let how = if stopped { "stopped" } else { "rolled back" };
        Told::new(code, format!("rolled back: {old} runs again"))
            .headed(format!("{how}: {short} runs again"), "")
    } else {
        let trouble = unclean(trial.rollback.as_ref());
        let mut told = Told::new(code, format!("needs a human: {trouble}"));
        told.mark = Mark::Bad;
        told.words("should run", &old);
        told
    };
    if asked {
        // What the trial said until then is not the cause.
        if !here {
            told.swallowed(vec![("why".to_string(), ASKED_FOR.to_string())]);
        }
    } else {
        // Without a message, someone may have ended it before the checks could pass.
        let label = if trial.message.is_some() {
            "why"
        } else {
            "not passing"
        };
        let facts: Vec<String> = trial.message.iter().cloned().chain(checks).collect();
        if !facts.is_empty() {
            told.swallowed(vec![(label.to_string(), facts.join("; "))]);
        }
    }
    if !clean {
        told.log.push(format!("it should run {old}"));
        told.log.push("look: belay status -v".to_string());
    }
    if let Some(activation) = activation
        && !stopped
        && !asked
    {
        told.swallowed(activation.failure());
    }
    if !clean {
        if let Some(activation) = activation {
            told.swallowed(activation.rollback_failure());
        }
        told.row("look", Value::command("belay status -v"));
    }
    if !stopped || !clean {
        let units = [
            units::trial_service(&trial.id),
            units::rollback_service(&trial.id),
        ];
        // journalctl adds the `.service`.
        let units = units.map(|unit| format!(" -u {}", unit.trim_end_matches(".service")));
        told.row(
            "full log",
            Value::command(format!("sudo journalctl{}", units.concat())),
        );
    }
    told
}

#[cfg(test)]
mod tests;
