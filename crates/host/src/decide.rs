//! The pure trial decision: from the trial's state and one round of observations, whether to wait,
//! keep the system, roll back, or give up with nothing to undo. Time is monotonic; the confirm
//! deadline is the confirm timer itself, so it never appears here.

use std::time::Duration;

use crate::checks::{CheckKind, CheckSample, CheckState};
use crate::config::FailedUnits;
use crate::state::{Baseline, StabilityWindow, TrialState};

/// `switch-to-configuration` exit statuses.
const EXIT_INIT_INTERFACE: i32 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Wait,
    Healthy,
    RollBack(String),
    /// Nothing was activated, so there is nothing to undo; report `needs-reboot`.
    Fail(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activation {
    Running,
    Exited(i32),
    Killed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observations {
    pub activation: Activation,
    pub checks: Vec<CheckSample>,
    /// Failed units that were not failed when the trial started ([`newly_failed`]).
    pub new_failed_units: Vec<String>,
    /// Monotonic time of this round.
    pub now_mono: Duration,
}

/// Decides one round. The window this round ends with is [`next_window`]; the caller stores it in
/// the state for the next round.
pub fn decide(state: &TrialState, obs: &Observations) -> Decision {
    match obs.activation {
        Activation::Running => return Decision::Wait,
        Activation::Killed => return Decision::RollBack("activation was killed".into()),
        Activation::Exited(0) => {}
        Activation::Exited(EXIT_INIT_INTERFACE) => {
            return Decision::Fail(
                "the init interface changed; nothing was activated, the new system needs a reboot"
                    .into(),
            );
        }
        Activation::Exited(code) => {
            return Decision::RollBack(format!("activation exited with status {code}"));
        }
    }
    for check in &obs.checks {
        if let CheckState::Failed(message) = &check.state
            && check.kind != CheckKind::Rerun
        {
            return Decision::RollBack(format!("check {} failed: {message}", check.name));
        }
    }
    // A rerun check's own unit is judged by its check, not by systemd's failed list.
    let failed: Vec<&str> = obs
        .new_failed_units
        .iter()
        .filter(|unit| !obs.checks.iter().any(|check| &check.unit == *unit))
        .map(String::as_str)
        .collect();
    if !failed.is_empty() && state.failed_units == FailedUnits::Fail {
        return Decision::RollBack(format!(
            "units failed during the trial: {}",
            failed.join(", ")
        ));
    }
    let Some(window) = next_window(state.window.as_ref(), obs) else {
        return Decision::Wait;
    };
    let stable = stable_for(&window, obs.now_mono) >= Duration::from_secs(state.stable_seconds);
    if stable {
        Decision::Healthy
    } else {
        Decision::Wait
    }
}

/// The stability window after this round: none while activation runs or any check does not pass;
/// it starts again when a long-running check's `NRestarts` or `ActiveEnterTimestampMonotonic`
/// differs from the window's start.
pub fn next_window(
    previous: Option<&StabilityWindow>,
    obs: &Observations,
) -> Option<StabilityWindow> {
    if obs.activation != Activation::Exited(0) || !obs.checks.iter().all(CheckSample::passed) {
        return None;
    }
    let baselines: Vec<Baseline> = obs
        .checks
        .iter()
        .filter(|check| check.kind == CheckKind::LongRunning)
        .map(|check| Baseline {
            name: check.name.clone(),
            n_restarts: check.n_restarts,
            active_enter_mono: check.active_enter_mono,
        })
        .collect();
    match previous {
        Some(window) if window.baselines == baselines => Some(window.clone()),
        _ => Some(StabilityWindow {
            start_usec: micros(obs.now_mono),
            baselines,
        }),
    }
}

/// How long the window has lasted at `now`.
pub fn stable_for(window: &StabilityWindow, now: Duration) -> Duration {
    Duration::from_micros(micros(now).saturating_sub(window.start_usec))
}

/// Units failed now that were not failed before the trial, in `now`'s order. `optional` are the
/// units of checks that do not decide, so their failure does not either.
pub fn newly_failed(before: &[String], optional: &[&str], now: &[String]) -> Vec<String> {
    now.iter()
        .filter(|unit| !before.contains(unit) && !optional.contains(&unit.as_str()))
        .cloned()
        .collect()
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
