//! The trial's worker (`belay-trial-<id>.service`): runs the `beforeTrial` hooks, activates the
//! new system, arms the confirm timer, and then judges the checks every 2 seconds until the trial
//! is decided.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use belay_host::Error;
use belay_host::checks::{self, CheckKind, CheckSample, CheckState};
use belay_host::config::{BelayConfig, CheckConfig, FailedUnits};
use belay_host::decide::{Activation, Decision, Observations, decide, newly_failed, next_window};
use belay_host::script::{self, TimerKind, Transient};
use belay_host::state::TrialState;
use belay_protocol::{ConfirmMode, DecisionLink, Goal, Phase, Refusal, RefusalReason, units};

use crate::systemd;
use crate::trial::{TrialDir, move_timer, start_timer, switch_command};

const ROUND: Duration = Duration::from_secs(2);

/// `/run/belay/<id>/activation`: the new system's `switch-to-configuration test` status, or
/// `signal`, written once it ends, so the shim can return the real activation's status.
pub const ACTIVATION_FILE: &str = "activation";

/// `/run/belay/<id>/running-check`: the unit of the oneshot check that runs now, so a rollback that
/// interrupts it can end it (`rollback.sh`).
const RUNNING_CHECK_FILE: &str = "running-check";

/// The new system's hook units at one point, as transient units for this trial.
pub fn hooks(new: &str, units: &[String], id: &str) -> Result<Vec<Transient>, Error> {
    units
        .iter()
        .map(|unit| {
            let path = Path::new(new).join("etc/systemd/system").join(unit);
            let text = fs::read_to_string(&path).map_err(Error::io("read", &path))?;
            script::hook(unit, &text, id).map_err(|message| Error::Invalid { path, message })
        })
        .collect()
}

/// Runs hooks in order; the first failure ends the run with what it printed.
pub fn run_hooks(hooks: &[Transient]) -> Result<(), String> {
    for hook in hooks {
        let args = hook.systemd_run_args();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match systemd::capture(std::process::Command::new("systemd-run").args(&args)) {
            Ok(ran) if ran.success() => {}
            Ok(ran) => {
                return Err(format!(
                    "{} failed with {}:\n{}",
                    hook.unit,
                    systemd::status_text(ran.code),
                    ran.output()
                ));
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

/// `belay-host worker ID`.
pub fn worker(id: &str) -> Result<i32, Error> {
    let dir = TrialDir::new(id);
    let mut state = dir.state()?;
    let config = BelayConfig::read(Path::new(&state.new))?;
    let activation = if state.skip_activation {
        Activation::Exited(0)
    } else {
        let before = hooks(&state.new, &config.hooks.before_trial, id)?;
        if let Err(output) = run_hooks(&before) {
            return refuse(&dir, state, RefusalReason::BeforeTrialHook, output);
        }
        // Until here the timer allowed for the longest the hooks may take.
        if !before.is_empty()
            && let Err(error) = move_timer(id, TimerKind::Activation, config.activation_timeout)
        {
            eprintln!("belay-host: {error}; the activation timer keeps its later deadline");
        }
        let status = switch_command(&state.new, "test", &state.environment)
            .status()
            .map_err(|source| Error::Command {
                command: format!("{}/bin/switch-to-configuration test", state.new),
                message: format!("cannot run: {source}"),
            })?;
        let path = dir.file(ACTIVATION_FILE);
        let text = status
            .code()
            .map_or("signal".into(), |code| code.to_string());
        fs::write(&path, text).map_err(Error::io("write", &path))?;
        match status.code() {
            Some(code) => Activation::Exited(code),
            None => Activation::Killed,
        }
    };
    if dir.decision()?.is_some() {
        return Ok(0);
    }
    if activation == Activation::Exited(belay_protocol::exit::NEEDS_REBOOT) {
        return refuse(
            &dir,
            state,
            RefusalReason::InitInterface,
            "the init interface changed; nothing was activated, the new system needs a reboot"
                .into(),
        );
    }
    // The confirm timer is active before the activation timer stops, so a timer always runs.
    start_timer(id, TimerKind::Confirm, state.timeout)?;
    systemd::stop(&[&units::rollback_activation_timer(id)])?;
    state.phase = Phase::Checking;
    dir.write_state(&state)?;

    let required = config.required_checks();
    let optional = config.optional_units();
    let mut acted = false;
    while dir.decision()?.is_none() {
        let round = Instant::now();
        // Skip sampling checks when activation already failed so rollback starts at once.
        let (samples, outputs) = if activation == Activation::Exited(0) {
            sample(&required, Some(&dir.file(RUNNING_CHECK_FILE)), None)
        } else {
            (Vec::new(), BTreeMap::new())
        };
        let (new_failed, unlisted) = match systemd::failed_units() {
            Ok(failed) => {
                let new = newly_failed(&state.failed_before, &optional, &failed);
                (Some(new), None)
            }
            Err(error) => {
                eprintln!("belay-host: {error}; this round does not count as healthy");
                (None, Some(error))
            }
        };
        let observations = Observations {
            activation: activation.clone(),
            checks: samples,
            new_failed_units: new_failed.clone(),
            now_mono: systemd::monotonic_now(),
        };
        let decision = decide(&state, &observations);
        state.window = next_window(state.window.as_ref(), &observations);
        state.checks = observations
            .checks
            .iter()
            .map(CheckSample::report)
            .collect();
        write_outputs(&dir, &outputs)?;
        let new_failed = new_failed.unwrap_or_default();
        if !acted {
            state.message = match unlisted {
                Some(error) => Some(format!(
                    "not healthy while the failed units are not known: {error}"
                )),
                None => (state.failed_units == FailedUnits::Warn && !new_failed.is_empty())
                    .then(|| format!("units failed during the trial: {}", new_failed.join(", "))),
            };
        }
        match decision {
            _ if acted => {}
            Decision::Wait => state.phase = Phase::Checking,
            Decision::Healthy if state.confirm == ConfirmMode::SelfConfirm => {
                state.phase = Phase::Confirming;
                dir.write_state(&state)?;
                systemd::run("systemd-run", &confirm_unit_args(&state, false))?;
                acted = true;
            }
            Decision::Healthy => state.phase = Phase::AwaitingConfirm,
            Decision::RollBack(reason) => {
                let mut message = reason;
                if !new_failed.is_empty() && !message.contains("units failed") {
                    message.push_str(&format!(
                        "; units failed during the trial: {}",
                        new_failed.join(", ")
                    ));
                }
                eprintln!("belay-host: rolling back: {message}");
                state.message = Some(message);
                state.phase = Phase::RollingBack;
                dir.write_state(&state)?;
                systemd::start_no_block(&units::rollback_service(id))?;
                acted = true;
            }
        }
        dir.write_state(&state)?;
        while round.elapsed() < ROUND && dir.decision()?.is_none() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(0)
}

/// `systemd-run` arguments of the confirm unit; `wait` blocks until it ends and returns its status.
pub fn confirm_unit_args(state: &TrialState, wait: bool) -> Vec<String> {
    vec![
        "--quiet".to_string(),
        if wait { "--wait" } else { "--no-block" }.into(),
        "--collect".into(),
        format!("--unit={}", units::confirm_service(&state.id)),
        format!("--description=belay: confirm trial {}", state.id),
        "--service-type=oneshot".into(),
        "--".into(),
        format!("{}/bin/belay-host", state.new),
        "confirm-unit".into(),
        state.id.clone(),
    ]
}

/// Ends a trial before anything was activated, or with nothing to undo: claims the decision so
/// no timer rolls back, and records the refusal. When the claim fails, the timer still runs and
/// rolls back.
fn refuse(
    dir: &TrialDir,
    mut state: TrialState,
    reason: RefusalReason,
    output: String,
) -> Result<i32, Error> {
    let id = &state.id;
    if let Some(held) = dir.claim(DecisionLink::RollingBack)? {
        eprintln!(
            "belay-host: the trial was already decided ({}); not recording the refusal",
            crate::name(&held)
        );
        return Ok(0);
    }
    // A timer that fires now finds the link and skips its rollback.
    if let Err(error) = systemd::stop(&[
        &units::rollback_activation_timer(id),
        &units::rollback_confirm_timer(id),
    ]) {
        eprintln!("belay-host: {error}");
    }
    eprintln!("belay-host: refused: {output}");
    state.message = Some("nothing was activated".into());
    let mut keep_failed = false;
    // A `switch` whose init interface changed takes effect at the next boot: kept for it, staged
    // behind a one-time entry when the protection defers, as `--goal boot` does.
    if reason == RefusalReason::InitInterface && state.goal == Goal::Switch {
        let target = state.parent.as_deref().unwrap_or(&state.new);
        state.message = Some(
            match crate::loader::keep(
                &state.new,
                target,
                &state.environment,
                crate::loader::Activated::No,
            ) {
                Ok(kept) if kept.boot.staged.is_some() => format!(
                    "nothing was activated; {} is staged for the next boot",
                    state.new
                ),
                Ok(_) => format!(
                    "nothing was activated; {} is the boot default from the next boot",
                    state.new
                ),
                Err(error) => {
                    keep_failed = true;
                    format!(
                        "nothing was activated, and {} could not be kept for the next boot: {error}",
                        state.new
                    )
                }
            },
        );
    }
    // When keeping for the next boot failed, leave `refusal` unset so callers report needs-human
    // (exit 4) with the error message rather than claiming the system was staged.
    state.refusal = (!keep_failed).then_some(Refusal { reason, output });
    state.phase = Phase::RolledBack;
    dir.write_state(&state)?;
    Ok(0)
}

/// One round of these checks. A oneshot check is started again and its output kept; while it runs,
/// the file `running` names its unit. One that still runs at `deadline`, one time for all of them, is
/// pending.
pub fn sample(
    checks: &[CheckConfig],
    running: Option<&Path>,
    deadline: Option<Instant>,
) -> (Vec<CheckSample>, BTreeMap<String, String>) {
    let mut samples = Vec::new();
    let mut outputs = BTreeMap::new();
    for check in checks {
        let mut output = String::new();
        let sampled = sample_one(check, running, deadline, &mut output);
        samples.push(sampled.unwrap_or_else(|message| CheckSample {
            name: check.name.clone(),
            unit: check.unit.clone(),
            kind: CheckKind::LongRunning,
            state: CheckState::Pending(message),
            n_restarts: 0,
            active_enter_mono: 0,
        }));
        if !output.is_empty() {
            outputs.insert(check.name.clone(), output);
        }
    }
    (samples, outputs)
}

struct RunningCheckGuard<'a>(Option<&'a Path>);

impl Drop for RunningCheckGuard<'_> {
    fn drop(&mut self) {
        if let Some(file) = self.0 {
            let _ = fs::remove_file(file);
        }
    }
}

fn sample_one(
    check: &CheckConfig,
    running: Option<&Path>,
    deadline: Option<Instant>,
    output: &mut String,
) -> Result<CheckSample, String> {
    let unit = check.unit.as_str();
    let mut properties = systemd::show(unit, checks::PROPERTIES).map_err(|e| e.to_string())?;
    let mut ended = true;
    if checks::kind(&properties) == CheckKind::Rerun {
        // Clears an earlier failure and the start limit, so neither decides this round.
        reset_failed(unit);
        if let Some(file) = running {
            fs::write(file, format!("{unit}\n"))
                .map_err(|e| Error::io("write", file)(e).to_string())?;
        }
        let _guard = RunningCheckGuard(running);
        let cursor = systemd::journal_cursor();
        ended = systemd::start_and_wait(unit, deadline).map_err(|e| e.to_string())?;
        if let Some(cursor) = cursor {
            *output = systemd::journal_since(unit, &cursor);
        }
        let shown = systemd::show(unit, checks::PROPERTIES);
        // The verdict is read; a unit left failed would only look like a problem of its own.
        reset_failed(unit);
        properties = shown.map_err(|e| e.to_string())?;
    }
    let mut sample = checks::sample(&check.name, unit, &properties)?;
    if !ended && sample.passed() {
        // A unit that has not even started looks like one that passed.
        sample.state = CheckState::Pending(format!("{unit} did not end in time"));
    }
    Ok(sample)
}

fn reset_failed(unit: &str) {
    let _ = systemd::capture(std::process::Command::new("systemctl").args([
        "reset-failed",
        "--",
        unit,
    ]));
}

/// Check output stays readable by root only; `status` shows it to root.
fn write_outputs(dir: &TrialDir, outputs: &BTreeMap<String, String>) -> Result<(), Error> {
    let path = dir.file("check-output.json");
    let temporary = dir.file("check-output.json.tmp");
    let text = serde_json::to_vec(outputs).map_err(Error::json(&path))?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(Error::io("create", &temporary))?;
    file.write_all(&text)
        .map_err(Error::io("write", &temporary))?;
    fs::rename(&temporary, &path).map_err(Error::io("replace", &path))
}
