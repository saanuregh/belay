//! Driving one host's trial: start it, poll it, and when it awaits its confirm, prove a fresh
//! login and the outside-in checks before confirming it over a new connection.
//!
//! On any failure the deployer does nothing and lets the host's timer roll the trial back; it
//! sends `rollback` only when the run is interrupted.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use belay_protocol::{
    CheckReport, CheckStatus, Phase, RefusalReason, Report, ResultKind, TrialReport, exit,
};

use crate::child::{self, Limits, Stderr};
use crate::cli::DeployGoal;
use crate::engine::{self, Answer};
use crate::interrupt;
use crate::inventory::Host;
use crate::programs::Programs;
use crate::report::{Outcome, word};
use crate::session::Session;
use crate::ssh::{self, Connection};
use crate::ui::errln;
use crate::ui::progress::{self, HostJob};

/// How often a trial is polled.
pub const POLL: Duration = Duration::from_secs(3);
/// The deployer starts no confirm when the confirm timer has less than this left, read again
/// right before it, so it does not start one it may not finish. The decision link keeps the host
/// safe either way: of a confirm and the rollback, the first to claim it wins.
const CONFIRM_MARGIN: u64 = 30;
/// How long past the trial's last known deadline the deployer keeps trying to reach a silent host.
const CONTACT_GRACE: Duration = Duration::from_secs(120);

/// How one host's trial ended.
#[derive(Debug)]
pub struct Driven {
    pub outcome: Outcome,
    /// The trial column: `kept`, `unchanged`, `rolled-back`, `refused`, `needs-human`,
    /// `interrupted`.
    pub trial: &'static str,
    /// The engine's last report.
    pub report: Option<Report>,
    pub message: Option<String>,
}

impl Driven {
    fn new(outcome: Outcome, trial: &'static str, report: Option<Report>, message: String) -> Self {
        Driven {
            outcome,
            trial,
            report,
            message: Some(message),
        }
    }
}

/// Where and what a trial runs.
pub struct Trial<'a> {
    pub session: &'a Session,
    pub programs: &'a Programs,
    pub host: &'a Host,
    /// The address that starts the trial; it must also confirm it.
    pub address: &'a str,
    pub new: &'a str,
    pub progress: &'a HostJob,
}

impl Trial<'_> {
    fn name(&self) -> &str {
        &self.host.name
    }

    fn see_status(&self) -> String {
        format!("see `belay status {}`", self.name())
    }

    fn call(&self, connection: Connection, args: &[&str], root: bool) -> Option<Answer> {
        match engine::call(self.session, self.name(), connection, self.new, args, root) {
            Ok(answer) => Some(answer),
            Err(error) => {
                progress::log_stderr(&format!("belay: {}: {error}", self.name()));
                None
            }
        }
    }

    /// Starts the trial and follows it until it is decided.
    pub fn drive(&self, goal: DeployGoal) -> Driven {
        // A hook may outlive the signal, and so may a first `start` that asks for a reboot.
        if interrupt::interrupted() {
            return Driven::new(
                Outcome::Skipped,
                "skipped",
                None,
                "the run was interrupted".to_string(),
            );
        }
        let mut args = vec!["start", "--confirm", "remote"];
        if goal == DeployGoal::Boot {
            args.extend(["--goal", "boot"]);
        }
        // A periodic `belay-host check` holds `start` until its round ends.
        self.progress.message("starting trial…");
        if !self.progress.is_live() {
            errln!("belay: {}: starting its trial", self.name());
        }
        let Some(start) = self.call(Connection::Shared, &args, true) else {
            return Driven::new(
                Outcome::Refused,
                "refused",
                None,
                format!("could not run the engine's `start`; {}", self.see_status()),
            );
        };
        // Ctrl-C while `start` ran: ssh let it finish, so a trial it started is rolled back now.
        if interrupt::interrupted()
            && start
                .report
                .as_ref()
                .is_some_and(|report| report.trial.is_some())
        {
            return self.interrupted();
        }
        match (start.code(), start.report.as_ref()) {
            (Some(exit::OK), Some(report)) if report.result == ResultKind::Unchanged => Driven {
                outcome: Outcome::Done,
                trial: "unchanged",
                report: start.report,
                message: None,
            },
            (Some(exit::OK), Some(report)) => match &report.trial {
                Some(trial) => {
                    self.progress.message(&format!(
                        "trial {} started ({}); waiting for checks…",
                        trial.id,
                        word(&report.result)
                    ));
                    if !self.progress.is_live() {
                        errln!(
                            "belay: {}: trial {} started ({}); waiting for its checks",
                            self.name(),
                            trial.id,
                            word(&report.result)
                        );
                    }
                    let id = trial.id.clone();
                    let left = trial.seconds_left;
                    self.follow(&id, left)
                }
                // `--goal boot` activates nothing: the new system is staged or committed for the
                // next boot.
                None if goal == DeployGoal::Boot => self.for_next_boot(report.clone()),
                None => self.needs_human(start.report, "the engine started no trial"),
            },
            (Some(exit::NEEDS_REBOOT), _) if goal == DeployGoal::Switch => {
                progress::log_stderr(&format!(
                    "belay: {}: the new system takes effect only after a reboot; staging it \
                     with `--goal boot`",
                    self.name()
                ));
                self.drive(DeployGoal::Boot)
            }
            // `start` without `--wait` never exits 1: that is sudo or the login refusing.
            (Some(exit::FAILED | exit::REFUSED | exit::USAGE | exit::NEEDS_REBOOT), report) => {
                let why = match report.and_then(|report| report.refusal.as_ref()) {
                    Some(refusal) => {
                        format!("{}: {}", word(&refusal.reason), refusal.output.trim())
                    }
                    None => start.why(),
                };
                Driven::new(
                    Outcome::Refused,
                    "refused",
                    start.report.clone(),
                    format!("the engine refused the trial ({why})"),
                )
            }
            _ if ssh::unreachable(&start.output) => self.needs_human(
                None,
                &format!(
                    "the connection broke while starting the trial ({})",
                    start.why()
                ),
            ),
            _ => self.needs_human(
                start.report.clone(),
                &format!("`start` failed ({})", start.why()),
            ),
        }
    }

    fn needs_human(&self, report: Option<Report>, what: &str) -> Driven {
        Driven::new(
            Outcome::NeedsHuman,
            "needs-human",
            report,
            format!(
                "{what}; the host's timers decide the trial; {}",
                self.see_status()
            ),
        )
    }

    /// Polls the trial until it is decided, confirming it once it awaits its confirm and every
    /// outside-in proof passes.
    fn follow(&self, id: &str, seconds_left: Option<u64>) -> Driven {
        let mut deadline = rollback_at(seconds_left);
        let mut failure: Option<String> = None;
        let mut giving_up = false;
        let mut said = BTreeSet::new();
        let mut not_passing = Vec::new();
        loop {
            if interrupt::interrupted() {
                return self.interrupted();
            }
            let status = self.call(Connection::Fresh, &["status"], false);
            let report = status.as_ref().and_then(|answer| answer.report.clone());
            let Some(report) = report else {
                if Instant::now() > deadline + CONTACT_GRACE {
                    let why = status.map_or_else(|| "no answer".to_string(), |answer| answer.why());
                    return self.needs_human(None, &format!("lost contact with the host ({why})"));
                }
                self.progress.message("waiting for host to respond…");
                interrupt::sleep(POLL);
                continue;
            };
            let Some(trial) = report.trial.as_ref().filter(|trial| trial.id == id) else {
                return self
                    .needs_human(Some(report), &format!("trial {id} is gone from the host"));
            };
            if let Some(left) = trial.seconds_left {
                deadline = Instant::now() + Duration::from_secs(left);
            }
            // What the checks say, a warning from one that passes included, is shown once.
            for check in &trial.checks {
                if let Some(message) = &check.message
                    && said.insert((check.name.clone(), message.clone()))
                {
                    progress::log_stderr(&format!(
                        "belay: {}: check {}: {message}",
                        self.name(),
                        check.name
                    ));
                }
            }
            if !trial.checks.is_empty() {
                not_passing = not_passing_checks(trial);
            }
            match trial.phase {
                Phase::Confirmed => {
                    return self.kept(report);
                }
                Phase::RolledBack => {
                    return self.rolled_back(report, failure, &not_passing);
                }
                Phase::AwaitingConfirm if !giving_up => {
                    if trial.seconds_left.is_some_and(|left| left < CONFIRM_MARGIN) {
                        giving_up = true;
                        progress::log_stderr(&format!(
                            "belay: {}: not confirming with less than {CONFIRM_MARGIN} s left; \
                             the host's timer rolls the trial back",
                            self.name()
                        ));
                    } else {
                        self.progress
                            .message("awaiting-confirm · running outside-in proofs…");
                        match self.try_confirm(id, deadline) {
                            Ok(driven) => {
                                return driven;
                            }
                            Err(why) => {
                                failure = Some(why);
                            }
                        }
                    }
                }
                _ => {
                    self.progress.message(&trial_progress(trial));
                }
            }
            interrupt::sleep(POLL);
        }
    }

    /// A fresh login, the outside-in checks, then `confirm` over a new connection, all before the
    /// host's timer fires at `deadline`. `Err` says why the trial was not confirmed this round.
    pub fn try_confirm(&self, id: &str, deadline: Instant) -> Result<Driven, String> {
        let login = self.session.run(
            self.name(),
            Connection::Fresh,
            &["true".to_string()],
            true,
            Stderr::Capture,
        );
        match login {
            Ok(output) if output.success() => {}
            Ok(output) => {
                let why = format!("a fresh login with sudo failed ({})", output.status());
                progress::log_stderr(&format!(
                    "belay: {}: {why}: {}",
                    self.name(),
                    output.stderr.trim()
                ));
                return Err(why);
            }
            Err(error) => return Err(format!("a fresh login failed: {error}")),
        }
        // Past this moment there is no time left to confirm.
        let until = deadline
            .checked_sub(Duration::from_secs(CONFIRM_MARGIN))
            .unwrap_or(deadline);
        outside_in(self.host, self.address, self.programs, until)?;
        interrupt::check().map_err(|error| error.to_string())?;
        // The proofs took time.
        let left = self
            .call(Connection::Fresh, &["status"], false)
            .and_then(|answer| answer.report)
            .and_then(|report| report.trial.filter(|trial| trial.id == id))
            .and_then(|trial| trial.seconds_left);
        if left.is_some_and(|left| left < CONFIRM_MARGIN) {
            let why = format!("less than {CONFIRM_MARGIN} s were left after the proofs");
            progress::log_stderr(&format!("belay: {}: not confirming: {why}", self.name()));
            return Err(why);
        }
        interrupt::check().map_err(|error| error.to_string())?;
        let Some(confirm) = self.call(Connection::Fresh, &["confirm", "--id", id], true) else {
            return Err("could not run the engine's `confirm`".to_string());
        };
        let failed = confirm.why();
        match (confirm.code(), confirm.report) {
            (Some(exit::OK), Some(report)) => Ok(self.kept(report)),
            (Some(exit::FAILED), Some(report)) => Ok(self.rolled_back(report, None, &[])),
            (Some(exit::NEEDS_HUMAN), report) => {
                let what = report
                    .as_ref()
                    .and_then(|report| report.trial.as_ref()?.message.clone())
                    .unwrap_or_else(|| "the confirm did not finish cleanly".to_string());
                Ok(self.needs_human(report, &what))
            }
            (code, _) => {
                let why = match code {
                    Some(exit::PENDING) => {
                        "the engine says the trial is not healthy yet".to_string()
                    }
                    _ => format!("`confirm` failed ({failed})"),
                };
                progress::log_stderr(&format!("belay: {}: {why}", self.name()));
                Err(why)
            }
        }
    }

    /// The trial is confirmed. A confirm whose keep failed (the new system runs but is not the
    /// boot default) needs a human, with the engine's message.
    fn kept(&self, report: Report) -> Driven {
        let trial = report.trial.as_ref();
        let message = trial.and_then(|trial| trial.message.clone());
        if let Some(code) = trial
            .and_then(|trial| trial.confirm_exit)
            .filter(|code| *code != exit::OK)
        {
            let what =
                message.unwrap_or_else(|| format!("the confirm ended with exit status {code}"));
            return self.needs_human(Some(report), &what);
        }
        Driven {
            outcome: Outcome::Done,
            trial: "kept",
            report: Some(report),
            message,
        }
    }

    /// The new system waits for the next boot: kept by `--goal boot`, or by a trial whose
    /// switch found that it takes effect only after a reboot. The engine reports the restart it
    /// owes; the restart policy decides next.
    fn for_next_boot(&self, report: Report) -> Driven {
        Driven {
            outcome: Outcome::Done,
            trial: "staged",
            report: Some(report),
            message: None,
        }
    }

    /// `not_passing` is what the last report with checks said about those that had not passed.
    fn rolled_back(
        &self,
        report: Report,
        failure: Option<String>,
        not_passing: &[String],
    ) -> Driven {
        let trial = report.trial.as_ref();
        if report
            .refusal
            .as_ref()
            .is_some_and(|refusal| refusal.reason == RefusalReason::InitInterface)
        {
            return self.for_next_boot(report);
        }
        if let Some(refusal) = &report.refusal {
            let message = format!(
                "refused before activation ({}: {})",
                word(&refusal.reason),
                refusal.output.trim()
            );
            return Driven::new(Outcome::Refused, "refused", Some(report), message);
        }
        let checks = match trial.map(not_passing_checks) {
            Some(now) if !now.is_empty() => now,
            _ => not_passing.to_vec(),
        };
        let parts: Vec<String> = [
            failure,
            trial.and_then(|trial| trial.message.clone()),
            (!checks.is_empty()).then(|| format!("checks not passing: {}", checks.join("; "))),
        ]
        .into_iter()
        .flatten()
        .collect();
        let why = if parts.is_empty() {
            "the trial failed".to_string()
        } else {
            parts.join("; ")
        };
        let clean = trial
            .and_then(|trial| trial.rollback.as_ref())
            .is_some_and(|rollback| rollback.clean);
        let where_ = runs_and_boots(&report);
        if clean {
            let message = format!(
                "{why}; the host rolled back: {where_}; data changed during the trial stays; {}",
                self.see_status()
            );
            Driven::new(Outcome::RolledBack, "rolled-back", Some(report), message)
        } else {
            let message = format!(
                "{why}; the rollback did not finish cleanly: {where_}; {}",
                self.see_status()
            );
            Driven::new(Outcome::NeedsHuman, "needs-human", Some(report), message)
        }
    }

    /// Tells the host to roll the trial back because the run was interrupted.
    fn interrupted(&self) -> Driven {
        progress::log_stderr(&format!(
            "belay: {}: interrupted; telling the host to roll back",
            self.name()
        ));
        let answer = self.call(Connection::Fresh, &["rollback"], true);
        let why = answer
            .as_ref()
            .map_or_else(|| "no answer".to_string(), Answer::why);
        let Some(report) = answer.and_then(|answer| answer.report) else {
            return Driven::new(
                Outcome::Interrupted,
                "interrupted",
                None,
                format!(
                    "interrupted; could not tell the host to roll back ({why}); its timer rolls \
                     the trial back; {}",
                    self.see_status()
                ),
            );
        };
        let trial = report.trial.as_ref();
        let clean = trial.and_then(|trial| Some(trial.rollback.as_ref()?.clean));
        let (outcome, column, what) = match (clean, trial.map(|trial| trial.phase)) {
            (Some(true), _) => (Outcome::Interrupted, "interrupted", "the host rolled back"),
            (Some(false), _) => (
                Outcome::NeedsHuman,
                "needs-human",
                "the rollback did not finish cleanly",
            ),
            (None, Some(Phase::Confirmed)) => (
                Outcome::Interrupted,
                "interrupted",
                "too late to roll back, the new system was already kept",
            ),
            (None, _) => (
                Outcome::Interrupted,
                "interrupted",
                "told the host to roll back",
            ),
        };
        let message = format!(
            "interrupted; {what}: {}; {}",
            runs_and_boots(&report),
            self.see_status()
        );
        Driven::new(outcome, column, Some(report), message)
    }
}

/// When the host's timer rolls a trial back; ten minutes from now when the engine does not say.
pub fn rollback_at(seconds_left: Option<u64>) -> Instant {
    Instant::now() + Duration::from_secs(seconds_left.unwrap_or(600))
}

fn trial_progress(trial: &TrialReport) -> String {
    let mut parts = vec![word(&trial.phase)];
    if !trial.checks.is_empty() {
        let passed = trial
            .checks
            .iter()
            .filter(|check| check.state == CheckStatus::Passed)
            .count();
        parts.push(format!("{passed}/{} checks passed", trial.checks.len()));
    }
    if let Some(stable) = trial.stable_for {
        parts.push(format!("stable {stable}s"));
    }
    if let Some(left) = trial.seconds_left {
        parts.push(format!("{left}s left"));
    }
    parts.join(" · ")
}

fn not_passing_checks(trial: &TrialReport) -> Vec<String> {
    not_passing(&trial.checks)
}

/// The checks that have not passed, each with what it said.
pub fn not_passing(checks: &[CheckReport]) -> Vec<String> {
    checks
        .iter()
        .filter(|check| check.state != CheckStatus::Passed)
        .map(|check| match &check.message {
            Some(message) => format!("{}: {message}", check.name),
            None => check.name.clone(),
        })
        .collect()
}

/// Expands `{host}` and `{address}` in one pass so a host name containing `{address}` is not
/// substituted twice.
fn expand_placeholders(template: &str, host: &str, address: &str) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(brace) = rest.find('{') {
        out.push_str(&rest[..brace]);
        rest = &rest[brace..];
        if let Some(after) = rest.strip_prefix("{host}") {
            out.push_str(host);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{address}") {
            out.push_str(address);
            rest = after;
        } else {
            out.push('{');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Runs the host's outside-in checks on this machine, in name order, stopping one that still runs
/// `until` then. `Err` names the first that failed; its output goes to stderr.
fn outside_in(
    host: &Host,
    address: &str,
    programs: &Programs,
    until: Instant,
) -> Result<(), String> {
    for (name, check) in &host.deploy.checks {
        let argv: Vec<String> = check
            .command
            .iter()
            .map(|word| expand_placeholders(word, &host.name, address))
            .collect();
        let Some((program, arguments)) = argv.split_first() else {
            return Err(format!(
                "the outside-in check `{name}` has an empty command"
            ));
        };
        let mut command = programs.command(program);
        command.args(arguments);
        let limits = Limits {
            until: Some(until),
            ..Limits::default()
        };
        let output = child::capture_within(command, program, None, Stderr::Capture, limits)
            .map_err(|error| format!("the outside-in check `{name}` failed: {error}"))?;
        if !output.success() {
            for line in output.stdout.lines().chain(output.stderr.lines()) {
                progress::log_stderr(&format!("belay: {}: check {name}: {line}", host.name));
            }
            return Err(format!(
                "the outside-in check `{name}` failed ({})",
                output.status()
            ));
        }
    }
    Ok(())
}

/// `runs …, boots …` from a report, for messages.
pub fn runs_and_boots(report: &Report) -> String {
    format!(
        "runs {}, boots {}",
        report.running,
        report
            .boot_default
            .as_deref()
            .unwrap_or("an unknown system")
    )
}

#[cfg(test)]
mod tests {
    use super::expand_placeholders;

    #[test]
    fn placeholders_expand_in_a_single_pass() {
        assert_eq!(
            expand_placeholders("https://{address}/{host}", "web-1", "10.0.0.1"),
            "https://10.0.0.1/web-1"
        );
        assert_eq!(
            expand_placeholders("{host}@{address}", "{address}", "10.0.0.1"),
            "{address}@10.0.0.1"
        );
    }
}
