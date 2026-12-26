//! What a deploy does with a host it kept: the restart it owes, and its checks that do not decide.

use std::time::Instant;

use super::HostRun;
use crate::cli::{DeployOptions, Global};
use crate::drive::{Driven, words};
use crate::engine;
use crate::interrupt;
use crate::report::ending::Look;
use crate::report::{Outcome, RestartStep};
use crate::restart::{self, Plan, Restarted};
use crate::session::Session;
use crate::settle;

/// Handles the restart a kept host owes, after its wave settled. `lost` is a host of the wave that did
/// not come back from its own.
pub(super) fn restart_host(
    global: &Global,
    options: &DeployOptions,
    session: &Session,
    host: &mut HostRun,
    lost: Option<&str>,
) {
    let Some(settled) = host.settled.as_mut() else {
        return;
    };
    let Some(report) = settled.report.clone() else {
        return;
    };
    if settled.outcome != Outcome::Done {
        return;
    }
    let config = &host.reached.host;
    let when = options.restart.unwrap_or(config.deploy.restart.when);
    let decision = match restart::plan(when, &report) {
        Plan::NotNeeded => None,
        Plan::Owed(why) => Some(Err(why)),
        Plan::Ask | Plan::Restart if interrupt::interrupted() => {
            Some(Err("interrupted".to_string()))
        }
        Plan::Ask | Plan::Restart if let Some(lost) = lost => {
            Some(Err(format!("{lost} did not come back from its restart")))
        }
        Plan::Ask if global.non_interactive => {
            Some(Err("not asked with --non-interactive".to_string()))
        }
        Plan::Ask if restart::ask(config, &report) => Some(Ok(())),
        Plan::Ask => Some(Err("not restarted now".to_string())),
        Plan::Restart => Some(Ok(())),
    };
    let staged = settled.trial == "staged";
    let owed = |settled: &mut Driven, why: &str| {
        let reasons = report
            .restart
            .as_ref()
            .map(restart::why)
            .unwrap_or_default();
        let runs = if staged {
            "kept for the next boot, not running yet"
        } else {
            "switched"
        };
        settled.outcome = Outcome::RestartOwed;
        settled.details.insert(
            0,
            format!(
                "{runs}; {reasons}; {}",
                restart::protection_words(report.boot.as_ref())
            ),
        );
        settled.details.push(why.to_string());
    };
    host.restart = match decision {
        None => RestartStep::None,
        Some(Err(why)) => {
            owed(settled, &why);
            RestartStep::Owed
        }
        Some(Ok(())) => {
            let system = host.new.as_deref().unwrap_or(engine::CURRENT);
            match restart::restart(session, config, system, &report, &host.job) {
                Restarted::Done(after) => {
                    settled.report = Some(after);
                    RestartStep::Done
                }
                Restarted::Refused(why) => {
                    owed(settled, &why);
                    RestartStep::Owed
                }
                Restarted::NeedsHuman(after, why) => {
                    settled.outcome = Outcome::NeedsHuman;
                    settled.look = Some(match after {
                        Some(_) => Look::Status,
                        None => Look::Silent { timer: false },
                    });
                    settled.details.insert(0, why);
                    settled.details.push(match &after {
                        Some(report) => {
                            format!("{}; no timer undoes this", words::state(report))
                        }
                        None => "it was switched and kept before, so no timer undoes this".into(),
                    });
                    settled.report = after;
                    RestartStep::Failed
                }
                Restarted::Interrupted(why) => {
                    settled.outcome = Outcome::Interrupted;
                    settled.report = None;
                    settled.look = Some(Look::Status);
                    settled
                        .details
                        .insert(0, format!("the new system was kept; {why}"));
                    RestartStep::Interrupted
                }
            }
        }
    };
}

/// Waits for the checks that do not decide, on a host where this run activated or booted the new
/// system.
pub(super) fn settle_host(session: &Session, host: &mut HostRun, since: Instant) {
    let restarted = host.restart == RestartStep::Done;
    let Some(settled) = host.settled.as_mut() else {
        return;
    };
    let runs_new = matches!(settled.outcome, Outcome::Done | Outcome::RestartOwed)
        && (settled.trial == "kept" || restarted);
    if runs_new && let Some(warning) = settle::wait(session, &host.reached.host, since, &host.job) {
        settled.details.push(warning);
    }
}
