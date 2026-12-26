//! `belay confirm`, `rollback` and `restart`: one engine command per host, for hosts outside a
//! deploy, such as a trial whose deployer went away or a restart left owed.

mod restart;

use belay_protocol::{Phase, Report, exit};

use crate::cli::Global;
use crate::drive::{Trial, rollback_at, runs_and_boots};
use crate::engine;
use crate::error::{Error, Result};
use crate::inventory::{self, Host, Selection, Selector};
use crate::reach::{self, Probe};
use crate::report::{Outcome, word};
use crate::root;
use crate::setup::OnDemand;
use crate::ssh::{Connection, Target};
use crate::ui::progress::{HostJob, SessionGuard};
use crate::ui::{self, Palette};

pub use restart::restart;

/// The selected hosts in wave order.
fn selected(global: &Global, selection: &Selection) -> Result<Vec<Host>> {
    Ok(inventory::in_wave_order(inventory::selected(
        &global.source,
        selection,
    )?))
}

fn one(global: &Global, name: &str) -> Result<Host> {
    let selection = Selection {
        selectors: vec![Selector::Name(name.to_string())],
        all: false,
    };
    Ok(selected(global, &selection)?.remove(0))
}

/// Reaches `host`, at `address` when given, and requires its engine.
fn contact(host: &Host, address: Option<&str>) -> Result<((Target, Probe), Report)> {
    let contacted = reach::contact(host, address)?;
    let report = engine_of(host, &contacted.1)?;
    Ok((contacted, report))
}

/// The engine's report of a host that answered.
pub fn engine_of(host: &Host, probe: &Probe) -> Result<Report> {
    probe
        .engine
        .as_ref()
        .map(|(_, report)| report.clone())
        .ok_or_else(|| {
            Error::refused(format!(
                "{} is not on belay yet: its running system has no engine",
                host.name
            ))
        })
}

/// The engine that owns the host's newest trial, or the running system's.
fn owner(report: &Report) -> &str {
    report
        .trial
        .as_ref()
        .map_or(engine::CURRENT, |trial| trial.new.as_str())
}

/// `belay confirm HOST`: confirms the trial that awaits its confirm, after the same fresh login
/// and outside-in checks a deploy runs. A failing check refuses (exit 3); the timer still
/// decides.
pub fn confirm(global: &Global, name: &str, address: Option<&str>) -> Result<i32> {
    let host = one(global, name)?;
    let (contacted, report) = contact(&host, address)?;
    let trial = report
        .trial
        .as_ref()
        .filter(|trial| !matches!(trial.phase, Phase::Confirmed | Phase::RolledBack));
    let Some(trial) = trial else {
        return Err(Error::refused(format!("{name} has no trial to confirm")));
    };
    if trial.phase != Phase::AwaitingConfirm {
        return Err(Error::refused(format!(
            "trial {} on {name} is {}, not awaiting its confirm; try again once it is",
            trial.id,
            word(&trial.phase)
        )));
    }
    let (id, new) = (trial.id.clone(), trial.new.clone());
    let deadline = rollback_at(trial.seconds_left);
    // The outside-in checks and the confirm's fresh login use the address that answered.
    let address = contacted.0.address.clone();
    let on_demand = OnDemand::new(&global.source);
    let runs_checks = !host.deploy.checks.is_empty();
    let (session, setup) =
        root::session(global, &on_demand, runs_checks, &[(name, &contacted)], 1)?;
    let mut progress_session = SessionGuard::start(global.color, global.json);
    let job = HostJob::standalone(name, "running outside-in proofs…");
    let driver = Trial {
        session: &session,
        programs: &setup.programs,
        host: &host,
        address: &address,
        new: &new,
        progress: &job,
    };
    let driven = driver.try_confirm(&id, deadline);
    job.hide();
    progress_session.finish();
    let driven = driven.map_err(|why| Error::refused(format!("{name}: not confirmed: {why}")))?;
    if global.json {
        ui::println_out(
            &serde_json::json!({
                "type": "confirm",
                "host": name,
                "outcome": driven.outcome,
                "trial": driven.trial,
                "message": driven.message,
                "report": driven.report,
            })
            .to_string(),
        );
    } else {
        let palette = Palette::stdout(global.color);
        let where_ = driven
            .report
            .as_ref()
            .map(runs_and_boots)
            .unwrap_or_default();
        let message = driven
            .message
            .as_deref()
            .map_or_else(String::new, |message| format!("; {message}"));
        if palette.styled {
            let (mark, status) = match driven.outcome {
                Outcome::Done => (palette.check_mark(), palette.ok(driven.trial)),
                Outcome::RolledBack | Outcome::NeedsHuman => {
                    (palette.cross_mark(), palette.err(driven.trial))
                }
                _ => (palette.warn_mark(), palette.warn(driven.trial)),
            };
            ui::println_out(&format!(
                "{mark} {}: {status}: {where_}{message}",
                palette.bold(name)
            ));
        } else {
            ui::println_out(&format!("{name}: {}: {where_}{message}", driven.trial));
        }
    }
    Ok(match driven.outcome {
        Outcome::Done => exit::OK,
        Outcome::RolledBack => exit::FAILED,
        Outcome::Refused => exit::REFUSED,
        _ => exit::NEEDS_HUMAN,
    })
}

/// `belay rollback HOST`: rolls back the host's trial unless it is decided. Exit 0 once the
/// host is cleanly back.
pub fn rollback(global: &Global, name: &str) -> Result<i32> {
    let host = one(global, name)?;
    let on_demand = OnDemand::new(&global.source);
    let (contacted, report) = contact(&host, None)?;
    let (session, _) = root::session(global, &on_demand, false, &[(name, &contacted)], 1)?;
    let answer = engine::call(
        &session,
        name,
        Connection::Fresh,
        owner(&report),
        &["rollback"],
        true,
    )?;
    let Some(report) = answer.report.as_ref() else {
        return Err(Error::new(
            exit::NEEDS_HUMAN,
            format!(
                "{name}: the rollback gave no report ({}); see `belay status {name}`",
                answer.why()
            ),
        ));
    };
    let clean = report
        .trial
        .as_ref()
        .and_then(|trial| trial.rollback.as_ref())
        .is_some_and(|rollback| rollback.clean);
    let palette = Palette::stdout(global.color);
    match answer.code() {
        Some(exit::FAILED) if clean => {
            if global.json {
                ui::println_out(
                    &serde_json::json!({
                        "type": "rollback",
                        "host": name,
                        "clean": true,
                        "report": report,
                    })
                    .to_string(),
                );
            } else if palette.styled {
                ui::println_out(&format!(
                    "{} {}: {}: {}",
                    palette.check_mark(),
                    palette.bold(name),
                    palette.ok("rolled back"),
                    runs_and_boots(report)
                ));
            } else {
                ui::println_out(&format!("{name}: rolled back: {}", runs_and_boots(report)));
            }
            Ok(exit::OK)
        }
        Some(exit::REFUSED) => Err(Error::refused(format!(
            "{name}: the engine refused the rollback ({})",
            answer.why()
        ))),
        _ => {
            if global.json {
                ui::println_out(
                    &serde_json::json!({
                        "type": "rollback",
                        "host": name,
                        "clean": false,
                        "report": report,
                    })
                    .to_string(),
                );
            } else if palette.styled {
                ui::println_out(&format!(
                    "{} {}: {}: {}; see `belay status {name}`",
                    palette.cross_mark(),
                    palette.bold(name),
                    palette.err("the rollback did not finish cleanly"),
                    runs_and_boots(report)
                ));
            } else {
                ui::println_out(&format!(
                    "{name}: the rollback did not finish cleanly: {}; see `belay status {name}`",
                    runs_and_boots(report)
                ));
            }
            Ok(exit::NEEDS_HUMAN)
        }
    }
}
