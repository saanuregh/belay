//! `belay confirm`, `rollback` and `restart`: one engine command per host, for hosts outside a
//! deploy, such as a trial whose deployer went away or a restart left owed.

mod restart;

use std::cell::Cell;

use belay_protocol::{Phase, Report, exit};

use crate::cli::Global;
use crate::drive::{Trial, rollback_at, words};
use crate::engine;
use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::{self, Host, Selection, Selector};
use crate::left::{self, Standing};
use crate::reach::{self, Contacts, Probe};
use crate::report::Outcome;
use crate::report::next::Typed;
use crate::root;
use crate::setup::OnDemand;
use crate::ssh::{Connection, Target};
use crate::ui::progress::HostJob;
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

/// A host that answered and has an engine.
struct Contacted {
    /// Where and what answered.
    found: (Target, Probe),
    report: Report,
    /// Whether its login asked something, and so may ask again.
    asks: bool,
}

/// Reaches `host`, at `address` when given, and requires its engine.
fn contact(host: &Host, address: Option<&str>) -> Result<Contacted> {
    let addresses = address
        .map(|address| (host.name.clone(), address.to_string()))
        .into_iter()
        .collect();
    let Contacts { mut found, at_once } =
        reach::contact_all(std::slice::from_ref(host), &addresses);
    interrupt::check()?;
    let found = found.remove(0)?;
    let report = engine_of(host, &found.1)?;
    Ok(Contacted {
        found,
        report,
        asks: at_once == 1,
    })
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
    let Contacted {
        found: contacted,
        report,
        asks,
    } = contact(&host, address)?;
    let Some(trial) = engine::open_trial(&report) else {
        return Err(Error::refused(format!("{name} has no trial to confirm")));
    };
    if trial.phase != Phase::AwaitingConfirm {
        return Err(Error::refused(format!(
            "trial {} on {name} is not ready to confirm yet: {}",
            trial.id,
            words::phase(trial)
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
    let job = HostJob::alone(name, "confirming", !asks);
    let driver = Trial {
        session: &session,
        programs: &setup.programs,
        host: &host,
        address: &address,
        new: &new,
        progress: &job,
        confirm_sent: Cell::new(false),
    };
    let driven = driver.confirm_once(&id, deadline);
    job.hide();
    let driven = driven.map_err(|why| Error::refused(format!("{name}: not confirmed: {why}")))?;
    if global.json {
        ui::println_out(
            &serde_json::json!({
                "type": "confirm",
                "host": name,
                "outcome": driven.outcome,
                "trial": driven.trial,
                "message": (!driven.details.is_empty()).then(|| driven.details.join("; ")),
                "report": driven.report,
            })
            .to_string(),
        );
    } else {
        let palette = Palette::stdout(global.color);
        let (mark, what) = match driven.outcome {
            Outcome::Done => (palette.check_mark(), "kept"),
            Outcome::RolledBack => (palette.cross_mark(), "rolled back"),
            _ => (palette.cross_mark(), "needs a human"),
        };
        let mut parts = vec![what.to_string()];
        if driven.outcome == Outcome::Done {
            parts.extend(driven.report.as_ref().map(words::state));
        }
        parts.extend(driven.details);
        ui::println_out(&ui::host_line(palette, &mark, name, &parts.join("; ")));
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
    let Contacted {
        found: contacted,
        report,
        ..
    } = contact(&host, None)?;
    let (session, _) = root::session(global, &on_demand, false, &[(name, &contacted)], 1)?;
    if let Some(trial) = engine::open_trial(&report) {
        left::set(name, Standing::told_to_roll_back(trial));
    }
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
                "{name}: the rollback gave no report ({}); look: {}",
                answer.why(),
                Typed::now().status(&[name])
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
            } else {
                let text = format!("rolled back; {}", words::state(report));
                let mark = palette.check_mark();
                ui::println_out(&ui::host_line(palette, &mark, name, &text));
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
            } else {
                let rollback = report.trial.as_ref();
                let text = format!(
                    "needs a human; {}; {}; look: {}",
                    words::unclean(rollback.and_then(|trial| trial.rollback.as_ref())),
                    words::state(report),
                    Typed::now().status(&[name])
                );
                let mark = palette.cross_mark();
                ui::println_out(&ui::host_line(palette, &mark, name, &text));
            }
            Ok(exit::NEEDS_HUMAN)
        }
    }
}
