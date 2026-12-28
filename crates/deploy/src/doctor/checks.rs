//! What each check found, in words, and what to do about it. Pure.

use belay_protocol::{BootReport, NOT_PROTECTED_YET, Protection, Report};
use serde::Deserialize;

use crate::child::Output;
use crate::drive::words;
use crate::error::Error;
use crate::inventory::{BuildOn, Host};
use crate::reach::{self, BuildPlan, Busy, Trust};
use crate::report::next::Typed;
use crate::report::word;
use crate::ssh::{self, RanOut};
use crate::ui::format_limit;

/// What was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Newest,
    Login,
    OpenTrial,
    Builds,
    Sudo,
    /// The belay that the machine runs.
    Belay,
    FailedBoot,
    /// This machine's, in the flake.
    Configuration,
}

impl Check {
    pub fn label(self) -> &'static str {
        match self {
            Check::Newest => "newest",
            Check::Login => "login",
            Check::OpenTrial => "open trial",
            Check::Builds => "builds",
            Check::Sudo => "sudo",
            Check::Belay => "belay",
            Check::FailedBoot => "failed boot",
            Check::Configuration => "in flake",
        }
    }
}

/// From the best to the worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Fine,
    /// It could not be checked, which stops no deploy.
    Unknown,
    /// Worth knowing; a deploy still works.
    Warning,
    /// A deploy would be refused or fail.
    Problem,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Text(String),
    /// To be typed or set as it is.
    Command(String),
}

/// What to do, and when or what for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advice {
    pub label: &'static str,
    pub parts: Vec<Part>,
}

impl Advice {
    pub fn text(label: &'static str, text: impl Into<String>) -> Advice {
        let parts = vec![Part::Text(text.into())];
        Advice { label, parts }
    }

    pub fn command(label: &'static str, command: String) -> Advice {
        let parts = vec![Part::Command(command)];
        Advice { label, parts }
    }

    fn and(mut self, part: Part) -> Advice {
        self.parts.push(part);
        self
    }

    fn and_text(self, text: &str) -> Advice {
        self.and(Part::Text(text.to_string()))
    }

    pub fn what(&self) -> String {
        let parts = self.parts.iter();
        parts
            .map(|part| match part {
                Part::Text(text) | Part::Command(text) => text.as_str(),
            })
            .collect()
    }

    pub fn plain(&self) -> String {
        format!("{}: {}", self.label, self.what())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub check: Check,
    pub level: Level,
    pub text: String,
    pub advice: Vec<Advice>,
}

impl Finding {
    fn fine(check: Check, text: impl Into<String>) -> Finding {
        Finding {
            check,
            level: Level::Fine,
            text: text.into(),
            advice: Vec::new(),
        }
    }

    fn problem(check: Check, text: impl Into<String>, advice: Vec<Advice>) -> Finding {
        Finding {
            check,
            level: Level::Problem,
            text: text.into(),
            advice,
        }
    }
}

/// A machine and what was found, in the order of the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    pub name: String,
    /// The machine belay runs on, which is read without a login.
    pub here: bool,
    pub findings: Vec<Finding>,
}

impl Machine {
    pub fn level(&self) -> Level {
        let levels = self.findings.iter().map(|finding| finding.level);
        levels.max().unwrap_or(Level::Fine)
    }

    pub fn ready(&self) -> bool {
        self.level() != Level::Problem
    }

    /// Whether the other checks were left out because nobody could log in.
    pub fn without_login(&self) -> bool {
        let login =
            |finding: &Finding| finding.check == Check::Login && finding.level == Level::Problem;
        self.findings.iter().any(login)
    }
}

fn at(host: &Host, address: &str) -> String {
    match &host.deploy.user {
        Some(user) => format!("{user}@{address}"),
        None => address.to_string(),
    }
}

/// Shows on the terminal how far a login gets.
fn look(host: &Host, address: &str) -> Advice {
    let address = at(host, address);
    let words = ["ssh".to_string(), "-v".to_string(), address];
    Advice::command("look", ssh::quote(&words))
}

pub fn logged_in(host: &Host, address: &str) -> Finding {
    Finding::fine(Check::Login, at(host, address))
}

/// No address of `host` let belay in. `why` is what ssh said, and `may_ask` are those with a connection.
pub fn silent(
    host: &Host,
    why: &str,
    may_ask: &[String],
    ran_out: Option<&(String, RanOut)>,
    typed: &Typed,
) -> Finding {
    let addresses = &host.deploy.addresses;
    let held_at = ran_out.map(|(address, _)| address);
    let failed = held_at.or(may_ask.first()).unwrap_or(&addresses[0]);
    let look = || look(host, failed);
    let limit = format_limit(ssh::LOGIN_WAIT.as_secs());
    let (text, advice) = match ran_out.map(|(_, how)| how) {
        Some(RanOut { asked: true }) => (
            format!("nobody did what it asked above, so the login was not finished in {limit}"),
            vec![
                Advice::command("fix", typed.doctor(&[&host.name]))
                    .and_text(", and do what it asks, such as opening the link it shows"),
            ],
        ),
        Some(RanOut { asked: false }) => (
            format!("the login was not finished in {limit}"),
            vec![look()],
        ),
        None if !may_ask.is_empty() => (format!("cannot log in over SSH: {why}"), vec![look()]),
        None => (
            format!(
                "cannot be reached{} over SSH: {why}",
                reach::written_at(&host.name, addresses)
            ),
            vec![
                Advice::text(
                    "fix",
                    "check that it is on and that `belay.deploy.addresses` is right",
                ),
                look(),
            ],
        ),
    };
    Finding::problem(Check::Login, text, advice)
}

/// It answered, but not as a host does.
pub fn unreadable(host: &Host, error: &Error) -> Finding {
    Finding::problem(
        Check::Login,
        error.to_string(),
        vec![look(host, &host.deploy.addresses[0])],
    )
}

/// The login after the first one failed. A deploy logs in several times.
pub fn no_second_login(host: &Host, address: &str, stderr: &str) -> Finding {
    match ssh::ran_out(stderr) {
        Some(RanOut { asked: true }) => Finding::problem(
            Check::Login,
            "it asks for something at every login, and a deploy logs in several times",
            vec![Advice::text(
                "fix",
                "let the server remember an approval for a while",
            )],
        ),
        _ => {
            let why = ssh::reason(stderr);
            let text = format!("a second login, as a deploy needs, failed: {why}");
            Finding::problem(Check::Login, text, vec![look(host, address)])
        }
    }
}

pub fn open_trial(name: &str, here: bool, busy: Option<Busy>, typed: &Typed) -> Finding {
    let Some(busy) = busy else {
        return Finding::fine(Check::OpenTrial, "none");
    };
    let text = match busy {
        Busy::Trial(trial) if here => format!("a switch still runs here: {}", words::phase(trial)),
        Busy::Trial(trial) => format!("an earlier deploy is not decided: {}", words::phase(trial)),
        Busy::Working => "its belay is still at work".to_string(),
    };
    let wait = Advice::text("fix", "wait for it, or ");
    let advice = if here {
        wait.and(Part::Command(typed.rollback(&[])))
    } else {
        wait.and(Part::Command(typed.confirm(name)))
            .and_text(" or ")
            .and(Part::Command(typed.rollback(&[name])))
    };
    Finding::problem(Check::OpenTrial, text, vec![advice])
}

/// This machine's own belay gave no report.
pub fn no_report(error: &Error) -> Finding {
    Finding::problem(Check::OpenTrial, error.to_string(), Vec::new())
}

pub fn builds(plan: &Result<(BuildPlan, Option<Trust>), Error>) -> Finding {
    match plan {
        Err(error) => Finding::problem(Check::Builds, error.to_string(), Vec::new()),
        // `auto` builds on the host instead.
        Ok((plan, Some(Trust::None(why)))) if !plan.chosen => Finding::problem(
            Check::Builds,
            format!("it must take builds from here (buildOn = local), but does not: {why}"),
            vec![Advice::text(
                "fix",
                "add the login to its `nix.settings.trusted-users`, or deploy with `--build-on target`",
            )],
        ),
        Ok((plan, _)) => {
            let side = BuildOn::from(plan.side).words();
            Finding::fine(Check::Builds, format!("{side}: {}", plan.reason))
        }
    }
}

/// Without a password sudo does not say whether the login may use it, so none of this is a problem.
pub fn sudo(root: bool, probe: &Output, password_command: bool) -> Finding {
    /// What a shell answers when there is no such program.
    const NOT_FOUND: i32 = 127;
    if !root && probe.code == Some(NOT_FOUND) {
        return Finding::problem(
            Check::Sudo,
            "the login is not root, and the host has no sudo",
            vec![Advice::text(
                "fix",
                "install sudo there, or set `belay.deploy.user` to root",
            )],
        );
    }
    let text = match (root, probe.success(), password_command) {
        (true, ..) => "not needed: the login is root",
        (_, true, _) => "needs no password",
        (_, _, true) => "asks for a password; `sudo.passwordCommand` gives it at the deploy",
        (_, _, false) => "asks for a password, and belay will ask you",
    };
    Finding::fine(Check::Sudo, text)
}

/// What the flake holds for the machine belay runs on (`doctor.nix`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Here {
    /// It was not selected, or is not on belay.
    Unread,
    Missing,
    WithoutBelay,
    /// The engine, but not the command.
    WithEngine,
    WithCommand,
}

/// Why `belay switch` could not switch this machine to the flake.
pub fn configuration(here: Here) -> Option<Finding> {
    let why = match here {
        Here::Missing => {
            "your flake has no configuration of its name, so `belay switch` needs `--host`"
        }
        Here::WithoutBelay => {
            "its configuration in your flake is without `belay.enable`, so `belay switch` would refuse it"
        }
        Here::Unread | Here::WithEngine | Here::WithCommand => return None,
    };
    Some(Finding {
        check: Check::Configuration,
        level: Level::Warning,
        text: why.to_string(),
        advice: Vec::new(),
    })
}

/// Compares the engine a machine runs with the one its next system has. Neither way hurts a deploy, whose
/// trial the new system's engine runs.
pub fn engine(runs: &str, next: &str) -> Finding {
    let text = if runs
        .strip_prefix(next)
        .is_some_and(|rest| rest.starts_with('/'))
    {
        "the one your flake locks"
    } else {
        "not the one your flake locks; its next system brings that"
    };
    Finding::fine(Check::Belay, text)
}

/// Whether a system that does not boot goes back to the old one by itself.
pub fn failed_boot(report: Option<&Report>) -> Finding {
    let warning = |text: String, advice| Finding {
        check: Check::FailedBoot,
        level: Level::Warning,
        text,
        advice,
    };
    let console = "make sure you can reach its console";
    let Some(report) = report else {
        return warning(
            "not on belay yet: a failed boot would stay down at its first restart".to_string(),
            vec![Advice::text("before the first deploy", console)],
        );
    };
    let before = Advice::text("before a new kernel", console);
    let Some(boot) = &report.boot else {
        let text = "a failed boot may stay down: its belay reports no boot protection";
        return warning(text.to_string(), vec![before]);
    };
    let warned = boot.warnings.join("; ");
    match boot.protection {
        Protection::Counting | Protection::Oneshot | Protection::GrubReboot | Protection::Kexec
            if !warned.is_empty() =>
        {
            let method = word(&boot.protection);
            let text = format!(
                "a failed boot goes back to the old system ({method}), but its belay warns: {warned}"
            );
            warning(text, Vec::new())
        }
        Protection::None if boot.resolved_from.is_none() && !warned.is_empty() => warning(
            format!("its belay warns about the boot: {warned}"),
            Vec::new(),
        ),
        Protection::Counting | Protection::Oneshot | Protection::GrubReboot | Protection::Kexec => {
            Finding::fine(
                Check::FailedBoot,
                format!(
                    "goes back to the old system by itself ({})",
                    word(&boot.protection)
                ),
            )
        }
        Protection::None if boot.resolved_from.is_none() => Finding::fine(
            Check::FailedBoot,
            "stays down, as `belay.boot.protection = \"none\"` accepts",
        ),
        Protection::None => {
            let (why, passes) = why_unprotected(boot);
            let mut advice = vec![before];
            if !passes {
                let setting = "belay.boot.protection = \"none\"".to_string();
                advice.push(Advice::command("to accept this", setting));
            }
            // Boot counting of systemd-boot alone still goes back from a kernel that never boots.
            let stays = if passes { "may" } else { "would" };
            warning(format!("a failed boot {stays} stay down{why}"), advice)
        }
        Protection::Auto | Protection::Unknown => warning(
            format!(
                "a failed boot may stay down: boot protection {}",
                word(&boot.protection)
            ),
            vec![before],
        ),
    }
}

/// The engine's reason (`Resolved` in the engine), and whether the next restart ends it.
fn why_unprotected(boot: &BootReport) -> (String, bool) {
    let Some((said, others)) = boot.warnings.split_first() else {
        return (String::new(), false);
    };
    let others: String = others.iter().map(|other| format!("; {other}")).collect();
    if let Some(why) = said.strip_prefix(NOT_PROTECTED_YET) {
        return (format!(": {why}{others}"), true);
    }
    let why = said.strip_prefix("no boot protection: ").unwrap_or(said);
    let why = why.strip_suffix("; no boot protection").unwrap_or(why);
    (format!(": {why}{others}"), false)
}

#[cfg(test)]
mod tests;
