use super::*;
use belay_protocol::{ConfirmMode, Goal, Phase, ResultKind};

use crate::state::STATE_VERSION;

const STABLE: u64 = 15;

fn state(window: Option<StabilityWindow>, failed_units: FailedUnits) -> TrialState {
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
        phase: Phase::Checking,
        timeout: 180,
        stable_seconds: STABLE,
        failed_units,
        failed_before: vec![],
        window,
        checks: vec![],
        message: None,
        refusal: None,
    }
}

fn long_running(state: CheckState, n_restarts: u32, active_enter_mono: u64) -> CheckSample {
    CheckSample {
        name: "app".into(),
        unit: "app.service".into(),
        kind: CheckKind::LongRunning,
        state,
        n_restarts,
        active_enter_mono,
    }
}

fn rerun(state: CheckState) -> CheckSample {
    CheckSample {
        name: "probe".into(),
        unit: "probe.service".into(),
        kind: CheckKind::Rerun,
        state,
        n_restarts: 0,
        active_enter_mono: 0,
    }
}

fn obs(activation: Activation, checks: Vec<CheckSample>, at_secs: u64) -> Observations {
    Observations {
        activation,
        checks,
        new_failed_units: Some(vec![]),
        now_mono: Duration::from_secs(at_secs),
    }
}

fn healthy_checks() -> Vec<CheckSample> {
    vec![
        long_running(CheckState::Passed, 0, 7),
        rerun(CheckState::Passed),
    ]
}

/// Runs rounds through `decide` and `next_window` as the worker does, returning each decision.
fn rounds(failed_units: FailedUnits, rounds: Vec<Observations>) -> Vec<Decision> {
    let mut trial = state(None, failed_units);
    rounds
        .iter()
        .map(|round| {
            let decision = decide(&trial, round);
            trial.window = next_window(trial.window.as_ref(), round);
            decision
        })
        .collect()
}

#[test]
fn activation_outcomes() {
    let trial = state(None, FailedUnits::Fail);
    let decide_exit = |activation| decide(&trial, &obs(activation, healthy_checks(), 100));
    for code in [1, 2, 4] {
        assert_eq!(
            decide_exit(Activation::Exited(code)),
            Decision::RollBack(format!("activation exited with status {code}")),
        );
    }
    assert!(matches!(
        decide_exit(Activation::Exited(127)),
        Decision::RollBack(_)
    ));
    assert_eq!(
        decide_exit(Activation::Killed),
        Decision::RollBack("activation was killed".into())
    );
}

#[test]
fn healthy_only_after_every_round_of_the_window_passed() {
    let decisions = rounds(
        FailedUnits::Fail,
        vec![
            obs(Activation::Exited(0), healthy_checks(), 100),
            obs(Activation::Exited(0), healthy_checks(), 108),
            obs(Activation::Exited(0), healthy_checks(), 114),
            obs(Activation::Exited(0), healthy_checks(), 115),
        ],
    );
    use Decision::*;
    assert_eq!(decisions, [Wait, Wait, Wait, Healthy]);
}

#[test]
fn zero_stable_seconds_is_healthy_on_the_first_passing_round() {
    let mut trial = state(None, FailedUnits::Fail);
    trial.stable_seconds = 0;
    assert_eq!(
        decide(&trial, &obs(Activation::Exited(0), healthy_checks(), 3)),
        Decision::Healthy
    );
}

#[test]
fn no_checks_means_only_the_window_and_failed_units_decide() {
    use Decision::*;
    let decisions = rounds(
        FailedUnits::Fail,
        vec![
            obs(Activation::Exited(0), vec![], 0),
            obs(Activation::Exited(0), vec![], 15),
        ],
    );
    assert_eq!(decisions, [Wait, Healthy]);
}

#[test]
fn a_restart_of_a_long_running_check_starts_the_window_again() {
    use Decision::*;
    let at = |n_restarts, active_enter, secs| {
        obs(
            Activation::Exited(0),
            vec![long_running(CheckState::Passed, n_restarts, active_enter)],
            secs,
        )
    };
    // NRestarts changes at 110, ActiveEnterTimestampMonotonic at 120 (a stop and start).
    let decisions = rounds(
        FailedUnits::Fail,
        vec![
            at(0, 7, 100),
            at(1, 7, 110),
            at(1, 7, 124),
            at(1, 9, 125),
            at(1, 9, 139),
            at(1, 9, 140),
        ],
    );
    assert_eq!(decisions, [Wait, Wait, Wait, Wait, Wait, Healthy]);
}

#[test]
fn a_check_not_passing_starts_the_window_again() {
    use Decision::*;
    let with = |state, secs| {
        obs(
            Activation::Exited(0),
            vec![long_running(CheckState::Passed, 0, 7), rerun(state)],
            secs,
        )
    };
    let decisions = rounds(
        FailedUnits::Fail,
        vec![
            with(CheckState::Passed, 100),
            with(CheckState::Failed("exit-code".into()), 114),
            with(CheckState::Passed, 116),
            with(CheckState::Passed, 130),
            with(CheckState::Passed, 131),
        ],
    );
    assert_eq!(decisions, [Wait, Wait, Wait, Wait, Healthy]);
}

#[test]
fn a_pending_long_running_check_waits_and_restarts_the_window() {
    use Decision::*;
    let with = |state, secs| obs(Activation::Exited(0), vec![long_running(state, 0, 7)], secs);
    let decisions = rounds(
        FailedUnits::Fail,
        vec![
            with(CheckState::Passed, 100),
            with(CheckState::Pending("activating".into()), 110),
            with(CheckState::Passed, 112),
            with(CheckState::Passed, 126),
            with(CheckState::Passed, 127),
        ],
    );
    assert_eq!(decisions, [Wait, Wait, Wait, Wait, Healthy]);
}

#[test]
fn a_failed_long_running_or_missing_check_rolls_back_at_once() {
    let trial = state(None, FailedUnits::Fail);
    let failed = long_running(CheckState::Failed("app.service is failed".into()), 0, 7);
    assert_eq!(
        decide(&trial, &obs(Activation::Exited(0), vec![failed], 100)),
        Decision::RollBack("check app failed: app.service is failed".into())
    );
    let missing = CheckSample {
        kind: CheckKind::Missing,
        ..long_running(CheckState::Failed("app.service is not-found".into()), 0, 0)
    };
    assert!(matches!(
        decide(&trial, &obs(Activation::Exited(0), vec![missing], 100)),
        Decision::RollBack(_)
    ));
}

#[test]
fn a_failed_rerun_check_is_not_yet() {
    let trial = state(None, FailedUnits::Fail);
    let round = obs(
        Activation::Exited(0),
        vec![rerun(CheckState::Failed("exit-code".into()))],
        100,
    );
    assert_eq!(decide(&trial, &round), Decision::Wait);
}

#[test]
fn newly_failed_units_roll_back_unless_warn() {
    let failed_round = |secs| Observations {
        new_failed_units: Some(vec!["new.service".into()]),
        ..obs(Activation::Exited(0), healthy_checks(), secs)
    };
    use Decision::*;
    let fail = rounds(FailedUnits::Fail, vec![failed_round(0)]);
    assert_eq!(
        fail,
        [RollBack(
            "units failed during the trial: new.service".into()
        )]
    );
    let warn = rounds(FailedUnits::Warn, vec![failed_round(0), failed_round(20)]);
    assert_eq!(warn, [Wait, Healthy]);
}

#[test]
fn a_round_without_the_failed_units_waits_and_starts_the_window_again() {
    use Decision::*;
    let known = |secs| obs(Activation::Exited(0), healthy_checks(), secs);
    let unknown = |secs| Observations {
        new_failed_units: None,
        ..known(secs)
    };
    for failed_units in [FailedUnits::Fail, FailedUnits::Warn] {
        let decisions = rounds(
            failed_units,
            vec![known(100), unknown(115), known(117), known(131), known(132)],
        );
        assert_eq!(decisions, [Wait, Wait, Wait, Wait, Healthy]);
    }
}

#[test]
fn a_rerun_check_unit_in_the_failed_list_is_judged_by_its_check_only() {
    let checks = vec![rerun(CheckState::Passed)];
    let unit = checks[0].unit.clone();
    let round = |secs| Observations {
        new_failed_units: Some(vec![unit.clone()]),
        ..obs(Activation::Exited(0), checks.clone(), secs)
    };
    use Decision::*;
    assert_eq!(
        rounds(FailedUnits::Fail, vec![round(0), round(20)]),
        [Wait, Healthy]
    );
}

#[test]
fn only_units_that_failed_during_the_trial_are_new() {
    let before = ["old.service".to_string(), "gone.service".to_string()];
    let now = ["new.service".to_string(), "old.service".to_string()];
    assert_eq!(newly_failed(&before, &[], &now), ["new.service"]);
    assert!(newly_failed(&now, &[], &now).is_empty());
}

#[test]
fn the_unit_of_a_check_that_is_not_required_never_counts_as_failed() {
    let now = ["new.service".to_string(), "optional.service".to_string()];
    assert_eq!(
        newly_failed(&[], &["optional.service"], &now),
        ["new.service"]
    );
}

#[test]
fn next_window_keeps_its_start_while_counters_hold() {
    let first = next_window(None, &obs(Activation::Exited(0), healthy_checks(), 100)).unwrap();
    assert_eq!(first.start_usec, 100_000_000);
    let second = next_window(
        Some(&first),
        &obs(Activation::Exited(0), healthy_checks(), 109),
    )
    .unwrap();
    assert_eq!(second, first);
    assert_eq!(
        stable_for(&second, Duration::from_secs(109)),
        Duration::from_secs(9)
    );
    assert_eq!(
        next_window(
            Some(&first),
            &obs(Activation::Killed, healthy_checks(), 110)
        ),
        None
    );
}

#[test]
fn a_clock_before_the_window_start_counts_as_zero() {
    let window = StabilityWindow {
        start_usec: 10_000_000,
        baselines: vec![],
    };
    assert_eq!(stable_for(&window, Duration::from_secs(5)), Duration::ZERO);
}
