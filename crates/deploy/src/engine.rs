//! Calls to a host's engine, `<system>/bin/belay-host … --json`, and reading its report.

use belay_protocol::{Phase, Report, RestartReport, TrialReport};

use crate::child::{Output, Stderr};
use crate::error::Result;
use crate::session::Session;
use crate::ssh::Connection;
use crate::ui::plain_text;

/// The running system's engine, for commands that do not belong to a trial of this run.
pub const CURRENT: &str = "/run/current-system";

/// What one engine call printed and how it ended.
#[derive(Debug)]
pub struct Answer {
    pub output: Output,
    /// `None` when the call printed no readable report.
    pub report: Option<Report>,
}

impl Answer {
    pub fn code(&self) -> Option<i32> {
        self.output.code
    }

    /// What went wrong, for messages: the engine's or ssh's stderr, else the exit status.
    pub fn why(&self) -> String {
        let stderr = self.output.stderr.trim();
        if stderr.is_empty() {
            self.output.status()
        } else {
            format!("{}: {stderr}", self.output.status())
        }
    }
}

/// Runs `<system>/bin/belay-host <args> --json` on the host, as root when `root`.
pub fn call(
    session: &Session,
    host: &str,
    connection: Connection,
    system: &str,
    args: &[&str],
    root: bool,
) -> Result<Answer> {
    let mut argv = vec![format!("{system}/bin/belay-host")];
    argv.extend(args.iter().map(|arg| arg.to_string()));
    argv.push("--json".to_string());
    let output = session.run(host, connection, &argv, root, Stderr::Capture)?;
    let report = Report::last_in(&output.stdout).map(harmless);
    Ok(Answer { output, report })
}

/// The report without escape sequences in what the host wrote.
pub fn harmless(report: Report) -> Report {
    fn clean(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(text) => *text = plain_text(text),
            serde_json::Value::Array(values) => values.iter_mut().for_each(clean),
            serde_json::Value::Object(fields) => fields.values_mut().for_each(clean),
            _ => {}
        }
    }
    let Ok(mut value) = serde_json::to_value(&report) else {
        return report;
    };
    clean(&mut value);
    serde_json::from_value(value).unwrap_or(report)
}

/// The host's newest trial while it is neither kept nor rolled back.
pub fn open_trial(report: &Report) -> Option<&TrialReport> {
    report
        .trial
        .as_ref()
        .filter(|trial| !matches!(trial.phase, Phase::Confirmed | Phase::RolledBack))
}

/// Whether the engine reports a restart the running system owes.
pub fn restart_owed(report: &Report) -> Option<&RestartReport> {
    report.restart.as_ref().filter(|restart| restart.needed)
}
