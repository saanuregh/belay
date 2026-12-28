//! Arming a trial: its directory and record, GC roots, the rollback script and units, the
//! activation timer, and only then the worker. Also removing settled trials.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use belay_host::Error;
use belay_host::config::{BelayConfig, RollbackFailure};
use belay_host::outcome;
use belay_host::script::{self, TimerKind, UNIT_DIR};
use belay_host::state::{STATE_VERSION, TrialState};
use belay_protocol::{Phase, ResultKind, units};

use super::profile::{generation_target, profile_points_at, profile_system};
use super::{StartOptions, TrialDir, real_switch};
use crate::tell::tell;
use crate::{Failure, loader, systemd, worker};

const GC_ROOTS: &str = "/nix/var/nix/gcroots/auto";

pub(super) struct Arm<'a> {
    pub(super) result: ResultKind,
    pub(super) new: String,
    pub(super) parent: Option<String>,
    pub(super) old: String,
    pub(super) target: String,
    pub(super) config: BelayConfig,
    pub(super) environment: Vec<(String, String)>,
    pub(super) options: &'a StartOptions,
}

/// Records the trial, arms the activation timer, and only then starts the worker. Until then the
/// host is as it was, so a failure is a refusal.
pub(super) fn arm(arm: Arm) -> Result<TrialDir, Failure> {
    let dir = new_trial(&arm).map_err(Failure::before_change)?;
    if let Err(error) = arm_into(&dir, &arm) {
        cleanup(&dir);
        return Err(Failure::before_change(error));
    }
    let Err(error) = start_worker(&dir, &arm) else {
        return Ok(dir);
    };
    let id = &dir.id;
    let worker = systemd::show(&units::trial_service(id), &outcome::UNIT_PROPERTIES);
    if worker.is_ok_and(|properties| outcome::unit_unknown(&properties)) {
        cleanup(&dir);
        return Err(Failure::before_change(error));
    }
    // The reply was lost, not the request: the worker may be activating the new system, and only the
    // rollback brings the host back from there. The timer does it when this start fails too. The words come
    // after it, because a terminal may hold them up.
    let rolling_back = systemd::start_no_block(&units::rollback_service(id));
    tell(format!(
        "belay-host: {error}; the worker of trial {id} may have started, so it is rolled back"
    ));
    if let Err(error) = rolling_back {
        tell(format!(
            "belay-host: {error}; the activation timer rolls it back"
        ));
    }
    Ok(dir)
}

/// Checks what the rollback needs, and makes the trial's directory in place of earlier trials'.
fn new_trial(arm: &Arm) -> Result<TrialDir, Error> {
    let old_tools = old_tools(&arm.old);
    for tool in ["sh", "systemctl", "systemd-run"] {
        let path = Path::new(&old_tools).join(tool);
        if !path.exists() {
            return Err(Error::Invalid {
                path,
                message: "missing; the rollback needs the old system's tools".into(),
            });
        }
    }
    // Validate rollback hook unit files before pruning earlier trials or creating any runtime state.
    worker::hooks(&arm.new, &arm.config.hooks.after_rollback, "validate")?;
    prune()?;
    new_trial_dir()
}

fn arm_into(dir: &TrialDir, arm: &Arm) -> Result<(), Error> {
    let id = dir.id.clone();
    let state = TrialState {
        state_version: STATE_VERSION,
        id: id.clone(),
        result: arm.result,
        goal: arm.options.goal,
        confirm: arm.options.confirm,
        specialisation: arm.options.specialisation.clone(),
        parent: arm.parent.clone(),
        old: arm.old.clone(),
        new: arm.new.clone(),
        skip_activation: arm.result == ResultKind::Unconfirmed,
        environment: arm.environment.clone(),
        profile_had_new: arm.result == ResultKind::Started && profile_points_at(&arm.target),
        phase: Phase::Activating,
        timeout: arm.options.timeout.unwrap_or(arm.config.timeout),
        stable_seconds: arm.config.stable_seconds,
        failed_units: arm.config.failed_units,
        failed_before: systemd::failed_units()?,
        window: None,
        checks: vec![],
        message: None,
        refusal: None,
    };
    dir.write_state(&state)?;
    gc_root(dir, "old", &arm.old)?;
    gc_root(dir, "new", &arm.new)?;

    let rollback = script::Rollback {
        id: id.clone(),
        old: arm.old.clone(),
        old_switch: real_switch(&arm.old).to_string_lossy().into_owned(),
        tools: old_tools(&arm.old),
        restore_profile: state.profile_had_new,
        old_target: if state.profile_had_new {
            generation_target(&arm.old, &arm.target)?
        } else {
            arm.old.clone()
        },
        // Another profile than the system profile is the tool's to repair.
        old_kept: profile_system().as_deref() == Some(arm.target.as_str())
            && loader::is_kept(&arm.old, arm.config.boot_loader.kind),
        menu_limit: state
            .profile_had_new
            .then(|| loader::menu_limit(&arm.old, arm.config.boot_loader.kind))
            .flatten(),
        leave_loader: state.profile_had_new
            && loader::rollback_leaves_loader(&arm.old, &arm.new, arm.config.boot_loader.kind),
        reboot_on_failure: arm.config.rollback_failure == RollbackFailure::Reboot,
        install_bootloader: arm
            .environment
            .iter()
            .find(|(name, _)| name == "NIXOS_INSTALL_BOOTLOADER")
            .map(|(_, value)| value.clone()),
        hooks: worker::hooks(&arm.new, &arm.config.hooks.after_rollback, &id)?,
        activation_timeout: arm.config.activation_timeout,
    };
    write_file(
        &PathBuf::from(rollback.script_path()),
        &script::rollback_script(&rollback),
    )?;
    let unit_dir = Path::new(UNIT_DIR);
    fs::create_dir_all(unit_dir).map_err(Error::io("create", unit_dir))?;
    write_file(
        &unit_dir.join(units::rollback_service(&id)),
        &script::rollback_service(&rollback),
    )?;
    let mut activation_seconds = arm.config.activation_timeout;
    if !state.skip_activation {
        // The worker runs these hooks while the timer runs, and then moves it.
        let before_trial = worker::hooks(&arm.new, &arm.config.hooks.before_trial, &id)?;
        activation_seconds += script::hook_seconds(&before_trial);
    }
    start_timer(&id, TimerKind::Activation, activation_seconds)
}

fn old_tools(old: &str) -> String {
    format!("{old}/sw/bin")
}

/// A worker that ends without deciding the trial, killed or by an error, starts the rollback: nothing
/// watches the new system any more. systemd does that, and the timers stay for when it cannot.
fn start_worker(dir: &TrialDir, arm: &Arm) -> Result<(), Error> {
    let id = &dir.id;
    let worker = format!("{}/bin/belay-host", arm.new);
    systemd::run(
        "systemd-run",
        &[
            "--quiet",
            "--no-block",
            &format!("--unit={}", units::trial_service(id)),
            &format!("--description=belay: trial {id} of {}", arm.new),
            "--service-type=oneshot",
            "--remain-after-exit",
            "--property=TimeoutStartSec=infinity",
            &format!("--property=OnFailure={}", units::rollback_service(id)),
            "--",
            &worker,
            "worker",
            id,
        ],
    )
    .map(drop)
}

/// Writes a rollback timer that fires in `seconds` and starts it.
pub fn start_timer(id: &str, kind: TimerKind, seconds: u64) -> Result<(), Error> {
    let name = write_timer(id, kind, seconds)?;
    systemd::systemctl(&["start", "--", &name]).map(drop)
}

/// Makes a running rollback timer fire in `seconds` from now. It runs throughout: systemd reads the
/// new deadline when it reloads.
pub fn move_timer(id: &str, kind: TimerKind, seconds: u64) -> Result<(), Error> {
    write_timer(id, kind, seconds)?;
    systemd::systemctl(&["daemon-reload"]).map(drop)
}

/// Writes a rollback timer's unit file, whole or not at all, because systemd may reload at any time;
/// returns the unit's name.
fn write_timer(id: &str, kind: TimerKind, seconds: u64) -> Result<String, Error> {
    let name = match kind {
        TimerKind::Activation => units::rollback_activation_timer(id),
        TimerKind::Confirm => units::rollback_confirm_timer(id),
    };
    let path = Path::new(UNIT_DIR).join(&name);
    let temporary = Path::new(UNIT_DIR).join(format!("{name}.tmp"));
    write_file(
        &temporary,
        &script::timer(id, kind, systemd::monotonic_now(), seconds),
    )?;
    fs::rename(&temporary, &path).map_err(Error::io("replace", &path))?;
    Ok(name)
}

/// Undoes any partial trial state when arming fails before the worker starts.
fn cleanup(dir: &TrialDir) {
    let _ = teardown_trial(dir, true);
}

/// A new directory named by the UTC time, with a suffix when a trial started in the same second.
fn new_trial_dir() -> Result<TrialDir, Error> {
    let base = units::utc_stamp(systemd::unix_seconds());
    for attempt in 1.. {
        let id = if attempt == 1 {
            base.clone()
        } else {
            format!("{base}-{attempt}")
        };
        let dir = TrialDir::new(&id);
        match fs::create_dir(&dir.path) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(Error::io("create", &dir.path)(error)),
        }
    }
    unreachable!("an unbounded range always yields")
}

fn write_file(path: &Path, text: &str) -> Result<(), Error> {
    fs::write(path, text).map_err(Error::io("write", path))
}

/// `/run/belay/<id>/<name>` points at the system, and an indirect root in Nix's `auto` directory
/// points at that link; after a reboot the link is gone and the root with it.
fn gc_root(dir: &TrialDir, name: &str, system: &str) -> Result<(), Error> {
    let link = dir.file(name);
    symlink(system, &link).map_err(Error::io("create", &link))?;
    let roots = Path::new(GC_ROOTS);
    fs::create_dir_all(roots).map_err(Error::io("create", roots))?;
    let root = roots.join(format!("belay-{}-{name}", dir.id));
    symlink(&link, &root).map_err(Error::io("create", &root))
}

/// Removes earlier trials: nothing is pending when this runs, so they are all settled. Their
/// units are stopped, their unit files and GC roots removed.
fn prune() -> Result<(), Error> {
    for dir in TrialDir::all()? {
        teardown_trial(&dir, false)?;
    }
    Ok(())
}

/// Stops a trial's units and removes its unit files, GC roots, and state directory. With
/// `best_effort`, every step is attempted and errors are ignored (used when rolling back partial
/// arming).
fn teardown_trial(dir: &TrialDir, best_effort: bool) -> Result<(), Error> {
    let id = &dir.id;
    let unit_names = [
        units::trial_service(id),
        units::rollback_service(id),
        units::rollback_activation_timer(id),
        units::rollback_confirm_timer(id),
    ];
    let names: Vec<&str> = unit_names.iter().map(String::as_str).collect();
    if let Err(error) = systemd::stop(&names)
        && !best_effort
    {
        tell(format!("belay-host: {error}"));
    }
    let _ = systemd::capture(
        Command::new("systemctl")
            .args(["reset-failed", "--"])
            .args(&names),
    );
    for name in &unit_names[1..] {
        let result = remove_if_present(&Path::new(UNIT_DIR).join(name));
        if !best_effort {
            result?;
        }
    }
    for name in ["old", "new"] {
        let result = remove_if_present(&Path::new(GC_ROOTS).join(format!("belay-{id}-{name}")));
        if !best_effort {
            result?;
        }
    }
    let result = fs::remove_dir_all(&dir.path).map_err(Error::io("remove", &dir.path));
    if !best_effort {
        result?;
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<(), Error> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::io("remove", path)(error)),
    }
}
