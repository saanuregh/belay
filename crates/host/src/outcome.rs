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

/// The properties of the confirm unit that [`confirm_unit_ended`] reads.
pub const CONFIRM_UNIT_PROPERTIES: [&str; 2] = ["ActiveState", "Job"];

/// Whether the confirm unit neither runs nor waits to start.
pub fn confirm_unit_ended(properties: &BTreeMap<String, String>) -> bool {
    let get = |name: &str| properties.get(name).map_or("", String::as_str);
    matches!(get("ActiveState"), "inactive" | "failed") && matches!(get("Job"), "" | "0")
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
            "exit=4\nlock=acquired\nhooks=ok\nfailed=a.service\nfailed=session-c1.scope\nfailed=b.service\nreboot=no\n",
        );
        assert_eq!(
            record,
            RollbackRecord {
                exit: Some(4),
                lock_acquired: true,
                hooks_ok: true,
                boot_ok: true,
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
        let unit = |active: &str, job: &str| {
            confirm_unit_ended(&BTreeMap::from([
                ("ActiveState".to_string(), active.to_string()),
                ("Job".to_string(), job.to_string()),
            ]))
        };
        assert!(unit("inactive", "") && unit("failed", "") && unit("inactive", "0"));
        // It runs, is being stopped, or waits to start.
        assert!(!unit("activating", "12") && !unit("deactivating", "") && !unit("inactive", "12"));
        // systemd did not say.
        assert!(!confirm_unit_ended(&BTreeMap::new()));

        let checking = state(Phase::Checking);
        let files = TrialFiles {
            decision: Some(DecisionLink::Confirmed),
            confirm: Some(ConfirmRecord::cut_short(&checking)),
            rollback: None,
        };
        assert!(settled(phase(&checking, &files)));
        assert_eq!(exit_status(&checking, &files), exit::NEEDS_HUMAN);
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
