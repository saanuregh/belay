//! `belay-host`: the on-host engine's command line. Every command prints one protocol report
//! (`--json`) or a short summary, and exits with a code from `belay_protocol::exit`.

mod boot_check;
mod commit;
mod journal;
mod loader;
mod local;
mod report;
mod shim;
mod systemd;
mod tell;
mod trial;
mod worker;

use std::io::IsTerminal;
use std::path::PathBuf;

use belay_host::Error;
use belay_protocol::{
    BootCheckState, CheckStatus, ConfirmMode, Goal, PROTOCOL, Reason, Report, ResultKind,
    RollbackReport, exit,
};
use serde::Serialize;

use crate::trial::StartOptions;

const USAGE: &str = "usage:
  belay-host start --confirm self|remote [--goal switch|test|boot] [--specialisation NAME] [--timeout SECONDS] [--wait] [--json]
      try this system: activate it, run its checks, and go back unless it is confirmed in time
  belay-host status [--wait] [--json]
      show what runs, what boots next, and the last trial; --wait until that trial has ended
  belay-host confirm --id ID [--json]
      keep the system on trial and make it the one to boot
  belay-host rollback [--json]
      end the trial that runs and go back to the old system
  belay-host check [--json]
      run the health checks of the running system once
  belay-host restart [--json]
      reboot into the system that waits for it, once it is sure what boots
  belay-host --help | --version";

/// Why a command ends without its report.
pub enum Failure {
    /// Bad arguments: exit 2.
    Usage(String),
    /// Refused before anything changed: exit 3.
    Refused(String),
    /// Refused, with a report of how things stand: exit 3.
    RefusedWith(Box<Report>, String),
    /// Needs a human: exit 4.
    Error(Error),
}

impl Failure {
    /// An error of a step that comes before any change on the host: refused, not a host in need.
    pub fn before_change(failure: impl Into<Failure>) -> Failure {
        match failure.into() {
            Failure::Error(error) => Failure::Refused(error.to_string()),
            other => other,
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Failure {
        Failure::Error(error)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(("shim", rest)) = args.split_first().map(|(c, r)| (c.as_str(), r)) {
        std::process::exit(shim::run(rest));
    }
    if let Some(("local", rest)) = args.split_first().map(|(c, r)| (c.as_str(), r)) {
        std::process::exit(local::run(rest));
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}");
        std::process::exit(exit::OK);
    }
    if matches!(args.first().map(String::as_str), Some("-V" | "--version")) {
        println!(
            "belay-host {} (protocol {PROTOCOL})",
            env!("CARGO_PKG_VERSION")
        );
        std::process::exit(exit::OK);
    }
    let json = args.iter().any(|arg| arg == "--json");
    let restart = args.first().map(String::as_str) == Some("restart");
    let code = match dispatch(&args) {
        Ok((report, code, lines)) if restart => {
            // The reboot does not depend on who reads the report. A failed print ends only that thread.
            tell::patiently(move || {
                print_report(&report, json, &lines);
                let _ = std::io::Write::flush(&mut std::io::stdout());
            });
            code
        }
        Ok((report, code, lines)) => {
            print_report(&report, json, &lines);
            code
        }
        Err(Failure::Usage(message)) => {
            eprintln!("belay-host: {message}\n{USAGE}");
            exit::USAGE
        }
        Err(Failure::Refused(message)) => {
            eprintln!("belay-host: {message}");
            exit::REFUSED
        }
        Err(Failure::RefusedWith(report, message)) => {
            eprintln!("belay-host: {message}");
            print_report(&report, json, &[]);
            exit::REFUSED
        }
        Err(Failure::Error(error)) => {
            eprintln!("belay-host: {error}");
            exit::NEEDS_HUMAN
        }
    };
    if restart && code == exit::OK {
        std::process::exit(boot_check::reboot_now());
    }
    std::process::exit(code);
}

type Outcome = Result<(Report, i32, Vec<String>), Failure>;

fn dispatch(args: &[String]) -> Outcome {
    let Some((command, rest)) = args.split_first() else {
        return Err(Failure::Usage("no command".into()));
    };
    let mut options = Options::parse(rest)?;
    let with_lines = |(report, code)| (report, code, Vec::new());
    match command.as_str() {
        "start" => {
            let confirm = match options.value("--confirm")?.as_deref() {
                Some("self") => ConfirmMode::SelfConfirm,
                Some("remote") => ConfirmMode::Remote,
                Some(other) => {
                    return Err(Failure::Usage(format!(
                        "--confirm {other}: not self or remote"
                    )));
                }
                None => return Err(Failure::Usage("start needs --confirm self|remote".into())),
            };
            let goal = match options.value("--goal")?.as_deref() {
                None | Some("switch") => Goal::Switch,
                Some("test") => Goal::Test,
                Some("boot") => Goal::Boot,
                Some(other) => {
                    return Err(Failure::Usage(format!(
                        "--goal {other}: not switch, test or boot"
                    )));
                }
            };
            let timeout = match options.value("--timeout")? {
                None => None,
                Some(text) => match text.parse::<u64>() {
                    Ok(seconds) if seconds >= 60 => Some(seconds),
                    _ => {
                        return Err(Failure::Usage(format!(
                            "--timeout {text}: not a number of seconds of at least 60"
                        )));
                    }
                },
            };
            let start = StartOptions {
                confirm,
                goal,
                specialisation: options.value("--specialisation")?,
                timeout,
                wait: options.flag("--wait"),
            };
            options.finish()?;
            trial::start(&toplevel()?, &start).map(with_lines)
        }
        "status" => {
            let wait = options.flag("--wait");
            options.finish()?;
            report::status(wait).map(with_lines)
        }
        "confirm" => {
            let id = options
                .value("--id")?
                .ok_or_else(|| Failure::Usage("confirm needs --id ID".into()))?;
            options.finish()?;
            commit::confirm(&id).map(with_lines)
        }
        "rollback" => {
            options.finish()?;
            commit::rollback().map(with_lines)
        }
        "check" => {
            options.finish()?;
            report::check()
        }
        "worker" | "confirm-unit" => {
            let id = options.positional()?;
            options.finish()?;
            trial::validate_id(&id)?;
            let code = if command == "worker" {
                worker::worker(&id)?
            } else {
                commit::confirm_unit(&id)?
            };
            std::process::exit(code);
        }
        "restart" => {
            options.finish()?;
            boot_check::restart().map(with_lines)
        }
        "boot-check" => {
            options.finish()?;
            std::process::exit(boot_check::boot_check(&toplevel()?)?);
        }
        other => Err(Failure::Usage(format!("unknown command {other}"))),
    }
}

/// The system this binary belongs to, set by the `<toplevel>/bin/belay-host` wrapper.
fn toplevel() -> Result<PathBuf, Failure> {
    std::env::var_os("BELAY_TOPLEVEL")
        .map(PathBuf::from)
        .ok_or_else(|| {
            Failure::Usage("BELAY_TOPLEVEL is not set; run <toplevel>/bin/belay-host".into())
        })
}

/// Hand-parsed options: `--flag`, `--name value`, positionals; `--json` is read by `main`.
struct Options {
    args: Vec<Option<String>>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Options, Failure> {
        Ok(Options {
            args: args
                .iter()
                .filter(|arg| *arg != "--json")
                .cloned()
                .map(Some)
                .collect(),
        })
    }

    fn flag(&mut self, name: &str) -> bool {
        let found = self
            .args
            .iter()
            .position(|arg| arg.as_deref() == Some(name));
        if let Some(index) = found {
            self.args[index] = None;
        }
        found.is_some()
    }

    fn value(&mut self, name: &str) -> Result<Option<String>, Failure> {
        let Some(index) = self
            .args
            .iter()
            .position(|arg| arg.as_deref() == Some(name))
        else {
            return Ok(None);
        };
        self.args[index] = None;
        match self.args.get_mut(index + 1).and_then(Option::take) {
            Some(value) if !value.starts_with("--") => Ok(Some(value)),
            _ => Err(Failure::Usage(format!("{name} needs a value"))),
        }
    }

    fn positional(&mut self) -> Result<String, Failure> {
        self.args
            .iter_mut()
            .find(|arg| arg.as_deref().is_some_and(|arg| !arg.starts_with("--")))
            .and_then(Option::take)
            .ok_or_else(|| Failure::Usage("missing trial ID".into()))
    }

    fn finish(self) -> Result<(), Failure> {
        match self.args.into_iter().flatten().next() {
            Some(arg) => Err(Failure::Usage(format!("unexpected argument {arg}"))),
            None => Ok(()),
        }
    }
}

fn print_report(report: &Report, json: bool, lines: &[String]) {
    if json {
        match serde_json::to_string(report) {
            Ok(text) => println!("{text}"),
            Err(error) => eprintln!("belay-host: cannot print the report: {error}"),
        }
        return;
    }
    print!("{}", render_report(report, lines, stdout_styled()));
}

fn stdout_styled() -> bool {
    let force = std::env::var_os("CLICOLOR_FORCE").is_some_and(|v| !v.is_empty() && v != "0");
    if force {
        return true;
    }
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let dumb = std::env::var_os("TERM").is_some_and(|v| v == "dumb");
    !no_color && !dumb && std::io::stdout().is_terminal()
}

fn paint(styled: bool, code: &str, text: &str) -> String {
    if styled && !text.is_empty() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

fn render_report(report: &Report, lines: &[String], styled: bool) -> String {
    let mut out = String::new();
    let result_name = name(&report.result);
    let result_styled = match report.result {
        ResultKind::Ok | ResultKind::Unchanged => paint(styled, "1;32", &result_name),
        ResultKind::Started | ResultKind::Unconfirmed => paint(styled, "1;36", &result_name),
        ResultKind::Refused | ResultKind::Busy | ResultKind::NeedsReboot => {
            paint(styled, "1;33", &result_name)
        }
        ResultKind::Unknown => paint(styled, "1;31", &result_name),
    };
    out.push_str(&format!("{result_styled}\n"));

    let label = |k: &str| paint(styled, "2", &format!("{k:<16}"));
    if !report.running.is_empty() {
        out.push_str(&format!("  {} {}\n", label("running"), report.running));
    }
    if !report.booted.is_empty() && report.booted != report.running {
        out.push_str(&format!("  {} {}\n", label("booted"), report.booted));
    }
    let next_boot = report
        .boot
        .as_ref()
        .filter(|b| b.armed)
        .and_then(|b| b.staged.as_deref())
        .or(report.boot_default.as_deref());
    if let Some(next) = next_boot {
        out.push_str(&format!("  {} {next}\n", label("next boot")));
    }

    if let Some(boot) = &report.boot {
        let mut prot = name(&boot.protection);
        if let Some(from) = &boot.resolved_from {
            prot.push_str(&format!(" (from {})", name(from)));
        }
        out.push_str(&format!("  {} {prot}\n", label("boot protection")));
        if let Some(staged) = &boot.staged {
            let state = if boot.armed {
                "armed for next boot"
            } else {
                "not armed"
            };
            out.push_str(&format!("  {} {staged} ({state})\n", label("staged")));
        }
        for proof in &boot.proof {
            out.push_str(&format!("  {} {proof}\n", label("boot proof")));
        }
        for warning in &boot.warnings {
            out.push_str(&format!(
                "  {} {}\n",
                label("boot warning"),
                paint(styled, "33", warning)
            ));
        }
    }

    if let Some(boot_check) = &report.boot_check {
        let state_text = name(&boot_check.state);
        let state_styled = match boot_check.state {
            BootCheckState::Passed => paint(styled, "32", &state_text),
            BootCheckState::Failed => paint(styled, "31", &state_text),
            BootCheckState::Pending => paint(styled, "33", &state_text),
            _ => state_text,
        };
        out.push_str(&format!("  {} {state_styled}\n", label("boot check")));
        for check in &boot_check.checks {
            push_check(&mut out, check, styled);
        }
    }

    if let Some(trial) = &report.trial {
        out.push_str(&format!(
            "trial {}: {}, {} -> {}\n",
            paint(styled, "1", &trial.id),
            name(&trial.phase),
            trial.old,
            trial.new
        ));
        if let Some(seconds) = trial.seconds_left {
            out.push_str(&format!("  rollback timer fires in {seconds} s\n"));
        }
        if let Some(stable) = trial.stable_for {
            out.push_str(&format!("  stable for {stable} s\n"));
        }
        for check in &trial.checks {
            push_check(&mut out, check, styled);
        }
        if let Some(rollback) = &trial.rollback {
            out.push_str(&format!(
                "  rollback: {}\n",
                if rollback.clean {
                    "clean".to_string()
                } else {
                    format!("not clean, {}", rollback_trouble(rollback))
                }
            ));
        }
        if let Some(message) = &trial.message {
            out.push_str(&format!("  {message}\n"));
        }
    }

    if lines.is_empty()
        && let Some(checks) = &report.checks
    {
        for check in checks {
            push_check(&mut out, check, styled);
        }
    }

    if let Some(refusal) = &report.refusal {
        out.push_str(&format!(
            "{}: {}\n",
            paint(
                styled,
                "33",
                &format!("refused ({})", name(&refusal.reason))
            ),
            refusal.output
        ));
    }

    if let Some(restart) = report.restart.as_ref().filter(|restart| restart.needed) {
        let reasons: Vec<String> = restart.reasons.iter().map(reason_name).collect();
        out.push_str(&format!(
            "{}: {}\n",
            paint(styled, "1;33", "restart needed"),
            reasons.join(", ")
        ));
    }

    if !report.failed_units.is_empty() {
        out.push_str(&format!(
            "{}: {}\n",
            paint(styled, "1;31", "failed units"),
            report.failed_units.join(", ")
        ));
    }

    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// What is known about a rollback that was not clean.
fn rollback_trouble(rollback: &RollbackReport) -> String {
    let mut text = match rollback.exit {
        Some(exit::OK) => {
            "the old system runs again, but its boot entry or an afterRollback hook failed"
                .to_string()
        }
        Some(code) => format!("the old system's activation exited with status {code}"),
        None => "the old system's activation did not finish, or left no record".to_string(),
    };
    if !rollback.failed_units.is_empty() {
        let units = rollback.failed_units.join(", ");
        text.push_str(&format!("; failed units: {units}"));
    }
    text
}

fn push_check(out: &mut String, check: &belay_protocol::CheckReport, styled: bool) {
    let state_text = name(&check.state);
    let state = match check.state {
        CheckStatus::Passed => paint(styled, "32", &state_text),
        CheckStatus::Pending => paint(styled, "33", &state_text),
        CheckStatus::Failed => paint(styled, "31", &state_text),
        CheckStatus::Unknown => state_text,
    };
    let message = check
        .message
        .as_deref()
        .map(|m| format!(": {m}"))
        .unwrap_or_default();
    out.push_str(&format!("  check {}: {state}{message}\n", check.name));
}

fn reason_name(reason: &Reason) -> String {
    match reason {
        Reason::Inhibitor { name } => format!("inhibitor {name}"),
        Reason::Trigger { name } => format!("trigger {name}"),
        Reason::Unit { name } => format!("unit {name}"),
        Reason::Unknown => "unknown".to_string(),
        other => serde_json::to_value(other)
            .ok()
            .and_then(|value| value.get("kind")?.as_str().map(str::to_string))
            .unwrap_or_else(|| name(other)),
    }
}

/// The protocol's name for a value.
fn name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        Ok(other) => other.to_string(),
        Err(_) => "?".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use belay_protocol::{BootCheckReport, BootReport, CheckReport, Protection, RestartReport};

    #[test]
    fn an_unclean_rollback_is_told_in_words() {
        let mut rollback = RollbackReport {
            clean: false,
            exit: Some(4),
            failed_units: vec!["a.service".into(), "b.service".into()],
            cause: None,
        };
        assert_eq!(
            rollback_trouble(&rollback),
            "the old system's activation exited with status 4; failed units: a.service, b.service"
        );
        rollback.failed_units.clear();
        rollback.exit = Some(0);
        assert!(rollback_trouble(&rollback).contains("runs again, but"));
        rollback.exit = None;
        assert_eq!(
            rollback_trouble(&rollback),
            "the old system's activation did not finish, or left no record"
        );
    }

    #[test]
    fn renders_rich_host_report_plain_and_styled() {
        let report = Report {
            protocol: PROTOCOL,
            engine: "0.1.0".into(),
            result: ResultKind::Ok,
            boot_id: "b1".into(),
            running: "/nix/store/new".into(),
            booted: "/nix/store/old".into(),
            boot_default: Some("/nix/store/old".into()),
            trial: None,
            boot: Some(BootReport {
                protection: Protection::Oneshot,
                resolved_from: Some(Protection::Auto),
                staged: Some("/nix/store/new".into()),
                armed: true,
                proof: vec!["BootNext=0002".into()],
                warnings: vec!["efi var slow".into()],
            }),
            boot_check: Some(BootCheckReport {
                state: BootCheckState::Passed,
                checks: vec![],
            }),
            checks: Some(vec![CheckReport {
                name: "web".into(),
                unit: "nginx.service".into(),
                state: CheckStatus::Passed,
                message: None,
            }]),
            failed_units: vec!["backup.service".into()],
            restart: Some(RestartReport {
                needed: true,
                reasons: vec![Reason::Kernel],
            }),
            refusal: None,
        };
        let plain = render_report(&report, &[], false);
        assert!(plain.contains("running"));
        assert!(plain.contains("booted"));
        assert!(plain.contains("next boot"));
        assert!(plain.contains("oneshot (from auto)"));
        assert!(plain.contains("armed for next boot"));
        assert!(plain.contains("BootNext=0002"));
        assert!(plain.contains("efi var slow"));
        assert!(plain.contains("check web: passed"));
        assert!(plain.contains("failed units: backup.service"));
        assert!(plain.contains("restart needed: kernel"));
        assert!(!plain.contains('\x1b'));

        let styled = render_report(&report, &[], true);
        assert!(styled.contains('\x1b'));
        assert!(styled.contains("backup.service"));

        // When `belay-host check` supplies pre-formatted per-unit `lines`, `report.checks` is not
        // printed a second time.
        let with_lines = render_report(&report, &["web (nginx.service): passed".into()], false);
        assert_eq!(with_lines.matches("nginx.service").count(), 1);
        assert!(!with_lines.contains("check web: passed"), "{with_lines}");
    }
}
