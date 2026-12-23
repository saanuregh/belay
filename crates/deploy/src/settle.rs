//! The wait for a host's checks that do not decide (`belay.checks.<name>.required = false`), once the
//! new system is kept or restarted into. It ends when every check passes or `bootCheck.timeout`
//! is over; what does not pass by then is a warning.

use std::time::{Duration, Instant};

use belay_protocol::CheckStatus;

use crate::drive::not_passing;
use crate::engine;
use crate::interrupt;
use crate::inventory::Host;
use crate::session::Session;
use crate::ssh::Connection;
use crate::ui::{ColorMode, LiveLine};

/// How often the checks run: each round starts their units on the host.
const ROUND: Duration = Duration::from_secs(5);

/// Runs the host's checks until all pass, for up to `bootCheck.timeout` from `since`. Returns the
/// warning about those that do not; `None` when all pass, when the host has no check to wait for,
/// or when its engine does not report them.
pub fn wait(session: &Session, host: &Host, since: Instant, color: ColorMode) -> Option<String> {
    if !host.optional_checks || interrupt::interrupted() {
        return None;
    }
    let timeout = host.boot_check_timeout;
    let mut shown = None;
    let mut live = LiveLine::new(color);
    loop {
        let Some(Failing { checks, why }) = round(session, host) else {
            live.clear();
            return None;
        };
        if since.elapsed() >= Duration::from_secs(timeout) {
            live.clear();
            return Some(format!("not passing after {timeout} s: {why}"));
        }
        // What a check says may change every round, so only another set of checks is shown again.
        if shown.as_ref() != Some(&checks) {
            live.clear();
            eprintln!(
                "belay: {}: waiting up to {timeout} s for its checks: {why}",
                host.name
            );
            shown = Some(checks);
        }
        live.update(&format!(
            "{}: waiting for checks ({}s / {timeout}s): {why}",
            host.name,
            since.elapsed().as_secs()
        ));
        if !interrupt::sleep(ROUND) {
            live.clear();
            return Some(format!("interrupted while waiting for its checks: {why}"));
        }
    }
}

/// A round in which not every check passed.
struct Failing {
    /// The names of the checks; empty when they could not run.
    checks: Vec<String>,
    /// What they said, or why they could not run.
    why: String,
}

/// One round on the host. `None` when every check passed, or when its engine is older than the
/// report's `checks`.
fn round(session: &Session, host: &Host) -> Option<Failing> {
    let not_run = |why: String| {
        Some(Failing {
            checks: Vec::new(),
            why,
        })
    };
    let answer = match engine::call(
        session,
        &host.name,
        Connection::Fresh,
        engine::CURRENT,
        &["check"],
        true,
    ) {
        Ok(answer) => answer,
        Err(error) => return not_run(error.to_string()),
    };
    let Some(report) = &answer.report else {
        return not_run(format!("they could not run ({})", answer.why()));
    };
    // Busy: the boot check, or a hook of the trial, still runs.
    if let Some(refusal) = &report.refusal {
        return not_run(format!("they cannot run yet ({})", refusal.output.trim()));
    }
    let checks = report.checks.as_deref().unwrap_or_default();
    let why = not_passing(checks);
    (!why.is_empty()).then(|| Failing {
        checks: checks
            .iter()
            .filter(|check| check.state != CheckStatus::Passed)
            .map(|check| check.name.clone())
            .collect(),
        why: why.join("; "),
    })
}
