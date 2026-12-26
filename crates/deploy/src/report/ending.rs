//! How a deploy ends on the screen: one report in which hosts that ended the same way stand together,
//! the worst last, then the counts and the commands to run next. In a log, a line per host instead.

use std::time::Duration;

use itertools::Itertools;

use super::{HostOutcome, Outcome, RestartStep};
use crate::ssh::quote;
use crate::ui::{self, Palette};

/// How a host ended, in the one word that belay uses for it everywhere, from the best to the worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ending {
    Switched,
    Unchanged,
    KeptForNextBoot,
    Skipped,
    RestartNeeded,
    Refused,
    Interrupted,
    BuildFailed,
    RolledBack,
    NeedsHuman,
}

impl Ending {
    pub fn of(outcome: &HostOutcome) -> Ending {
        match (outcome.outcome, outcome.trial.as_str()) {
            (Outcome::Done, "unchanged") => Ending::Unchanged,
            (Outcome::Done, "staged") if outcome.restart != RestartStep::Done => {
                Ending::KeptForNextBoot
            }
            (Outcome::Done, _) => Ending::Switched,
            (Outcome::RestartOwed, _) => Ending::RestartNeeded,
            (Outcome::RolledBack, _) => Ending::RolledBack,
            (Outcome::BuildFailed, _) => Ending::BuildFailed,
            (Outcome::Refused, _) => Ending::Refused,
            (Outcome::Skipped, _) => Ending::Skipped,
            (Outcome::NeedsHuman, _) => Ending::NeedsHuman,
            (Outcome::Interrupted, _) => Ending::Interrupted,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Ending::Switched => "switched",
            Ending::Unchanged => "unchanged",
            Ending::KeptForNextBoot => "kept for next boot",
            Ending::Skipped => "skipped",
            Ending::RestartNeeded => "restart needed",
            Ending::Refused => "refused",
            Ending::Interrupted => "interrupted",
            Ending::BuildFailed => "build failed",
            Ending::RolledBack => "rolled back",
            Ending::NeedsHuman => "needs a human",
        }
    }

    pub fn mark(self, palette: Palette) -> String {
        match self {
            Ending::Switched | Ending::Unchanged | Ending::KeptForNextBoot => palette.check_mark(),
            Ending::Skipped => palette.idle_mark(),
            Ending::RestartNeeded | Ending::Refused | Ending::Interrupted => palette.warn_mark(),
            Ending::BuildFailed | Ending::RolledBack | Ending::NeedsHuman => palette.cross_mark(),
        }
    }

    fn counted(self, count: usize) -> String {
        match self {
            Ending::NeedsHuman if count != 1 => format!("{count} need a human"),
            other => format!("{count} {}", other.word()),
        }
    }
}

/// Where the operator finds out more about a host.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Look {
    Status,
    /// The journal of a unit on the host.
    Journal(String),
    /// It does not answer; whether its own timer still decides a trial.
    Silent {
        timer: bool,
    },
}

impl Look {
    pub fn command(&self, hosts: &[&str]) -> String {
        let hosts = hosts.join(" ");
        match self {
            Look::Status => format!("belay status {hosts} -v"),
            Look::Journal(unit) => {
                format!("belay exec {hosts} --sudo -- journalctl -b -u {unit} -n 50")
            }
            Look::Silent { timer: true } => format!(
                "wait for its timer, then: belay status {hosts} -v; still silent: use its console"
            ),
            Look::Silent { timer: false } => {
                format!("belay status {hosts} -v; still silent: use its console")
            }
        }
    }
}

/// The hosts in words, such as `4 hosts: 3 switched, 1 rolled back`.
pub fn counts(outcomes: &[HostOutcome]) -> String {
    let endings: Vec<Ending> = outcomes.iter().map(Ending::of).sorted().collect();
    let parts = endings
        .iter()
        .dedup_with_count()
        .map(|(count, ending)| ending.counted(count))
        .join(", ");
    format!("{}: {parts}", ui::counted(outcomes.len(), "host"))
}

/// What to run next, most urgent first, each with when to run it. `typed` are the options of this
/// deploy, to repeat.
pub fn next_steps(outcomes: &[HostOutcome], typed: &[String]) -> Vec<(&'static str, String)> {
    let ended = |wanted: &[Ending]| -> Vec<&str> {
        outcomes
            .iter()
            .filter(|outcome| wanted.contains(&Ending::of(outcome)))
            .map(|outcome| outcome.host.as_str())
            .collect()
    };
    let deploy = |hosts: &[&str]| {
        let mut words = vec!["belay".to_string(), "deploy".to_string()];
        words.extend(hosts.iter().map(|host| host.to_string()));
        words.extend(typed.iter().cloned());
        quote(&words)
    };
    let mut steps = Vec::new();
    let broken = ended(&[Ending::NeedsHuman]);
    if !broken.is_empty() {
        steps.push(("now", Look::Status.command(&broken)));
    }
    let failed = ended(&[Ending::BuildFailed, Ending::RolledBack, Ending::Refused]);
    let undecided = ended(&[Ending::Interrupted]);
    let again = ended(&[
        Ending::BuildFailed,
        Ending::RolledBack,
        Ending::Refused,
        Ending::Interrupted,
        Ending::Skipped,
    ]);
    if !failed.is_empty() {
        steps.push(("after the fix", deploy(&again)));
    } else if !undecided.is_empty() || (broken.is_empty() && !again.is_empty()) {
        steps.push(("to go on", deploy(&again)));
    }
    let waiting = ended(&[Ending::RestartNeeded]);
    if !waiting.is_empty() {
        steps.push(("when ready", format!("belay restart {}", waiting.join(" "))));
    }
    steps
}

/// The report on a terminal.
pub fn render(
    outcomes: &[HostOutcome],
    took: Duration,
    typed: &[String],
    width: usize,
    palette: Palette,
) -> String {
    let mut groups: Vec<(Ending, Vec<&HostOutcome>)> = Vec::new();
    for outcome in outcomes {
        let ending = Ending::of(outcome);
        let same = groups.iter_mut().find(|(other, hosts)| {
            *other == ending && hosts[0].details == outcome.details && hosts[0].look == outcome.look
        });
        match same {
            Some((_, hosts)) => hosts.push(outcome),
            None => groups.push((ending, vec![outcome])),
        }
    }
    // Stable, so hosts stay in wave order within an ending.
    groups.sort_by_key(|(ending, _)| *ending);
    let column = groups
        .iter()
        .map(|(ending, _)| ending.word().len())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for (ending, hosts) in &groups {
        let names = hosts
            .iter()
            .map(|outcome| match outcome.restart {
                RestartStep::Done => format!("{} (restarted)", outcome.host),
                _ => outcome.host.clone(),
            })
            .join(", ");
        out.push_str(&format!(
            "{} {}  {}\n",
            ending.mark(palette),
            palette.bold(&format!("{:column$}", ending.word())),
            ui::wrap_indent(&names, column + 4, width)
        ));
        for detail in &hosts[0].details {
            out.push_str(&detail_lines(detail, width));
        }
        if let Some(look) = &hosts[0].look {
            let names: Vec<&str> = hosts.iter().map(|outcome| outcome.host.as_str()).collect();
            out.push_str(&format!(
                "    look: {}\n",
                palette.bold(&look.command(&names))
            ));
        }
    }
    out.push_str(&format!(
        "{}{}\n",
        counts(outcomes),
        palette.dim(&format!(" · {}", ui::format_duration(took)))
    ));
    for (when, command) in next_steps(outcomes, typed) {
        out.push_str(&format!("{when}: {}\n", palette.bold(&command)));
    }
    out
}

/// A detail below its host, wrapped; what a program printed keeps its lines.
fn detail_lines(detail: &str, width: usize) -> String {
    detail
        .lines()
        .map(|line| format!("    {}\n", ui::wrap_indent(line, 4, width)))
        .collect()
}

/// A host's line in a log.
pub fn log_line(outcome: &HostOutcome) -> String {
    let mut parts = vec![Ending::of(outcome).word().to_string()];
    if outcome.restart == RestartStep::Done {
        parts.push("restarted".to_string());
    }
    parts.extend(outcome.message.clone());
    if outcome.build != "-" {
        parts.push(format!("build {}", outcome.build));
    }
    parts.push(format!("runs {}, boots {}", outcome.runs, outcome.boots));
    format!(
        "{}: {}",
        outcome.host,
        parts.join("; ").replace('\n', " | ")
    )
}

/// The last line of a log.
pub fn log_summary(outcomes: &[HostOutcome], took: Duration, typed: &[String]) -> String {
    let mut parts = vec![counts(outcomes), ui::format_duration(took)];
    parts.extend(
        next_steps(outcomes, typed)
            .into_iter()
            .map(|(when, command)| format!("{when}: {command}")),
    );
    format!("summary: {}", parts.join("; "))
}

/// The options of a `belay deploy` command line that a next one should repeat: not which hosts it
/// names, nor how it asks or prints.
pub fn repeated_options(arguments: &[String]) -> Vec<String> {
    const WITH_VALUE: [&str; 8] = [
        "--flake",
        "--file",
        "--attr",
        "--goal",
        "--restart",
        "--parallel",
        "--build-on",
        "--address",
    ];
    let mut repeated = Vec::new();
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        let name = word.split_once('=').map_or(word.as_str(), |(name, _)| name);
        if WITH_VALUE.contains(&name) {
            repeated.push(word.clone());
            if name == word {
                repeated.extend(words.next().cloned());
            }
        } else if word == "--keep-going" || word == "--non-interactive" {
            repeated.push(word.clone());
        }
    }
    repeated
}

#[cfg(test)]
mod tests;
