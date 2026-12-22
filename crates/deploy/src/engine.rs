//! Calls to a host's engine, `<system>/bin/belay-host … --json`, and reading its report.

use belay_protocol::{Report, RestartReport};

use crate::error::Result;
use crate::session::Session;
use crate::ssh::{Connection, Output, Stderr};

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
    let report = parse(&output.stdout);
    Ok(Answer { output, report })
}

/// The report: the last line of the output that is a JSON object.
pub fn parse(stdout: &str) -> Option<Report> {
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with('{'))
        .and_then(|line| serde_json::from_str(line).ok())
}

/// Whether the engine reports a restart the running system owes.
pub fn restart_owed(report: &Report) -> Option<&RestartReport> {
    report.restart.as_ref().filter(|restart| restart.needed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_is_the_last_json_line() {
        let stdout = "activating the configuration...\n{\"protocol\":1,\"engine\":\"1.0.0\",\
            \"result\":\"ok\",\"boot_id\":\"b\",\"running\":\"/r\",\"booted\":\"/r\"}\n";
        let report = parse(stdout).unwrap();
        assert_eq!(report.running, "/r");
        assert!(parse("no report\n").is_none());
        assert!(parse("{not json\n").is_none());
    }
}
