//! What a deploy does with a host it kept: the restart it owes, and its checks that do not decide.

use std::time::Instant;

use super::HostRun;
use crate::cli::{DeployOptions, Global};
use crate::drive::Driven;
use crate::engine;
use crate::interrupt;
use crate::report::{Outcome, RestartStep};
use crate::restart::{self, Plan, Restarted};
use crate::session::Session;
use crate::settle;
use crate::ui::Palette;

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
        Plan::Ask if restart::ask(config, &report, Palette::stderr(global.color)) => Some(Ok(())),
        Plan::Ask => Some(Err("not restarted now".to_string())),
        Plan::Restart => Some(Ok(())),
    };
    let owed = |settled: &mut Driven, why: &str| {
        let reasons = report
            .restart
            .as_ref()
            .map(restart::why)
            .unwrap_or_default();
        settled.outcome = Outcome::RestartOwed;
        add_message(
            settled,
            &format!(
                "restart needed ({reasons}): {why}; restart with `belay restart {}`",
                config.name
            ),
        );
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
                    settled.report = after;
                    add_message(
                        settled,
                        &format!("{why}; see `belay status {}`", config.name),
                    );
                    RestartStep::Failed
                }
                Restarted::Interrupted(why) => {
                    settled.outcome = Outcome::Interrupted;
                    settled.report = None;
                    add_message(
                        settled,
                        &format!("{why}; see `belay status {}`", config.name),
                    );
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
        add_message(settled, &warning);
    }
}

fn add_message(settled: &mut Driven, text: &str) {
    settled.message = Some(match settled.message.take() {
        Some(message) => format!("{message}; {text}"),
        None => text.to_string(),
    });
}
