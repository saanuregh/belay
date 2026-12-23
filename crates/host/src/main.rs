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
mod trial;
mod worker;

use std::path::PathBuf;

use belay_host::Error;
use belay_protocol::{ConfirmMode, Goal, Report, exit};
use serde::Serialize;

use crate::trial::StartOptions;

const USAGE: &str = "usage:
  belay-host start --confirm self|remote [--goal switch|test|boot] [--specialisation NAME] [--timeout SECONDS] [--wait] [--json]
  belay-host status [--wait] [--json]
  belay-host confirm --id ID [--json]
  belay-host rollback [--json]
  belay-host check [--json]
  belay-host restart [--json]";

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
    let json = args.iter().any(|arg| arg == "--json");
    let restart = args.first().map(String::as_str) == Some("restart");
    let code = match dispatch(&args) {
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
        use std::io::Write;
        let _ = std::io::stdout().flush();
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
    println!("{}", name(&report.result));
    if let Some(trial) = &report.trial {
        println!(
            "trial {}: {}, {} -> {}",
            trial.id,
            name(&trial.phase),
            trial.old,
            trial.new
        );
        if let Some(seconds) = trial.seconds_left {
            println!("  rollback timer fires in {seconds} s");
        }
        for check in &trial.checks {
            let message = check
                .message
                .as_deref()
                .map(|m| format!(": {m}"))
                .unwrap_or_default();
            println!("  check {}: {}{message}", check.name, name(&check.state));
        }
        if let Some(rollback) = &trial.rollback {
            println!(
                "  rollback clean: {}, exit {:?}",
                rollback.clean, rollback.exit
            );
        }
        if let Some(message) = &trial.message {
            println!("  {message}");
        }
    }
    if let Some(refusal) = &report.refusal {
        println!("refused ({}): {}", name(&refusal.reason), refusal.output);
    }
    if let Some(restart) = report.restart.as_ref().filter(|restart| restart.needed) {
        let reasons: Vec<String> = restart.reasons.iter().map(name).collect();
        println!("restart needed: {}", reasons.join(", "));
    }
    for line in lines {
        println!("{line}");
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
