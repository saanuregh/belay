//! Driving one host's trial: start it, poll it, and when it waits for its confirm, prove a fresh
//! login and the checks from this machine before confirming it over a new connection.
//!
//! On any failure the deployer does nothing and lets the host's timer roll the trial back; it
//! sends `rollback` only when the run is interrupted.

mod endings;
mod from_here;
pub mod words;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::time::{Duration, Instant, SystemTime};

use belay_protocol::{CheckReport, CheckStatus, Phase, Report, ResultKind, exit};

use crate::child::Stderr;
use crate::cli::DeployGoal;
use crate::engine::{self, Answer};
use crate::interrupt;
use crate::inventory::Host;
use crate::left::{self, Standing};
use crate::programs::Programs;
use crate::report::Outcome;
use crate::report::ending::Look;
use crate::session::Session;
use crate::ssh::{self, Connection};
use crate::ui::progress::HostJob;
use crate::ui::{self, clock, format_seconds, notice};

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
    /// The JSON's `trial`: `kept`, `unchanged`, `staged`, `rolled-back`, `refused`, `needs-human`,
    /// `interrupted`.
    pub trial: &'static str,
    /// The engine's last report.
    pub report: Option<Report>,
    /// What happened, the cause first, a sentence each.
    pub details: Vec<String>,
    pub look: Option<Look>,
}

impl Driven {
    pub fn new(
        outcome: Outcome,
        trial: &'static str,
        report: Option<Report>,
        details: Vec<String>,
    ) -> Self {
        Driven {
            outcome,
            trial,
            report,
            details,
            look: None,
        }
    }

    pub fn look(mut self, look: Look) -> Self {
        self.look = Some(look);
        self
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
    /// Whether a confirm was sent, after which the host may keep the new system whatever belay hears.
    pub confirm_sent: Cell<bool>,
}

impl Trial<'_> {
    fn name(&self) -> &str {
        &self.host.name
    }

    fn call(&self, connection: Connection, args: &[&str], root: bool) -> Option<Answer> {
        match engine::call(self.session, self.name(), connection, self.new, args, root) {
            Ok(answer) => Some(answer),
            Err(error) => {
                notice!(Error, Some(self.name()), "{error}");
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
                vec!["the run was interrupted; nothing changed".to_string()],
            );
        }
        let mut args = vec!["start", "--confirm", "remote"];
        if goal == DeployGoal::Boot {
            args.extend(["--goal", "boot"]);
        }
        let standing = match goal {
            DeployGoal::Boot => Standing::KeepingForNextBoot,
            DeployGoal::Switch => Standing::Starting,
        };
        left::set(self.name(), standing);
        // A periodic `belay-host check` holds `start` until its round ends.
        self.progress.message("starting its trial");
        self.say("starting its trial");
        let Some(start) = self.call(Connection::Shared, &args, true) else {
            return Driven::new(
                Outcome::Refused,
                "refused",
                None,
                vec!["could not run the engine's `start`; nothing changed".to_string()],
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
            (Some(exit::OK), Some(report)) if report.result == ResultKind::Unchanged => {
                Driven::new(Outcome::Done, "unchanged", start.report, Vec::new())
            }
            (Some(exit::OK), Some(report)) => match &report.trial {
                Some(trial) => {
                    self.progress.message(&words::phase(trial));
                    self.say(&format!("trial {} runs; waiting for its checks", trial.id));
                    let id = trial.id.clone();
                    let left = trial.seconds_left;
                    self.follow(&id, left)
                }
                // `--goal boot` activates nothing: the new system is staged or committed for the
                // next boot.
                None if goal == DeployGoal::Boot => endings::for_next_boot(report.clone()),
                None => self.broken_start("the engine started no trial", start.report),
            },
            (Some(exit::NEEDS_REBOOT), _) if goal == DeployGoal::Switch => {
                self.print(
                    "the new system takes effect only after a reboot; keeping it for the next boot",
                );
                self.drive(DeployGoal::Boot)
            }
            // `start` without `--wait` never exits 1: that is sudo or the login refusing.
            (Some(exit::FAILED | exit::REFUSED | exit::USAGE | exit::NEEDS_REBOOT), report) => {
                let why = match report.and_then(|report| report.refusal.as_ref()) {
                    Some(refusal) => words::refused(refusal),
                    None => start.why(),
                };
                Driven::new(
                    Outcome::Refused,
                    "refused",
                    start.report.clone(),
                    vec![why, "nothing changed".to_string()],
                )
            }
            _ if goal == DeployGoal::Boot => endings::boot_in_doubt(&start),
            _ if ssh::unreachable(&start.output) => self.silent(
                &format!(
                    "the connection broke while its trial started ({})",
                    start.why()
                ),
                None,
            ),
            _ => self.broken_start(
                &format!("the engine's `start` failed ({})", start.why()),
                start.report.clone(),
            ),
        }
    }

    /// `start` ended in a way that leaves open whether a trial runs.
    fn broken_start(&self, what: &str, report: Option<Report>) -> Driven {
        let mut details = vec![what.to_string()];
        details.extend(report.as_ref().map(words::state));
        details.push("a trial that did start is undone by the host's own timer".to_string());
        Driven::new(Outcome::NeedsHuman, "needs-human", report, details).look(Look::Status)
    }

    /// The host does not answer any more. `last_seen` is its countdown and when that was read.
    fn silent(&self, what: &str, last_seen: Option<&(u64, String)>) -> Driven {
        let mut details = vec![what.to_string()];
        if self.confirm_sent.get() {
            details.push(
                "the confirm was sent, but no answer came: the host may have kept the new system"
                    .to_string(),
            );
            return Driven::new(Outcome::NeedsHuman, "needs-human", None, details)
                .look(Look::Silent { timer: false });
        }
        let last_seen = last_seen.map_or_else(String::new, |(left, at)| {
            format!("; last seen: {}, at {at}", words::rolls_back_in(*left))
        });
        details.push(format!(
            "belay does not know what it runs; its own timer undoes the trial{last_seen}"
        ));
        Driven::new(Outcome::NeedsHuman, "needs-human", None, details)
            .look(Look::Silent { timer: true })
    }

    /// Polls the trial until it is decided, confirming it once it waits for that and every check from
    /// here passes.
    fn follow(&self, id: &str, seconds_left: Option<u64>) -> Driven {
        let mut deadline = rollback_at(seconds_left);
        left::set(
            self.name(),
            Standing::OnTrial(seconds_left.map(|_| deadline)),
        );
        let mut last_seen = seconds_left.map(|left| (left, clock(SystemTime::now())));
        let mut answered = Instant::now();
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
                    return self.silent(
                        &format!("belay lost contact with the host ({why})"),
                        last_seen.as_ref(),
                    );
                }
                self.progress.message(&format!(
                    "no answer for {} · it rolls back by itself unless it was confirmed",
                    format_seconds(answered.elapsed().as_secs())
                ));
                interrupt::sleep(POLL);
                continue;
            };
            answered = Instant::now();
            let Some(trial) = report.trial.as_ref().filter(|trial| trial.id == id) else {
                return endings::gone(id, report);
            };
            if let Some(left) = trial.seconds_left {
                deadline = rollback_at(Some(left));
                if !self.confirm_sent.get() {
                    left::set(self.name(), Standing::OnTrial(Some(deadline)));
                }
                last_seen = Some((left, clock(SystemTime::now())));
            }
            if !self.progress.is_live() {
                for check in &trial.checks {
                    self.say_once(check, &mut said);
                }
            }
            if !trial.checks.is_empty() {
                not_passing = words::pending_checks(trial);
            }
            match trial.phase {
                Phase::Confirmed => {
                    return endings::kept(report);
                }
                Phase::RolledBack => {
                    return endings::rolled_back(report, failure, &not_passing);
                }
                Phase::AwaitingConfirm if !giving_up => {
                    if trial.seconds_left.is_some_and(|left| left < CONFIRM_MARGIN) {
                        giving_up = true;
                        self.progress
                            .message(&format!("not confirmed in time · {}", words::phase(trial)));
                        self.say(&format!(
                            "not confirming with less than {CONFIRM_MARGIN} s left; the host's timer \
                             rolls the trial back"
                        ));
                    } else {
                        match self.try_confirm(id, deadline) {
                            Ok(driven) => {
                                return driven;
                            }
                            Err(why) => {
                                self.say(&format!("not confirmed yet: {why}"));
                                failure = Some(why);
                            }
                        }
                    }
                }
                _ => {
                    let checks = words::not_passing(&trial.checks).join("; ");
                    self.progress
                        .message(&[words::phase(trial), checks].join(" · "));
                }
            }
            interrupt::sleep(POLL);
        }
    }

    /// Prints a step where no live row shows it.
    fn say(&self, what: &str) {
        if !self.progress.is_live() {
            self.print(&what.replace('\n', " | "));
        }
    }

    /// Prints a line about the host, which does not wait for a terminal that takes none.
    fn print(&self, line: &str) {
        let (host, line) = (self.name().to_string(), line.to_string());
        ui::patiently(move || notice!(Info, Some(host.as_str()), "{line}"));
    }

    /// Prints what a check says, once for each thing it says.
    fn say_once(&self, check: &CheckReport, said: &mut BTreeSet<(String, String)>) {
        let Some(message) = &check.message else {
            return;
        };
        if said.insert((check.name.clone(), message.clone())) {
            let yet = match check.state {
                CheckStatus::Passed => "",
                _ => " (not passing yet)",
            };
            self.say(&format!("check {}{yet}: {}", check.name, message.trim()));
        }
    }

    /// [`Trial::try_confirm`] once. A confirm without an answer is looked into, because the host may have
    /// kept the system all the same.
    pub fn confirm_once(&self, id: &str, deadline: Instant) -> Result<Driven, String> {
        let why = match self.try_confirm(id, deadline) {
            Err(why) if self.confirm_sent.get() => why,
            answered => return answered,
        };
        let until = Instant::now() + CONTACT_GRACE;
        let mut still_waiting = false;
        loop {
            let report = self
                .call(Connection::Fresh, &["status"], false)
                .and_then(|answer| answer.report);
            let phase = report
                .as_ref()
                .and_then(|report| report.trial.as_ref())
                .filter(|trial| trial.id == id)
                .map(|trial| trial.phase);
            match (report, phase) {
                (Some(report), Some(Phase::Confirmed)) => return Ok(endings::kept(report)),
                (Some(report), Some(Phase::RolledBack)) => {
                    return Ok(endings::rolled_back(report, Some(why), &[]));
                }
                // Seen twice: the confirm is not on its way any more.
                (_, Some(Phase::AwaitingConfirm)) if still_waiting => return Err(why),
                (_, Some(Phase::AwaitingConfirm)) => still_waiting = true,
                (Some(report), None) => return Ok(endings::gone(id, report)),
                _ => {}
            }
            if Instant::now() > until || !interrupt::sleep(POLL) {
                return Ok(self.silent(&why, None));
            }
        }
    }

    /// A fresh login, the checks from here, then `confirm` over a new connection, all before the
    /// host's timer fires at `deadline`. `Err` says why the trial was not confirmed this round.
    pub fn try_confirm(&self, id: &str, deadline: Instant) -> Result<Driven, String> {
        let step = |what: &str| {
            let left = deadline.saturating_duration_since(Instant::now()).as_secs();
            self.progress.message(&format!(
                "confirming · {} · {what}",
                words::rolls_back_in(left)
            ));
        };
        step("logging in again");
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
                return Err(format!(
                    "a fresh login with sudo failed ({}): {}",
                    output.status(),
                    output.stderr.trim()
                ));
            }
            Err(error) => return Err(format!("a fresh login failed: {error}")),
        }
        // Past this moment there is no time left to confirm.
        let until = deadline
            .checked_sub(Duration::from_secs(CONFIRM_MARGIN))
            .unwrap_or(deadline);
        from_here::check(self.host, self.address, self.programs, until, |name| {
            step(&format!("check {name} from here"));
        })?;
        interrupt::check().map_err(|error| error.to_string())?;
        // The proofs took time.
        let left = self
            .call(Connection::Fresh, &["status"], false)
            .and_then(|answer| answer.report)
            .and_then(|report| report.trial.filter(|trial| trial.id == id))
            .and_then(|trial| trial.seconds_left);
        if left.is_some_and(|left| left < CONFIRM_MARGIN) {
            return Err(format!(
                "less than {CONFIRM_MARGIN} s were left after the checks from here"
            ));
        }
        interrupt::check().map_err(|error| error.to_string())?;
        step("keeping the new system");
        self.confirm_sent.set(true);
        left::set(self.name(), Standing::ToldToKeep);
        let Some(confirm) = self.call(Connection::Fresh, &["confirm", "--id", id], true) else {
            return Err("could not run the engine's `confirm`".to_string());
        };
        let failed = confirm.why();
        match (confirm.code(), confirm.report) {
            (Some(exit::OK), Some(report)) => Ok(endings::kept(report)),
            (Some(exit::FAILED), Some(report)) => Ok(endings::rolled_back(report, None, &[])),
            (Some(exit::NEEDS_HUMAN), Some(report)) => Ok(endings::not_kept_cleanly(
                report,
                "the confirm did not finish cleanly".to_string(),
            )),
            (Some(exit::PENDING), _) => {
                self.confirm_sent.set(false);
                left::set(self.name(), Standing::OnTrial(Some(deadline)));
                Err("the engine says the trial is not healthy yet".to_string())
            }
            _ => Err(format!("`confirm` failed ({failed})")),
        }
    }

    /// Tells the host to roll the trial back because the run was interrupted.
    fn interrupted(&self) -> Driven {
        self.progress.message("rolling back · the run was stopped");
        self.say("interrupted; telling the host to roll back; Ctrl-C again leaves at once");
        left::told_to_roll_back(self.name());
        let answer = self.call(Connection::Fresh, &["rollback"], true);
        let why = answer
            .as_ref()
            .map_or_else(|| "no answer".to_string(), Answer::why);
        let driven =
            |report, details| Driven::new(Outcome::Interrupted, "interrupted", report, details);
        let Some(report) = answer.and_then(|answer| answer.report) else {
            let decides = if self.confirm_sent.get() {
                "the confirm was sent before, so the host may have kept the new system"
            } else {
                "its own timer rolls the trial back"
            };
            let details = vec![format!(
                "belay could not tell it to roll back ({why}); {decides}"
            )];
            return driven(None, details).look(Look::Silent {
                timer: !self.confirm_sent.get(),
            });
        };
        let state = words::state(&report);
        let trial = report.trial.as_ref();
        let rollback = trial.and_then(|trial| trial.rollback.clone());
        match (rollback, trial.map(|trial| trial.phase)) {
            (Some(rollback), _) if rollback.clean => driven(
                Some(report),
                vec![format!(
                    "the host rolled back: {state}; data changed during the trial stays"
                )],
            ),
            (Some(rollback), _) => {
                let details = vec![
                    words::unclean(Some(&rollback)),
                    format!("{state}; data changed during the trial stays"),
                ];
                Driven::new(Outcome::NeedsHuman, "needs-human", Some(report), details)
                    .look(Look::Status)
            }
            (None, Some(Phase::Confirmed)) => driven(
                Some(report),
                vec![format!(
                    "too late to roll back, the new system was already kept: {state}"
                )],
            ),
            (None, _) => driven(
                Some(report),
                vec!["told to roll back; not finished when belay stopped".to_string()],
            )
            .look(Look::Status),
        }
    }
}

/// When the host's timer rolls a trial back; ten minutes from now when the engine does not say.
pub fn rollback_at(seconds_left: Option<u64>) -> Instant {
    Instant::now() + Duration::from_secs(seconds_left.unwrap_or(600))
}
