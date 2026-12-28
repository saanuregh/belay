//! Deciding a trial on request: `confirm` (and the confirm unit it runs) and `rollback`.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use belay_host::Error;
use belay_host::boot;
use belay_host::config::BelayConfig;
use belay_host::outcome::{self, ConfirmRecord};
use belay_host::state::TrialState;
use belay_protocol::{DecisionLink, Goal, Phase, Report, RollbackCause, exit, units};

use crate::trial::TrialDir;
use crate::{Failure, report, worker};
use crate::{loader, systemd};

/// How long `confirm` waits for the worker to see the decision and end.
const WORKER_GRACE: Duration = Duration::from_secs(15);

/// `belay-host confirm-unit ID`, run as `belay-confirm-<id>.service`. Exit 0 kept, 1 the rollback
/// already ran, 4 kept running but not made the boot default, 75 not healthy yet.
pub fn confirm_unit(id: &str) -> Result<i32, Error> {
    let dir = TrialDir::new(id);
    let state = dir.state()?;
    if dir.decision()?.is_none()
        && !matches!(state.phase, Phase::AwaitingConfirm | Phase::Confirming)
    {
        eprintln!(
            "belay-host: trial {id} is not healthy yet ({})",
            crate::name(&state.phase)
        );
        return Ok(exit::PENDING);
    }
    // A rollback that could not create the decision link, because /run was full, ran without it.
    let rollback = systemd::show(&units::rollback_service(id), &["SubState"])?;
    let state_of = rollback.get("SubState").map_or("", String::as_str);
    if !matches!(state_of, "dead" | "condition") {
        eprintln!(
            "belay-host: trial {id} is being rolled back or was ({state_of}); not confirming"
        );
        return Ok(exit::FAILED);
    }
    match dir.claim(DecisionLink::Confirmed)? {
        None | Some(DecisionLink::Confirmed) => {}
        Some(held) => {
            eprintln!(
                "belay-host: trial {id} is already decided ({}); not confirming",
                crate::name(&held)
            );
            return Ok(exit::FAILED);
        }
    }
    dir.stop_timers();
    let mut record = ConfirmRecord {
        exit: exit::OK,
        message: None,
    };
    if state.goal == Goal::Switch {
        match keep(&state) {
            Ok(warnings) => record.message = warnings,
            Err(error) => {
                record.exit = exit::NEEDS_HUMAN;
                record.message = Some(format!(
                    "{} runs but could not be kept for the next boot: {error}",
                    state.new
                ));
            }
        }
    }
    if let Err(warning) = after_confirm(&state) {
        record.message = Some(match record.message {
            Some(message) => format!("{message}; {warning}"),
            None => warning,
        });
    }
    // Written whole or not at all: a reader that finds the file reads the record.
    boot::write_record(&dir.file("confirm").to_string_lossy(), &record)?;
    Ok(record.exit)
}

/// Runs the `afterConfirm` hooks; a failure is only a warning, because the trial is decided.
fn after_confirm(state: &TrialState) -> Result<(), String> {
    let config = BelayConfig::read(Path::new(&state.new)).map_err(|e| e.to_string())?;
    let hooks = worker::hooks(&state.new, &config.hooks.after_confirm, &state.id)
        .map_err(|e| e.to_string())?;
    worker::run_hooks(&hooks).map_err(|output| format!("afterConfirm hook: {output}"))
}

/// Keeps the new system for the next boot ([`loader::keep`]): its boot default now, or staged
/// behind the old default when its boot inputs changed and the protection defers. Returns the
/// warnings for the confirm record.
fn keep(state: &TrialState) -> Result<Option<String>, Error> {
    let target = state.parent.as_deref().unwrap_or(&state.new);
    Ok(loader::keep(
        &state.new,
        target,
        &state.environment,
        loader::Activated::Yes,
    )?
    .message)
}

/// `belay-host confirm --id ID`.
pub fn confirm(id: &str) -> Result<(Report, i32), Failure> {
    if !systemd::is_root() {
        return Err(Failure::Refused("confirming a trial needs root".into()));
    }
    crate::trial::validate_id(id)?;
    let dir = TrialDir::new(id);
    if !dir.state_path().exists() {
        return Err(Failure::Usage(format!(
            "no trial {id} in {}",
            dir.path.display()
        )));
    }
    let state = dir.state()?;
    let confirm_unit = units::confirm_service(id);
    let mut code = None;
    if dir.files()?.confirm.is_none() && dir.decision()? != Some(DecisionLink::RollingBack) {
        if systemd::active_state(&confirm_unit)? == "activating" {
            wait_while_activating(&confirm_unit, None);
        } else {
            let args = worker::confirm_unit_args(&state, true);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            code = systemd::capture(Command::new("systemd-run").args(&args))?.code;
            // A concurrent `confirm` may have created the unit right before our `systemd-run`.
            if code != Some(exit::OK)
                && code != Some(exit::PENDING)
                && systemd::active_state(&confirm_unit).is_ok_and(|state| state == "activating")
            {
                wait_while_activating(&confirm_unit, None);
            }
        }
    }
    if code == Some(exit::PENDING) {
        let mut report = report::trial(&dir, &state, &dir.files()?)?;
        if let Some(trial) = report.trial.as_mut() {
            trial.message =
                Some("the trial is not healthy yet; confirm once it awaits its confirm".into());
        }
        return Ok((report, exit::PENDING));
    }
    let rolled_back = match dir.decision()? {
        Some(DecisionLink::Confirmed) => false,
        Some(DecisionLink::RollingBack) => true,
        _ => {
            return Err(Error::Command {
                command: format!("systemd-run --unit={confirm_unit}"),
                message: format!(
                    "ended with {} without deciding trial {id}",
                    systemd::status_text(code)
                ),
            }
            .into());
        }
    };
    let (state, files) = dir.wait()?;
    wait_while_activating(&units::trial_service(id), Some(WORKER_GRACE));
    let mut report = report::trial(&dir, &state, &files)?;
    if rolled_back && let Some(trial) = report.trial.as_mut() {
        let late = format!("the rollback already ran, so {} was not kept", state.new);
        // What the trial said before a request, or a refusal, is not why.
        let cause = trial.rollback.as_ref().and_then(|back| back.cause);
        let says_why = cause.is_some_and(|cause| cause != RollbackCause::Request);
        trial.message = Some(match trial.message.take().filter(|_| says_why) {
            Some(why) => format!("{late}: {why}"),
            None => late,
        });
    }
    Ok((report, outcome::exit_status(&state, &files)))
}

fn wait_while_activating(unit: &str, limit: Option<Duration>) {
    let started = Instant::now();
    while systemd::active_state(unit).is_ok_and(|state| state == "activating")
        && limit.is_none_or(|limit| started.elapsed() < limit)
    {
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `belay-host rollback`: rolls back the newest trial unless it is decided already.
pub fn rollback() -> Result<(Report, i32), Failure> {
    if !systemd::is_root() {
        return Err(Failure::Refused("rolling back a trial needs root".into()));
    }
    let Some(dir) = TrialDir::latest()? else {
        return Err(Failure::Refused("there is no trial to roll back".into()));
    };
    let state = dir.state()?;
    let files = dir.files()?;
    if files.decision == Some(DecisionLink::Confirmed) {
        let report = report::trial(&dir, &state, &files)?;
        return Err(Failure::RefusedWith(
            Box::new(report),
            format!(
                "trial {} was confirmed; there is nothing to roll back",
                dir.id
            ),
        ));
    }
    if files.rollback.is_none() && state.refusal.is_none() {
        let asked = dir.file("asked");
        let noted = if files.decision.is_none() {
            std::fs::write(&asked, "")
        } else {
            Ok(())
        };
        // Waits for the rollback; a rollback that fails leaves its unit failed, which the record
        // reports.
        let ran = systemd::capture(Command::new("systemctl").args([
            "start",
            "--",
            &units::rollback_service(&dir.id),
        ]));
        // Only the report lacks it, so the rollback does not wait for a terminal that takes no output.
        if let Err(error) = noted {
            eprintln!("belay-host: {}", Error::io("write", &asked)(error));
        }
        let ran = ran?;
        if !ran.success() {
            eprintln!("belay-host: {}", ran.output());
        }
    }
    let (state, files) = dir.wait()?;
    let report = report::trial(&dir, &state, &files)?;
    Ok((report, outcome::exit_status(&state, &files)))
}
