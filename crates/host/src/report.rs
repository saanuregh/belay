//! The protocol report of every command, `status`, and `check`. Status works unprivileged; only
//! root sees the checks' output.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use belay_host::Error;
use belay_host::boot::{self, STAGED_FILE, Staged};
use belay_host::checks::{CheckKind, CheckState};
use belay_host::config::BelayConfig;
use belay_host::decide::stable_for;
use belay_host::outcome::{self, TrialFiles};
use belay_host::restart::{owed, restart_reasons};
use belay_host::state::TrialState;
use belay_protocol::{
    CheckReport, PROTOCOL, Phase, Report, RestartReport, ResultKind, TrialReport, exit, units,
};

use crate::loader::boot_default;
use crate::trial::{TrialDir, busy, engine_lock, read_optional, realpath, running};
use crate::{Failure, boot_check, loader, systemd, worker};

/// What every report says about the host; the restart compares the booted system with the boot
/// default, and owes a restart into a system that was only kept for the next boot.
pub fn host(result: ResultKind) -> Result<Report, Error> {
    let running = running()?;
    let booted = realpath("/run/booted-system").unwrap_or_default();
    let boot_default = boot_default();
    // A staged system is what a restart is owed to, though the default stays old meanwhile.
    let staged: Option<Staged> = boot::read_record(STAGED_FILE).ok().flatten();
    let target = staged
        .map(|staged| staged.system)
        .or_else(|| boot_default.clone())
        .unwrap_or_else(|| running.clone());
    let reasons = owed(
        restart_reasons(Path::new(&booted), Path::new(&target), &systemd::liveness)?,
        &target,
        &running,
        &booted,
    );
    Ok(Report {
        protocol: PROTOCOL,
        engine: env!("CARGO_PKG_VERSION").to_string(),
        result,
        boot_id: systemd::boot_id()?,
        restart: Some(RestartReport {
            needed: !reasons.is_empty(),
            reasons,
        }),
        running,
        booted,
        boot_default,
        trial: None,
        boot: loader::boot_report(),
        boot_check: Some(boot_check::report()),
        checks: None,
        failed_units: systemd::failed_units()?,
        refusal: None,
    })
}

/// Why a reboot into `target` would start something other than what runs now.
pub fn restart(booted: &str, target: &str) -> Result<RestartReport, Error> {
    let reasons = restart_reasons(Path::new(booted), Path::new(target), &systemd::liveness)?;
    Ok(RestartReport {
        needed: !reasons.is_empty(),
        reasons,
    })
}

/// The host and one trial. While the trial runs, the restart compares the booted system with the
/// new one.
pub fn trial(dir: &TrialDir, state: &TrialState, files: &TrialFiles) -> Result<Report, Error> {
    let mut report = host(state.result)?;
    let phase = outcome::phase(state, files);
    if !matches!(phase, Phase::Confirmed | Phase::RolledBack) {
        report.restart = Some(restart(&report.booted, &state.new)?);
    }
    let id = &state.id;
    let timer = if phase == Phase::Activating {
        units::rollback_activation_timer(id)
    } else {
        units::rollback_confirm_timer(id)
    };
    let stable = state
        .window
        .as_ref()
        .filter(|_| {
            matches!(
                phase,
                Phase::Checking | Phase::AwaitingConfirm | Phase::Confirming
            )
        })
        .map(|window| stable_for(window, systemd::monotonic_now()).as_secs());
    let outputs: BTreeMap<String, String> = if systemd::is_root() {
        read_optional(&dir.file("check-output.json"))?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let checks = state
        .checks
        .iter()
        .cloned()
        .map(|check| with_output(check, &outputs))
        .collect();
    report.trial = Some(TrialReport {
        id: id.clone(),
        phase,
        goal: state.goal,
        confirm: state.confirm,
        old: state.old.clone(),
        new: state.new.clone(),
        seconds_left: systemd::seconds_left(&timer),
        stable_for: stable,
        decision: files.decision,
        checks,
        rollback: files.rollback.as_ref().map(|record| record.report()),
        confirm_exit: files.confirm.as_ref().map(|record| record.exit),
        message: files
            .confirm
            .as_ref()
            .and_then(|record| record.message.clone())
            .or_else(|| state.message.clone()),
    });
    report.refusal = state.refusal.clone();
    Ok(report)
}

/// `belay-host status`: the host and its newest trial. Without `--wait`, 75 while the trial runs;
/// with it, the exit status says how the trial ended.
pub fn status(wait: bool) -> Result<(Report, i32), Failure> {
    let Some(dir) = TrialDir::latest()? else {
        return Ok((host(ResultKind::Ok)?, exit::OK));
    };
    let (state, files) = if wait {
        dir.wait()?
    } else {
        let state = dir.state()?;
        let files = dir.standing(&state)?;
        (state, files)
    };
    let mut report = trial(&dir, &state, &files)?;
    report.result = ResultKind::Ok;
    let code = if wait {
        outcome::exit_status(&state, &files)
    } else if outcome::settled(outcome::phase(&state, &files)) {
        exit::OK
    } else {
        exit::PENDING
    };
    Ok((report, code))
}

/// The check, with what its unit printed added to its message.
fn with_output(mut check: CheckReport, outputs: &BTreeMap<String, String>) -> CheckReport {
    if let Some(output) = outputs.get(&check.name) {
        check.message = Some(match check.message {
            Some(message) => format!("{message}: {output}"),
            None => output.clone(),
        });
    }
    check
}

/// `belay-host check`: one round of all the running system's checks. 0 all pass, 75 not yet, 4 a
/// long-running check failed, 3 while a trial or the boot check runs them.
pub fn check() -> Result<(Report, i32, Vec<String>), Failure> {
    if !systemd::is_root() {
        return Err(Failure::Refused("running the checks needs root".into()));
    }
    let _lock = engine_lock()?;
    if let Some((report, code)) = busy()? {
        return Ok((report, code, Vec::new()));
    }
    let config = BelayConfig::read(Path::new("/run/current-system"))?;
    // A trial waits for the lock, so a check that hangs must not hold it for good.
    let limit = Duration::from_secs(config.boot_check_timeout);
    let (samples, outputs) = worker::sample(&config.checks, None, Some(limit));
    let mut lines = Vec::new();
    let (mut failed, mut pending) = (false, false);
    for sample in &samples {
        let report = sample.report();
        let state = crate::name(&report.state);
        let mut line = format!("{} ({}): {state}", report.name, report.unit);
        if let Some(message) = report.message {
            line.push_str(&format!(": {message}"));
        }
        if let Some(output) = outputs.get(&sample.name) {
            line.push_str(&format!("\n  {}", output.replace('\n', "\n  ")));
        }
        lines.push(line);
        match (&sample.state, sample.kind) {
            (CheckState::Passed, _) => {}
            (CheckState::Failed(_), CheckKind::LongRunning | CheckKind::Missing) => failed = true,
            _ => pending = true,
        }
    }
    let code = if failed {
        exit::NEEDS_HUMAN
    } else if pending {
        exit::PENDING
    } else {
        exit::OK
    };
    let checks = samples
        .iter()
        .map(|sample| with_output(sample.report(), &outputs))
        .collect();
    let mut report = host(ResultKind::Ok)?;
    report.checks = Some(checks);
    Ok((report, code, lines))
}
