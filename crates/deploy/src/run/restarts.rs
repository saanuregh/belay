//! What a deploy does with a host it kept: the restart it owes, and its checks that do not decide.

use std::time::Instant;

use belay_protocol::Report;

use super::HostRun;
use crate::cli::{DeployOptions, Global};
use crate::drive::{Driven, words};
use crate::engine;
use crate::interrupt;
use crate::inventory::{Host, RestartWhen};
use crate::report::ending::Look;
use crate::report::{Outcome, RestartStep};
use crate::restart::{self, Answer, Plan, Restarted};
use crate::session::Session;
use crate::settle;
use crate::ui::errln;
use crate::ui::progress;

/// Whether the restarts of this run are asked for.
pub(super) struct Asking {
    when: Option<RestartWhen>,
    /// The operator said yes to every protected restart of this run.
    all: bool,
}

impl Asking {
    pub(super) fn new(options: &DeployOptions) -> Asking {
        Asking {
            when: options.restart,
            all: false,
        }
    }

    /// Whether later hosts may restart without a question.
    pub(super) fn all(&self) -> bool {
        self.all
    }

    fn when(&self, host: &Host) -> RestartWhen {
        self.when.unwrap_or(host.deploy.restart.when)
    }

    /// Whether [`restart::Answer::All`] could spare a question about this host.
    pub(super) fn may_spare(&self, host: &HostRun) -> bool {
        let config = &host.reached.host;
        host.settled.is_none()
            && self.when(config) == RestartWhen::Ask
            && config.deploy.restart.message.is_none()
    }

    fn agreed(&mut self, host: &Host, report: &Report, offer_all: bool) -> bool {
        if self.all && restart::needs_no_question(host, report) {
            let palette = progress::marks();
            let text = "restarting without asking, as you chose";
            let mark = palette.active_mark();
            let block = restart::block(palette, &mark, &host.name, text, report);
            errln!("\n{block}");
            return true;
        }
        match restart::ask(host, report, offer_all && !self.all) {
            Answer::Yes => true,
            Answer::No => false,
            Answer::All => {
                self.all = true;
                true
            }
        }
    }
}

/// Handles the restart a kept host owes, after its wave settled. `lost` is a host of the wave that did
/// not come back from its own; `offer_all` says that a later host may owe a restart too.
pub(super) fn restart_host(
    global: &Global,
    asking: &mut Asking,
    session: &Session,
    host: &mut HostRun,
    lost: Option<&str>,
    offer_all: bool,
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
    let decision = match restart::plan(asking.when(config), &report) {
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
        Plan::Ask if asking.agreed(config, &report, offer_all) => Some(Ok(())),
        Plan::Ask => Some(Err("not restarted now".to_string())),
        Plan::Restart => Some(Ok(())),
    };
    let owed = |settled: &mut Driven, why: &str| {
        let reasons = report
            .restart
            .as_ref()
            .map(restart::summary)
            .unwrap_or_default();
        let runs = match settled.trial {
            "staged" => "kept for the next boot, not running yet",
            "unchanged" => "it ran this system before",
            _ => "switched",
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
                    asking.all = false;
                    RestartStep::Owed
                }
                Restarted::NeedsHuman(after, why) => {
                    settled.outcome = Outcome::NeedsHuman;
                    settled.look = Some(match after {
                        Some(_) => Look::Status,
                        None => Look::Silent { timer: false },
                    });
                    settled.details.insert(0, why);
                    settled.details.extend(after.as_ref().map(words::state));
                    settled.report = after;
                    // What went wrong here may go wrong on the next host too.
                    asking.all = false;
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
pub(super) fn settle_host(
    asking: &mut Asking,
    session: &Session,
    host: &mut HostRun,
    since: Instant,
) {
    let restarted = host.restart == RestartStep::Done;
    let Some(settled) = host.settled.as_mut() else {
        return;
    };
    let runs_new = matches!(settled.outcome, Outcome::Done | Outcome::RestartOwed)
        && (settled.trial == "kept" || restarted);
    if runs_new && let Some(warning) = settle::wait(session, &host.reached.host, since, &host.job) {
        settled.details.push(warning);
        asking.all = false;
    }
}
