//! How a trial stands, from its state file and the files its units leave beside it: the decision
//! link, the confirm record and the rollback record. Each file has one writer, so a reader never
//! sees two units race on one file.

use std::collections::BTreeMap;

use belay_protocol::{DecisionLink, Phase, RefusalReason, RollbackReport, exit};
use serde::{Deserialize, Serialize};

use crate::state::TrialState;
use crate::units::is_login_session;

/// What the confirm unit wrote when it finished (`/run/belay/<id>/confirm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmRecord {
    /// 0 when the new system is kept as asked; 4 when it runs but could not be made the boot
    /// default.
    pub exit: i32,
    #[serde(default)]
    pub message: Option<String>,
}

impl ConfirmRecord {
    /// Stands in for the record of a confirm unit that died before it wrote one. The confirm may be
    /// run again: the decision stands, and keeping the system twice does no harm.
    pub fn cut_short(state: &TrialState) -> ConfirmRecord {
        let TrialState { id, new, .. } = state;
        ConfirmRecord {
            exit: exit::NEEDS_HUMAN,
            message: Some(format!(
                "{new} runs, but the confirm of trial {id} died before it finished keeping it; to \
                 finish, run on the host: sudo {new}/bin/belay-host confirm --id {id}"
            )),
        }
    }
}

/// The properties of a trial's unit that the functions below read.
pub const UNIT_PROPERTIES: [&str; 4] = ["LoadState", "ActiveState", "SubState", "Job"];

/// Whether a unit neither runs nor waits to start. One that stays active after its program ended
/// (`RemainAfterExit=`) has ended too.
pub fn unit_ended(properties: &BTreeMap<String, String>) -> bool {
    let ended = matches!(
        (
            property(properties, "ActiveState"),
            property(properties, "SubState")
        ),
        ("inactive" | "failed", _) | ("active", "exited")
    );
    ended && !has_job(properties)
}

/// Whether systemd still knows that an ended unit was started.
pub fn unit_ran(properties: &BTreeMap<String, String>) -> bool {
    matches!(property(properties, "ActiveState"), "active" | "failed")
}

/// Whether systemd knows no such unit, so a transient one that stays after its end never started.
pub fn unit_unknown(properties: &BTreeMap<String, String>) -> bool {
    property(properties, "LoadState") == "not-found" && !has_job(properties)
}

fn has_job(properties: &BTreeMap<String, String>) -> bool {
    !matches!(property(properties, "Job"), "" | "0")
}

fn property<'a>(properties: &'a BTreeMap<String, String>, name: &str) -> &'a str {
    properties.get(name).map_or("", String::as_str)
}

/// What the rollback unit wrote when it finished (`/run/belay/<id>/rollback`), as `key=value`
/// lines from its shell script.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RollbackRecord {
    /// The old system's `switch-to-configuration test` status; `None` when the rollback was
    /// killed or its status is not a number.
    pub exit: Option<i32>,
    /// It ran the old system's activation; false when the switch lock stayed held.
    pub lock_acquired: bool,
    /// Every `afterRollback` hook passed.
    pub hooks_ok: bool,
    /// Restoring the profile and boot default succeeded (or was not needed).
    pub boot_ok: bool,
    /// The trial's worker had ended without deciding the trial when the rollback began.
    pub worker_died: bool,
    pub failed_units: Vec<String>,
}

impl RollbackRecord {
    pub fn parse(text: &str) -> RollbackRecord {
        let mut record = RollbackRecord {
            boot_ok: true,
            ..RollbackRecord::default()
        };
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "exit" => record.exit = value.parse().ok(),
                "lock" => record.lock_acquired = value == "acquired",
                "hooks" => record.hooks_ok = value == "ok",
                "boot" => record.boot_ok = value == "ok",
                "worker" => record.worker_died = value == "died",
                "failed" if !value.is_empty() && !is_login_session(value) => {
                    record.failed_units.push(value.to_string());
                }
                _ => {}
            }
        }
        record
    }

    /// The old system was activated without a failed unit, every hook passed, and the profile and
    /// boot default were restored when needed.
    pub fn clean(&self) -> bool {
        self.exit == Some(0) && self.lock_acquired && self.hooks_ok && self.boot_ok
    }

    pub fn report(&self) -> RollbackReport {
        RollbackReport {
            clean: self.clean(),
            exit: self.exit,
            failed_units: self.failed_units.clone(),
        }
    }
}

/// The files beside a trial's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrialFiles {
    pub decision: Option<DecisionLink>,
    pub confirm: Option<ConfirmRecord>,
    pub rollback: Option<RollbackRecord>,
}

/// What the report says about the trial: the confirm's words, else the worker's last ones, after the
/// worker's own death when that is why the trial was rolled back.
pub fn message(state: &TrialState, files: &TrialFiles) -> Option<String> {
    let confirm = files
        .confirm
        .as_ref()
        .and_then(|record| record.message.clone());
    let said = confirm.or_else(|| state.message.clone());
    if !files.rollback.as_ref().is_some_and(|back| back.worker_died) {
        return said;
    }
    let died = "the process that ran the trial died before the trial was decided";
    Some(said.map_or_else(|| died.to_string(), |said| format!("{died}; {said}")))
}

/// The record that a trial's units still owe before the trial settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owed {
    Confirm,
    /// Of the rollback, or of the worker's refusal; also while the trial is undecided.
    Rollback,
}

/// `None` once the trial has its last record, or when another engine decided it.
pub fn owed_record(state: &TrialState, files: &TrialFiles) -> Option<Owed> {
    match files.decision {
        Some(DecisionLink::Confirmed) => files.confirm.is_none().then_some(Owed::Confirm),
        Some(DecisionLink::RollingBack) | None => {
            (files.rollback.is_none() && state.phase != Phase::RolledBack).then_some(Owed::Rollback)
        }
        Some(_) => None,
    }
}

/// Stands in for the owed record of units that ended without it, so that the trial settles and needs
/// a human.
pub fn settle_lost(state: &mut TrialState, files: &mut TrialFiles) {
    match owed_record(state, files) {
        Some(Owed::Confirm) => files.confirm = Some(ConfirmRecord::cut_short(state)),
        Some(Owed::Rollback) => {
            // A rollback that could not create the link, because /run was full, ran without it.
            files.decision = Some(DecisionLink::RollingBack);
            files.rollback = Some(RollbackRecord::default());
            let id = &state.id;
            let lost = format!(
                "trial {id} ended without a record of how; look at what runs, and at: sudo \
                 journalctl -u belay-trial-{id} -u belay-rollback-{id}"
            );
            state.message = Some(match state.message.take() {
                Some(message) => format!("{message}; {lost}"),
                None => lost,
            });
        }
        None => {}
    }
}

/// The phase to report. The decision link outranks the worker's phase, because the worker may
/// write one more round after the confirm or the rollback claimed the trial.
pub fn phase(state: &TrialState, files: &TrialFiles) -> Phase {
    match files.decision {
        Some(DecisionLink::Confirmed) if files.confirm.is_some() => Phase::Confirmed,
        Some(DecisionLink::Confirmed) => Phase::Confirming,
        Some(DecisionLink::RollingBack)
            if files.rollback.is_some() || state.phase == Phase::RolledBack =>
        {
            Phase::RolledBack
        }
        Some(DecisionLink::RollingBack) => Phase::RollingBack,
        _ => state.phase,
    }
}

/// Whether a waiting caller can return: the trial is decided, or it waits for someone else's
/// confirm.
pub fn settled(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::AwaitingConfirm | Phase::Confirmed | Phase::RolledBack
    )
}

/// The exit status that says how the trial stands: 0 kept or awaiting its confirm, 1 rolled
/// back cleanly, 3 refused before anything was activated, 4 needs a human, 75 still running, 100
/// nothing activated because the init interface changed (the new system waits for a reboot).
pub fn exit_status(state: &TrialState, files: &TrialFiles) -> i32 {
    match phase(state, files) {
        Phase::AwaitingConfirm => exit::OK,
        Phase::Confirmed => files.confirm.as_ref().map_or(exit::OK, |c| c.exit),
        Phase::RolledBack
            if state
                .refusal
                .as_ref()
                .is_some_and(|refusal| refusal.reason == RefusalReason::InitInterface) =>
        {
            exit::NEEDS_REBOOT
        }
        Phase::RolledBack if state.refusal.is_some() => exit::REFUSED,
        Phase::RolledBack => match &files.rollback {
            Some(record) if record.clean() => exit::FAILED,
            _ => exit::NEEDS_HUMAN,
        },
        _ => exit::PENDING,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use belay_protocol::{ConfirmMode, Goal, Refusal, RefusalReason, ResultKind};

    use crate::config::FailedUnits;
    use crate::state::STATE_VERSION;

    fn state(phase: Phase) -> TrialState {
        TrialState {
            state_version: STATE_VERSION,
            id: "t".into(),
            result: ResultKind::Started,
            goal: Goal::Switch,
            confirm: ConfirmMode::Remote,
            specialisation: None,
            parent: None,
            old: "/nix/store/o".into(),
            new: "/nix/store/n".into(),
            skip_activation: false,
            environment: vec![],
            profile_had_new: false,
            phase,
            timeout: 180,
            stable_seconds: 15,
            failed_units: FailedUnits::Fail,
            failed_before: vec![],
            window: None,
            checks: vec![],
            message: None,
            refusal: None,
        }
    }

    const CLEAN: &str = "exit=0\nlock=acquired\nhooks=ok\n";

    #[test]
    fn rollback_records_parse_and_judge_cleanliness() {
        let record = RollbackRecord::parse(
            "exit=4\nlock=acquired\nhooks=ok\nworker=ended\nfailed=a.service\nfailed=session-c1.scope\nfailed=b.service\nreboot=no\n",
        );
        assert_eq!(
            record,
            RollbackRecord {
                exit: Some(4),
                lock_acquired: true,
                hooks_ok: true,
                boot_ok: true,
                worker_died: false,
                failed_units: vec!["a.service".into(), "b.service".into()],
            }
        );
        assert!(!record.clean());
        assert!(RollbackRecord::parse(CLEAN).clean());
        assert!(!RollbackRecord::parse("exit=0\nlock=never\nhooks=ok\n").clean());
        assert!(!RollbackRecord::parse("exit=0\nlock=acquired\nhooks=failed\n").clean());
        assert!(!RollbackRecord::parse("exit=0\nlock=acquired\nhooks=ok\nboot=failed\n").clean());
        assert!(
            RollbackRecord::parse("exit=0\nlock=acquired\nhooks=ok\nfailed=\n")
                .failed_units
                .is_empty()
        );
        let killed = RollbackRecord::parse("exit=KILL\nlock=unknown\nhooks=ok\nreboot=yes\n");
        assert_eq!(killed.exit, None);
        assert!(!killed.clean());
    }

    #[test]
    fn the_death_of_the_worker_is_named_first() {
        let mut state = state(Phase::Checking);
        let rolled_back = |record: &str| TrialFiles {
            decision: Some(DecisionLink::RollingBack),
            confirm: None,
            rollback: Some(RollbackRecord::parse(record)),
        };
        let died = "the process that ran the trial died before the trial was decided";
        assert_eq!(message(&state, &rolled_back(CLEAN)), None);
        let dead = rolled_back(&format!("{CLEAN}worker=died\n"));
        assert_eq!(message(&state, &dead).as_deref(), Some(died));
        state.message = Some("units failed during the trial: a.service".into());
        assert_eq!(
            message(&state, &dead),
            Some(format!("{died}; units failed during the trial: a.service"))
        );
        assert_eq!(message(&state, &rolled_back(CLEAN)), state.message);
    }

    #[test]
    fn the_decision_link_outranks_the_workers_phase() {
        let checking = state(Phase::Checking);
        let files = |decision, confirm, rollback| TrialFiles {
            decision,
            confirm,
            rollback,
        };
        assert_eq!(phase(&checking, &files(None, None, None)), Phase::Checking);
        let confirmed = Some(DecisionLink::Confirmed);
        assert_eq!(
            phase(&checking, &files(confirmed, None, None)),
            Phase::Confirming
        );
        let record = ConfirmRecord {
            exit: 0,
            message: None,
        };
        assert_eq!(
            phase(&checking, &files(confirmed, Some(record), None)),
            Phase::Confirmed
        );
        let rolling = Some(DecisionLink::RollingBack);
        assert_eq!(
            phase(&checking, &files(rolling, None, None)),
            Phase::RollingBack
        );
        assert_eq!(
            phase(
                &checking,
                &files(rolling, None, Some(RollbackRecord::parse(CLEAN)))
            ),
            Phase::RolledBack
        );
        // A refused trial is rolled back without a rollback unit.
        assert_eq!(
            phase(&state(Phase::RolledBack), &files(rolling, None, None)),
            Phase::RolledBack
        );
    }

    #[test]
    fn exit_statuses() {
        let with = |decision, confirm, rollback| TrialFiles {
            decision,
            confirm,
            rollback,
        };
        let checking = state(Phase::Checking);
        assert_eq!(exit_status(&checking, &with(None, None, None)), 75);
        assert_eq!(
            exit_status(&state(Phase::AwaitingConfirm), &with(None, None, None)),
            0
        );
        let confirmed = Some(DecisionLink::Confirmed);
        let record = |exit| {
            Some(ConfirmRecord {
                exit,
                message: None,
            })
        };
        assert_eq!(exit_status(&checking, &with(confirmed, None, None)), 75);
        assert_eq!(exit_status(&checking, &with(confirmed, record(0), None)), 0);
        assert_eq!(exit_status(&checking, &with(confirmed, record(4), None)), 4);
        let rolling = Some(DecisionLink::RollingBack);
        assert_eq!(exit_status(&checking, &with(rolling, None, None)), 75);
        let clean = Some(RollbackRecord::parse(CLEAN));
        assert_eq!(exit_status(&checking, &with(rolling, None, clean)), 1);
        let degraded = Some(RollbackRecord::parse("exit=4\nlock=acquired\nhooks=ok\n"));
        assert_eq!(exit_status(&checking, &with(rolling, None, degraded)), 4);
        let mut refused = state(Phase::RolledBack);
        refused.refusal = Some(Refusal {
            reason: RefusalReason::BeforeTrialHook,
            output: String::new(),
        });
        assert_eq!(exit_status(&refused, &with(rolling, None, None)), 3);
        // The worker's activation exited 100: nothing activated, the new system waits for a boot.
        refused.refusal = Some(Refusal {
            reason: RefusalReason::InitInterface,
            output: String::new(),
        });
        assert_eq!(exit_status(&refused, &with(rolling, None, None)), 100);
    }

    #[test]
    fn a_confirm_that_died_settles_the_trial_and_needs_a_human() {
        let mut checking = state(Phase::Checking);
        let mut files = TrialFiles {
            decision: Some(DecisionLink::Confirmed),
            ..TrialFiles::default()
        };
        assert_eq!(owed_record(&checking, &files), Some(Owed::Confirm));
        settle_lost(&mut checking, &mut files);
        assert_eq!(files.confirm, Some(ConfirmRecord::cut_short(&checking)));
        assert!(settled(phase(&checking, &files)));
        assert_eq!(exit_status(&checking, &files), exit::NEEDS_HUMAN);
    }

    #[test]
    fn units_that_ended_or_never_started() {
        let unit = |load: &str, active: &str, sub: &str, job: &str| {
            let values = [load, active, sub, job].map(String::from);
            UNIT_PROPERTIES
                .map(String::from)
                .into_iter()
                .zip(values)
                .collect::<BTreeMap<_, _>>()
        };
        // Its program ended, though `RemainAfterExit=` keeps it active.
        let done = unit("loaded", "active", "exited", "");
        let failed = unit("loaded", "failed", "failed", "0");
        let gone = unit("not-found", "inactive", "dead", "");
        assert!([&done, &failed, &gone].into_iter().all(unit_ended));
        assert!(unit_ran(&done) && unit_ran(&failed) && !unit_ran(&gone));
        assert!(unit_unknown(&gone) && !unit_unknown(&done) && !unit_unknown(&failed));
        // It runs, is being stopped, waits for its time, or waits to start.
        for unit in [
            unit("loaded", "activating", "start", "12"),
            unit("loaded", "deactivating", "stop-post", ""),
            unit("loaded", "active", "waiting", ""),
            unit("loaded", "inactive", "dead", "12"),
            unit("not-found", "inactive", "dead", "12"),
            // systemd did not say.
            BTreeMap::new(),
        ] {
            assert!(!unit_ended(&unit) && !unit_unknown(&unit), "{unit:?}");
        }
    }

    #[test]
    fn a_rollback_or_refusal_that_died_settles_the_trial_and_needs_a_human() {
        for (decision, at) in [
            // The refusal could not be written, or the rollback died.
            (Some(DecisionLink::RollingBack), Phase::Activating),
            // The rollback ran without its link.
            (None, Phase::AwaitingConfirm),
        ] {
            let mut state = state(at);
            state.message = Some("activation exited with status 4".into());
            let mut files = TrialFiles {
                decision,
                ..TrialFiles::default()
            };
            assert_eq!(owed_record(&state, &files), Some(Owed::Rollback));
            settle_lost(&mut state, &mut files);
            assert_eq!(phase(&state, &files), Phase::RolledBack);
            assert_eq!(exit_status(&state, &files), exit::NEEDS_HUMAN);
            let message = state.message.unwrap();
            assert!(
                message.starts_with("activation exited with status 4; trial t ended"),
                "{message}"
            );
        }
        // What was refused, rolled back or decided by another engine owes nothing.
        for (decision, rollback, at) in [
            (Some(DecisionLink::RollingBack), None, Phase::RolledBack),
            (
                Some(DecisionLink::RollingBack),
                Some(RollbackRecord::parse(CLEAN)),
                Phase::Checking,
            ),
            (Some(DecisionLink::Unknown), None, Phase::Checking),
        ] {
            let files = TrialFiles {
                decision,
                confirm: None,
                rollback,
            };
            assert_eq!(owed_record(&state(at), &files), None, "{files:?}");
        }
    }

    #[test]
    fn settled_phases() {
        assert!(settled(Phase::AwaitingConfirm));
        assert!(settled(Phase::Confirmed));
        assert!(settled(Phase::RolledBack));
        for phase in [
            Phase::Activating,
            Phase::Checking,
            Phase::Confirming,
            Phase::RollingBack,
        ] {
            assert!(!settled(phase), "{phase:?}");
        }
    }
}
