//! `belay confirm`, `rollback` and `restart`: one engine command per host, for hosts outside a
//! deploy, such as a trial whose deployer went away or a restart left owed.

use std::time::Instant;

use belay_protocol::{Phase, Report, exit};

use crate::cli::Global;
use crate::drive::{Trial, runs_and_boots};
use crate::engine;
use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::{self, Host, Selection, Selector};
use crate::reach;
use crate::report::{Outcome, word};
use crate::restart::{self, Restarted};
use crate::session::Session;
use crate::settle;
use crate::setup::{OnDemand, Setup};
use crate::ssh::{Connection, Target};
use crate::sudo::{self, Login};
use crate::terminal;
use crate::ui::progress::{HostJob, SessionGuard};
use crate::ui::{self, Palette};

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

/// A host reached over a fresh connection, with its engine's report and root on it.
struct Reached<'a> {
    session: Session,
    report: Report,
    setup: &'a Setup,
}

/// Reaches `host`, at `address` when given, and requires its engine.
fn contact(host: &Host, address: Option<&str>) -> Result<(Target, u32, Report)> {
    let (target, probe) = reach::contact(host, address)?;
    let Some((_, report)) = probe.engine else {
        return Err(Error::refused(format!(
            "{} is not on belay yet: its running system has no engine",
            host.name
        )));
    };
    Ok((target, probe.uid, report))
}

/// Settles root on a contacted host. The settings are loaded only for a login that needs sudo, or
/// when the command `runs_programs` of the operator's.
fn with_root<'a>(
    global: &Global,
    on_demand: &'a OnDemand,
    runs_programs: bool,
    host: &Host,
    (target, uid, report): (Target, u32, Report),
) -> Result<Reached<'a>> {
    let session = Session::default();
    let login = Login {
        name: &host.name,
        target: &target,
        root: uid == 0,
    };
    let setup = on_demand.get(runs_programs || !login.root)?;
    let credentials = sudo::collect(
        &[login],
        setup.settings.sudo.password_command.as_deref(),
        &setup.programs,
        !global.non_interactive,
    )?;
    session.reached(&host.name, target);
    session.set_credentials(credentials);
    Ok(Reached {
        session,
        report,
        setup,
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
    let contacted = contact(&host, address)?;
    let trial = contacted
        .2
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
    // The outside-in checks and the confirm's fresh login use the address that answered.
    let address = contacted.0.address.clone();
    let on_demand = OnDemand::new(&global.source);
    let runs_checks = !host.deploy.checks.is_empty();
    let reached = with_root(global, &on_demand, runs_checks, &host, contacted)?;
    let mut progress_session = SessionGuard::start(global.color, global.json);
    let job = HostJob::standalone(name, "running outside-in proofs…");
    let driver = Trial {
        session: &reached.session,
        programs: &reached.setup.programs,
        host: &host,
        address: &address,
        new: &new,
        progress: &job,
    };
    let driven = driver.try_confirm(&id);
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
    let reached = with_root(global, &on_demand, false, &host, contact(&host, None)?)?;
    let answer = engine::call(
        &reached.session,
        name,
        Connection::Fresh,
        owner(&reached.report),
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

/// `belay restart`: restarts each selected host that owes a restart, one at a time, and waits
/// for its new boot, its boot check and the checks that do not decide. An unprotected restart is
/// announced, not refused: the operator asked for it.
pub fn restart(global: &Global, selection: &Selection, pick: bool) -> Result<i32> {
    if pick && (global.non_interactive || !terminal::present()) {
        return Err(Error::refused(
            "`--pick` needs an interactive terminal; pass host selectors instead",
        ));
    }
    let palette = Palette::stdout(global.color);
    let mut codes = Vec::new();
    let on_demand = OnDemand::new(&global.source);
    let hosts = if pick {
        let all = inventory::all_deployable(&global.source)?;
        terminal::pick_hosts(
            &all,
            "Select hosts to restart",
            Palette::stderr(global.color),
        )?
    } else {
        selected(global, selection)?
    };
    for host in hosts {
        interrupt::check()?;
        let name = &host.name;
        let reached = with_root(global, &on_demand, false, &host, contact(&host, None)?)?;
        let Some(owed) = engine::restart_owed(&reached.report) else {
            if global.json {
                ui::println_out(
                    &serde_json::json!({
                        "type": "restart",
                        "host": name,
                        "status": "not-needed",
                        "report": reached.report,
                    })
                    .to_string(),
                );
            } else if palette.styled {
                ui::println_out(&format!(
                    "{} {}: {}",
                    palette.check_mark(),
                    palette.bold(name),
                    palette.dim("no restart needed")
                ));
            } else {
                ui::println_out(&format!("{name}: no restart needed"));
            }
            continue;
        };
        eprintln!("belay: {name}: restart needed: {}", restart::why(owed));
        if let Some(why) = restart::unprotected(reached.report.boot.as_ref()) {
            eprintln!("belay: {name}: warning: {why}");
        }
        let mut progress_session = SessionGuard::start(global.color, global.json);
        let job = HostJob::standalone(name, "restarting…");
        let code = match restart::restart(
            &reached.session,
            &host,
            engine::CURRENT,
            &reached.report,
            &job,
        ) {
            Restarted::Done(report) => {
                let warning = settle::wait(&reached.session, &host, Instant::now(), &job);
                job.hide();
                progress_session.finish();
                if global.json {
                    ui::println_out(
                        &serde_json::json!({
                            "type": "restart",
                            "host": name,
                            "status": "done",
                            "warning": warning,
                            "report": report,
                        })
                        .to_string(),
                    );
                } else {
                    let note = warning
                        .as_deref()
                        .map_or_else(String::new, |warning| format!("; {warning}"));
                    if palette.styled {
                        ui::println_out(&format!(
                            "{} {}: {}: {}{note}",
                            palette.check_mark(),
                            palette.bold(name),
                            palette.ok("restart done"),
                            runs_and_boots(&report)
                        ));
                    } else {
                        ui::println_out(&format!(
                            "{name}: restart done: {}{note}",
                            runs_and_boots(&report)
                        ));
                    }
                }
                exit::OK
            }
            Restarted::Refused(why) => {
                job.hide();
                progress_session.finish();
                if global.json {
                    ui::println_out(
                        &serde_json::json!({
                            "type": "restart",
                            "host": name,
                            "status": "refused",
                            "message": why,
                        })
                        .to_string(),
                    );
                } else if palette.styled {
                    ui::println_out(&format!(
                        "{} {}: {}; the restart is still needed",
                        palette.warn_mark(),
                        palette.bold(name),
                        palette.warn(&why)
                    ));
                } else {
                    ui::println_out(&format!("{name}: {why}; the restart is still needed"));
                }
                exit::REFUSED
            }
            Restarted::NeedsHuman(report, why) => {
                job.hide();
                progress_session.finish();
                if global.json {
                    ui::println_out(
                        &serde_json::json!({
                            "type": "restart",
                            "host": name,
                            "status": "needs-human",
                            "message": why,
                            "report": report,
                        })
                        .to_string(),
                    );
                } else if palette.styled {
                    ui::println_out(&format!(
                        "{} {}: {}; see `belay status {name}`",
                        palette.cross_mark(),
                        palette.bold(name),
                        palette.err(&why)
                    ));
                } else {
                    ui::println_out(&format!("{name}: {why}; see `belay status {name}`"));
                }
                exit::NEEDS_HUMAN
            }
            Restarted::Interrupted(why) => {
                job.hide();
                progress_session.finish();
                if global.json {
                    ui::println_out(
                        &serde_json::json!({
                            "type": "restart",
                            "host": name,
                            "status": "interrupted",
                            "message": why,
                        })
                        .to_string(),
                    );
                } else if palette.styled {
                    ui::println_out(&format!(
                        "{} {}: {}; see `belay status {name}`",
                        palette.warn_mark(),
                        palette.bold(name),
                        palette.warn(&why)
                    ));
                } else {
                    ui::println_out(&format!("{name}: {why}; see `belay status {name}`"));
                }
                exit::INTERRUPTED
            }
        };
        codes.push(code);
    }
    Ok([exit::INTERRUPTED, exit::NEEDS_HUMAN, exit::REFUSED]
        .into_iter()
        .find(|code| codes.contains(code))
        .unwrap_or(exit::OK))
}
