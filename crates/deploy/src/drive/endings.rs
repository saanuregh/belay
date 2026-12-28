//! How a trial ended, from the host's last report.

use belay_protocol::{CheckReport, RefusalReason, Report, RollbackCause, exit};

use super::{Driven, words};
use crate::engine::Answer;
use crate::report::Outcome;
use crate::report::ending::Look;
use crate::ssh;

/// The trial is confirmed. A confirm whose keep failed (the new system runs but is not the
/// boot default) needs a human, with the engine's message.
pub(super) fn kept(report: Report) -> Driven {
    let trial = report.trial.as_ref();
    if let Some(code) = trial
        .and_then(|trial| trial.confirm_exit)
        .filter(|code| *code != exit::OK)
    {
        return not_kept_cleanly(report, format!("the confirm ended with exit status {code}"));
    }
    let mut details: Vec<String> = trial
        .and_then(|trial| trial.message.clone())
        .into_iter()
        .collect();
    // What a check says although it passes is a warning.
    details.extend(
        trial
            .iter()
            .flat_map(|trial| &trial.checks)
            .filter_map(|check| {
                Some(format!(
                    "check {}: {}",
                    check.name,
                    check.message.as_deref()?.trim()
                ))
            }),
    );
    Driven::new(Outcome::Done, "kept", Some(report), details)
}

/// The new system waits for the next boot: kept by `--goal boot`, or by a trial whose
/// switch found that it takes effect only after a reboot. The engine reports the restart it
/// owes; the restart policy decides next.
pub(super) fn for_next_boot(report: Report) -> Driven {
    Driven::new(Outcome::Done, "staged", Some(report), Vec::new())
}

/// `not_passing` are the checks that had not passed in the last report that named any.
pub(super) fn rolled_back(
    report: Report,
    failure: Option<String>,
    not_passing: &[CheckReport],
) -> Driven {
    if let Some(refusal) = &report.refusal {
        if refusal.reason == RefusalReason::InitInterface {
            return for_next_boot(report);
        }
        let details = vec![words::refused(refusal), "nothing changed".to_string()];
        return Driven::new(Outcome::Refused, "refused", Some(report), details);
    }
    let trial = report.trial.as_ref();
    let rollback = trial.and_then(|trial| trial.rollback.as_ref());
    let cause = rollback.and_then(|back| back.cause);
    let from_here = failure.is_some();
    let mut causes: Vec<String> = failure.into_iter().collect();
    let mut checks = Vec::new();
    if cause == Some(RollbackCause::Request) {
        // Not by this belay, or the run would have ended as interrupted.
        causes.push(words::ASKED_FOR.to_string());
    } else {
        checks = match trial.map(words::pending_checks) {
            Some(now) if !now.is_empty() => now,
            _ => not_passing.to_vec(),
        };
        causes.extend(checks.iter().map(words::failed_check));
        // The engine's words, unless they only name the checks again, which these two never do.
        let says_more_than_checks = matches!(
            cause,
            Some(RollbackCause::TimeLimit | RollbackCause::WorkerDied)
        );
        causes.extend(
            trial
                .and_then(|trial| trial.message.clone())
                .filter(|said| {
                    says_more_than_checks || !checks.iter().any(|check| said.contains(&check.name))
                }),
        );
    }
    if causes.is_empty() {
        causes.push("the trial failed".to_string());
    }
    let look = match (checks.first(), trial) {
        (Some(check), _) => Look::Journal(check.unit.clone()),
        (None, Some(trial)) if !from_here => {
            Look::Journal(belay_protocol::units::trial_service(&trial.id))
        }
        _ => Look::Status,
    };
    let state = format!(
        "{}; data changed during the trial stays",
        words::state(&report)
    );
    if rollback.is_some_and(|rollback| rollback.clean) {
        causes.push(state);
        return Driven::new(Outcome::RolledBack, "rolled-back", Some(report), causes).look(look);
    }
    let mut details = vec![words::unclean(rollback)];
    details.push(format!("it was rolled back because: {}", causes.join("; ")));
    details.push(state);
    Driven::new(Outcome::NeedsHuman, "needs-human", Some(report), details).look(Look::Status)
}

/// `start --goal boot` ended without a clear answer. It runs no trial, so nothing would undo what it did.
pub(super) fn boot_in_doubt(start: &Answer) -> Driven {
    let (what, look) = if ssh::unreachable(&start.output) {
        (
            "the connection broke while the new system was kept for the next boot",
            Look::Silent { timer: false },
        )
    } else {
        (
            "the engine could not keep the new system for the next boot",
            Look::Status,
        )
    };
    let mut details = vec![format!("{what} ({})", start.why())];
    details.extend(start.report.as_ref().map(words::state));
    details.push("the host may already boot the new system next; no timer undoes this".to_string());
    Driven::new(
        Outcome::NeedsHuman,
        "needs-human",
        start.report.clone(),
        details,
    )
    .look(look)
}

/// The new system runs, but the host did not keep it as asked; `what` when the engine does not say.
pub(super) fn not_kept_cleanly(report: Report, what: String) -> Driven {
    let why = report
        .trial
        .as_ref()
        .and_then(|trial| trial.message.clone())
        .unwrap_or(what);
    let details = vec![
        why,
        format!("{}; no timer undoes this", words::state(&report)),
    ];
    Driven::new(Outcome::NeedsHuman, "needs-human", Some(report), details).look(Look::Status)
}

/// The host answers, but not about the trial, for example because it restarted.
pub(super) fn gone(id: &str, report: Report) -> Driven {
    let details = vec![
        format!("trial {id} is gone from the host"),
        words::state(&report),
    ];
    Driven::new(Outcome::NeedsHuman, "needs-human", Some(report), details).look(Look::Status)
}
