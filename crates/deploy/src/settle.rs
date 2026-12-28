//! The wait for a host's checks that do not decide (`belay.checks.<name>.required = false`), once the
//! new system is kept or restarted into. It ends when every check passes or `bootCheck.timeout`
//! is over; what does not pass by then is a warning.

use std::time::{Duration, Instant};

use belay_protocol::{CheckReport, CheckStatus};

use crate::drive::words::not_passing;
use crate::engine;
use crate::interrupt;
use crate::inventory::Host;
use crate::session::Session;
use crate::ssh::Connection;
use crate::ui::progress::{self, HostJob};
use crate::ui::{self, errln, format_limit, format_seconds, notice};

/// How often the checks run: each round starts their units on the host.
const ROUND: Duration = Duration::from_secs(5);

/// Runs the host's checks until all pass, for up to `bootCheck.timeout` from `since`. Returns the
/// warning about those that do not; `None` when all pass, when the host has no check to wait for,
/// or when its engine does not report them.
pub fn wait(session: &Session, host: &Host, since: Instant, job: &HostJob) -> Option<String> {
    if !host.optional_checks || interrupt::interrupted() {
        return None;
    }
    let timeout = host.boot_check_timeout;
    let mut shown = None;
    loop {
        let Failing { checks, says, why } = match round(session, host) {
            Round::Failing(failing) => failing,
            Round::Passed => {
                if shown.is_some() {
                    say_passed(&host.name, since.elapsed());
                }
                return None;
            }
            Round::NotReported => return None,
        };
        if since.elapsed() >= Duration::from_secs(timeout) {
            return Some(format!(
                "not passing after {}: {why}",
                format_limit(timeout)
            ));
        }
        // What a check says may change every round, so only another set of checks is shown again.
        if shown.as_ref() != Some(&checks) {
            say_waiting(&host.name, timeout, &says, &why);
            shown = Some(checks);
        }
        job.message(&row(&says, &why, since.elapsed().as_secs(), timeout));
        if !interrupt::sleep(ROUND) {
            return Some(format!("interrupted while waiting for its checks: {why}"));
        }
    }
}

/// The host's live row. What the checks said stands above it.
fn row(says: &[(String, String)], why: &str, seconds: u64, timeout: u64) -> String {
    let time = format!("{} of {}", format_seconds(seconds), format_limit(timeout));
    if says.is_empty() {
        return format!("waiting for its checks · {time} · {why}");
    }
    let names: Vec<&str> = says.iter().map(|(name, _)| name.as_str()).collect();
    let count = ui::counted(says.len(), "check");
    format!("waiting for {count} · {time} · {}", names.join(", "))
}

fn say_waiting(host: &str, timeout: u64, says: &[(String, String)], why: &str) {
    let palette = progress::marks();
    if !palette.styled {
        notice!(
            Info,
            Some(host),
            "waiting up to {} for its checks: {why}",
            format_limit(timeout)
        );
        return;
    }
    let limit = format_limit(timeout);
    let text = if says.is_empty() {
        format!("waiting up to {limit} for its checks: {why}")
    } else {
        format!(
            "waiting up to {limit} for {}",
            ui::counted(says.len(), "check")
        )
    };
    errln!(
        "\n{}",
        ui::block(palette, &palette.active_mark(), host, &text, says)
    );
}

fn say_passed(host: &str, after: Duration) {
    let palette = progress::marks();
    let after = format_seconds(after.as_secs());
    if palette.styled {
        let text = format!("all checks pass · {after}");
        errln!(
            "{}",
            ui::block(palette, &palette.check_mark(), host, &text, &[])
        );
    } else {
        notice!(Info, Some(host), "all checks pass after {after}");
    }
}

/// What a check said, without the name of the unit that stands beside it.
fn said(check: &CheckReport) -> String {
    let message = check.message.as_deref().unwrap_or_default().trim();
    let unit = format!("belay-check-{}.service ended with ", check.name);
    message
        .strip_prefix(&unit)
        .and_then(|rest| rest.split_once(": "))
        .map_or(message, |(_, why)| why)
        .to_string()
}

enum Round {
    Passed,
    Failing(Failing),
    /// The engine is older than the report's `checks`.
    NotReported,
}

/// A round in which not every check passed.
struct Failing {
    /// The names of the checks; empty when they could not run.
    checks: Vec<String>,
    /// Each of them with what it said, for a terminal.
    says: Vec<(String, String)>,
    /// What they said, or why they could not run.
    why: String,
}

/// One round on the host.
fn round(session: &Session, host: &Host) -> Round {
    let not_run = |why: String| {
        Round::Failing(Failing {
            checks: Vec::new(),
            says: Vec::new(),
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
    let Some(checks) = report.checks.as_deref() else {
        return Round::NotReported;
    };
    let why = not_passing(checks);
    let failing = || {
        checks
            .iter()
            .filter(|check| check.state != CheckStatus::Passed)
    };
    if why.is_empty() {
        return Round::Passed;
    }
    Round::Failing(Failing {
        checks: failing().map(|check| check.name.clone()).collect(),
        says: failing()
            .map(|check| (check.name.clone(), said(check)))
            .collect(),
        why: why.join("; "),
    })
}
