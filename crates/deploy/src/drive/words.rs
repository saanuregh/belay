//! A trial in words, for the live rows, `belay status` and the end report.

use belay_protocol::{
    CheckReport, CheckStatus, Phase, Refusal, Report, RollbackReport, TrialReport,
};

use crate::report::word;
use crate::ui::format_seconds;

/// What the trial does now, without its checks' messages, and when it rolls back.
pub fn phase(trial: &TrialReport) -> String {
    let word = step(trial);
    match (trial.phase, trial.seconds_left) {
        (Phase::Confirmed | Phase::RolledBack | Phase::RollingBack, _) | (_, None) => word,
        (_, Some(left)) => format!("{word} · {}", rolls_back_in(left)),
    }
}

/// What the trial does now, such as `checking 1/2`.
pub fn step(trial: &TrialReport) -> String {
    match trial.phase {
        Phase::Activating => "activating".to_string(),
        Phase::Checking if trial.checks.is_empty() => "checking".to_string(),
        Phase::Checking => {
            let passed = trial.checks.len() - pending(&trial.checks).count();
            format!("checking {passed}/{}", trial.checks.len())
        }
        Phase::AwaitingConfirm => "waiting for confirm".to_string(),
        Phase::Confirming => "confirming".to_string(),
        Phase::Confirmed => "kept".to_string(),
        Phase::RollingBack => "rolling back".to_string(),
        Phase::RolledBack => "rolled back".to_string(),
        Phase::Unknown => "in a phase this belay does not know".to_string(),
    }
}

pub fn rolls_back_in(seconds: u64) -> String {
    format!("rolls back in {}", format_seconds(seconds))
}

fn pending(checks: &[CheckReport]) -> impl Iterator<Item = &CheckReport> {
    checks
        .iter()
        .filter(|check| check.state != CheckStatus::Passed)
}

/// Why a trial was rolled back that belay itself did not end.
pub const ASKED_FOR: &str = "someone asked for it, for example with `belay rollback`";

/// The checks that have not passed, each with what it said.
pub fn not_passing(checks: &[CheckReport]) -> Vec<String> {
    pending(checks)
        .map(|check| match &check.message {
            Some(message) => format!("{}: {}", check.name, message.trim()),
            None => check.name.clone(),
        })
        .collect()
}

/// `check api: HTTP 503` for the end report.
pub fn failed_check(check: &CheckReport) -> String {
    match check.message.as_deref().map(str::trim) {
        Some(message) if !message.is_empty() => format!("check {}: {message}", check.name),
        _ => format!("check {} did not pass", check.name),
    }
}

/// The engine's refusal in words.
pub fn refused(refusal: &Refusal) -> String {
    let refused = format!("the engine refused the trial ({})", word(&refusal.reason));
    match refusal.output.trim() {
        "" => refused,
        output => format!("{refused}: {output}"),
    }
}

pub fn unclean(rollback: Option<&RollbackReport>) -> String {
    let units = rollback.map_or(&[][..], |rollback| &rollback.failed_units);
    if units.is_empty() {
        "the rollback did not finish cleanly".to_string()
    } else {
        format!(
            "the rollback did not finish cleanly; failed units: {}",
            units.join(", ")
        )
    }
}

/// The checks of a trial that have not passed.
pub fn pending_checks(trial: &TrialReport) -> Vec<CheckReport> {
    pending(&trial.checks).cloned().collect()
}

/// The start of a store path's hash, enough to tell systems apart by eye.
pub fn short(system: &str) -> &str {
    system
        .strip_prefix("/nix/store/")
        .and_then(|name| name.get(..8))
        .unwrap_or(system)
}

/// The system the next boot starts: the staged one once its one-time entry is armed, else the
/// default.
pub fn next_boot(report: &Report) -> Option<&str> {
    report
        .boot
        .as_ref()
        .filter(|boot| boot.armed)
        .and_then(|boot| boot.staged.as_deref())
        .or(report.boot_default.as_deref())
}

/// What the host runs and boots next, as the old or the new system of its trial.
pub fn state(report: &Report) -> String {
    let trial = report.trial.as_ref();
    let name = |system: &str| match trial {
        Some(trial) if trial.old == system => "the old system".to_string(),
        Some(trial) if trial.new == system => "the new system".to_string(),
        Some(_) => format!("ANOTHER system ({})", short(system)),
        None => short(system).to_string(),
    };
    let runs = name(&report.running);
    match next_boot(report) {
        Some(next) if next == report.running => format!("runs {runs} and boots it next"),
        Some(next) => format!("runs {runs}, but boots {} next", name(next)),
        None => format!("runs {runs}; belay cannot tell what it boots next"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(running: &str, next: &str, phase: &str) -> Report {
        serde_json::from_str(&format!(
            r#"{{"protocol":1,"engine":"1","result":"ok","boot_id":"b","running":"{running}",
                "booted":"/old","boot_default":"{next}","trial":{{"id":"T","phase":"{phase}",
                "goal":"switch","confirm":"remote","old":"/old","new":"/new","seconds_left":161,
                "checks":[{{"name":"web","unit":"w","state":"passed"}},
                          {{"name":"api","unit":"a","state":"pending","message":" 503 "}}]}}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn a_phase_says_when_the_host_rolls_back() {
        let phase = |name| super::phase(report("/new", "/old", name).trial.as_ref().unwrap());
        assert_eq!(phase("checking"), "checking 1/2 · rolls back in 2m 41s");
        assert_eq!(
            phase("awaiting-confirm"),
            "waiting for confirm · rolls back in 2m 41s"
        );
        assert_eq!(phase("rolling-back"), "rolling back");
    }

    #[test]
    fn the_state_names_another_system_next() {
        assert_eq!(
            state(&report("/old", "/old", "rolled-back")),
            "runs the old system and boots it next"
        );
        assert_eq!(
            state(&report(
                "/old",
                "/nix/store/4k2mq0xvzzz-other",
                "rolled-back"
            )),
            "runs the old system, but boots ANOTHER system (4k2mq0xv) next"
        );
    }
}
