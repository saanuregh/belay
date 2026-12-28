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
            trigger: None,
            asked: false,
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
fn what_began_a_rollback() {
    use RollbackCause::{Request, TimeLimit, Trial, WorkerDied};
    let began = |phase, more: &str| {
        let record = RollbackRecord::parse(&format!("{CLEAN}{more}"));
        let state = state(phase);
        let files = TrialFiles {
            decision: Some(DecisionLink::RollingBack),
            confirm: None,
            rollback: Some(record.clone()),
        };
        (record.report(&state).cause, message(&state, &files))
    };
    let activation = "worker=ended\ntrigger=belay-rollback-t-activation.timer\n";
    let confirm = "worker=ended\ntrigger=belay-rollback-t-confirm.timer\n";
    let because = |text: &str| Some(text.to_string());
    for (phase, record, expected) in [
        (
            Phase::Activating,
            activation,
            (
                Some(TimeLimit),
                because("the activation took longer than its time limit"),
            ),
        ),
        (
            Phase::Checking,
            confirm,
            (Some(TimeLimit), because("the checks did not pass in time")),
        ),
        (
            Phase::AwaitingConfirm,
            confirm,
            (Some(TimeLimit), because("nobody confirmed it in time")),
        ),
        (
            Phase::Confirming,
            confirm,
            (
                Some(TimeLimit),
                because("the confirm did not finish in time"),
            ),
        ),
        // The worker writes this phase, and its reason, before it starts the rollback.
        (Phase::RollingBack, "", (Some(Trial), None)),
        (Phase::Checking, "asked=yes\n", (Some(Request), None)),
        // Someone asked when the timer had begun it already.
        (
            Phase::AwaitingConfirm,
            &format!("asked=yes\n{confirm}"),
            (Some(TimeLimit), because("nobody confirmed it in time")),
        ),
        (
            Phase::Checking,
            "worker=died\ntrigger=belay-rollback-t-confirm.timer\n",
            (
                Some(WorkerDied),
                because("the process that ran the trial died before the trial was decided"),
            ),
        ),
        // Neither systemd nor anyone else said, so nobody is blamed.
        (Phase::Checking, "worker=ended\n", (None, None)),
    ] {
        assert_eq!(began(phase, record), expected, "{phase:?} {record}");
    }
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
