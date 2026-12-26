//! Starting a trial: the refusals, then arming the rollback before anything changes, then the
//! worker (`arm`). Also a trial's files under `/run/belay/<id>`, the decision link and the system
//! profile.

mod arm;

use std::fs;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use belay_host::Error;
use belay_host::config::BelayConfig;
use belay_host::outcome::{self, ConfirmRecord, RollbackRecord, TrialFiles};
use belay_host::script::RUN_DIR;
use belay_host::state::{self, StateFile, TrialState};
use belay_protocol::{
    ConfirmMode, DecisionLink, Goal, Refusal, RefusalReason, Report, ResultKind, exit, units,
};

use self::arm::{Arm, arm};
pub use self::arm::{move_timer, start_timer};
use crate::systemd::{self, Ran};
use crate::{Failure, loader, report};

pub const PROFILE: &str = "/nix/var/nix/profiles/system";
const SYSTEM_PROFILES: &str = "/nix/var/nix/profiles/system-profiles";
const SWITCH_LOCK: &str = "/run/nixos/switch-to-configuration.lock";
/// The caller's settings every `switch-to-configuration` of the trial gets.
const RECORDED_ENVIRONMENT: [&str; 2] = ["NIXOS_NO_CHECK", "NIXOS_INSTALL_BOOTLOADER"];

pub struct StartOptions {
    pub confirm: ConfirmMode,
    pub goal: Goal,
    pub specialisation: Option<String>,
    /// Overrides `belay.timeout`.
    pub timeout: Option<u64>,
    pub wait: bool,
}

/// One trial's directory.
#[derive(Debug, Clone)]
pub struct TrialDir {
    pub id: String,
    pub path: PathBuf,
}

impl TrialDir {
    pub fn new(id: &str) -> TrialDir {
        TrialDir {
            id: id.to_string(),
            path: Path::new(RUN_DIR).join(id),
        }
    }

    /// The newest trial, by ID.
    pub fn latest() -> Result<Option<TrialDir>, Error> {
        Ok(Self::all()?.pop())
    }

    fn all() -> Result<Vec<TrialDir>, Error> {
        let run = Path::new(RUN_DIR);
        let entries = match fs::read_dir(run) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(Error::io("list", run)(error)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(Error::io("list", run))?;
            if entry.path().is_dir()
                && let Some(id) = entry.file_name().to_str()
            {
                ids.push(id.to_string());
            }
        }
        ids.sort();
        Ok(ids.iter().map(|id| TrialDir::new(id)).collect())
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    pub fn state_path(&self) -> PathBuf {
        self.file("state.json")
    }

    /// The trial's state; another engine's state format is an error naming the trial.
    pub fn state(&self) -> Result<TrialState, Error> {
        let path = self.state_path();
        match state::read(&path)? {
            Some(StateFile::Current(state)) => Ok(*state),
            Some(StateFile::OtherVersion(version)) => Err(Error::Invalid {
                path,
                message: format!(
                    "written by another belay engine (state version {version}); use that system's belay-host"
                ),
            }),
            None => Err(Error::Invalid {
                path,
                message: "no such trial".into(),
            }),
        }
    }

    pub fn write_state(&self, state: &TrialState) -> Result<(), Error> {
        state::write(&self.state_path(), state)
    }

    pub fn decision(&self) -> Result<Option<DecisionLink>, Error> {
        let path = self.file("decision");
        match fs::read_link(&path) {
            Ok(target) => Ok(Some(match target.to_str() {
                Some("confirmed") => DecisionLink::Confirmed,
                Some("rolling-back") => DecisionLink::RollingBack,
                _ => DecisionLink::Unknown,
            })),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io("read", &path)(error)),
        }
    }

    pub fn files(&self) -> Result<TrialFiles, Error> {
        let confirm = match read_optional(&self.file("confirm"))? {
            Some(text) => Some(
                serde_json::from_str::<ConfirmRecord>(&text)
                    .map_err(Error::json(&self.file("confirm")))?,
            ),
            None => None,
        };
        Ok(TrialFiles {
            decision: self.decision()?,
            confirm,
            rollback: read_optional(&self.file("rollback"))?.map(|t| RollbackRecord::parse(&t)),
        })
    }

    /// The files as a caller may judge them: a confirm unit that died without its record reads as a
    /// confirm that failed, because nothing else would ever settle the trial.
    pub fn standing(&self, state: &TrialState) -> Result<TrialFiles, Error> {
        let confirming = |files: &TrialFiles| {
            files.decision == Some(DecisionLink::Confirmed) && files.confirm.is_none()
        };
        let files = self.files()?;
        if !confirming(&files) {
            return Ok(files);
        }
        let unit = units::confirm_service(&self.id);
        if !outcome::confirm_unit_ended(&systemd::show(&unit, &outcome::CONFIRM_UNIT_PROPERTIES)?) {
            return Ok(files);
        }
        // It may have written its record and ended since the files were read.
        let mut files = self.files()?;
        if confirming(&files) {
            files.confirm = Some(ConfirmRecord::cut_short(state));
        }
        Ok(files)
    }

    /// Creates the decision link; the first to create it decides the trial.
    pub fn claim(&self, decision: DecisionLink) -> Result<Option<DecisionLink>, Error> {
        let target = match decision {
            DecisionLink::Confirmed => "confirmed",
            _ => "rolling-back",
        };
        let path = self.file("decision");
        match symlink(target, &path) {
            Ok(()) => Ok(None),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => self.decision(),
            Err(error) => Err(Error::io("create", &path)(error)),
        }
    }

    /// Waits until the trial settles ([`outcome::settled`]) and returns how it stands.
    pub fn wait(&self) -> Result<(TrialState, TrialFiles), Error> {
        loop {
            let state = self.state()?;
            let files = self.standing(&state)?;
            if outcome::settled(outcome::phase(&state, &files)) {
                return Ok((state, files));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

pub fn read_optional(path: &Path) -> Result<Option<String>, Error> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::io("read", path)(error)),
    }
}

pub fn realpath(path: &str) -> Option<String> {
    fs::canonicalize(path)
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
}

pub fn running() -> Result<String, Error> {
    let path = Path::new("/run/current-system");
    fs::canonicalize(path)
        .map(|path| path.to_string_lossy().into_owned())
        .map_err(Error::io("resolve", path))
}

/// The system a profile entry holds: the entry itself, or the system inside a wrapper that links
/// to its files, which deploy-rs makes. Every NixOS system has `nixos-version` at its top.
pub fn held_system(entry: &Path) -> Option<String> {
    let version = fs::canonicalize(entry.join("nixos-version")).ok()?;
    version
        .parent()
        .map(|system| system.to_string_lossy().into_owned())
}

/// The links of the system profile's generations, oldest first.
pub fn generations() -> Result<Vec<PathBuf>, Error> {
    let profiles = Path::new(PROFILE).parent().unwrap_or(Path::new("/"));
    let mut links = Vec::new();
    for entry in fs::read_dir(profiles).map_err(Error::io("list", profiles))? {
        let entry = entry.map_err(Error::io("list", profiles))?;
        let number = entry.file_name().to_str().and_then(|name| {
            let number = name.strip_prefix("system-")?.strip_suffix("-link")?;
            number.parse::<u64>().ok()
        });
        links.extend(number.map(|number| (number, entry.path())));
    }
    links.sort();
    Ok(links.into_iter().map(|(_, link)| link).collect())
}

/// The system the system profile holds.
pub fn profile_system() -> Option<String> {
    held_system(Path::new(PROFILE))
}

/// Whether the system profile, or a profile in `system-profiles`, holds `target`.
pub fn profile_points_at(target: &str) -> bool {
    if profile_system().as_deref() == Some(target) {
        return true;
    }
    let Ok(entries) = fs::read_dir(SYSTEM_PROFILES) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        !name.ends_with("-link") && held_system(&entry.path()).as_deref() == Some(target)
    })
}

/// The system whose specialisation `toplevel` is, and its name: nixos-rebuild and other tools
/// point the system profile at the parent before they run a specialisation's program.
pub fn parent_of(toplevel: &Path) -> Option<(PathBuf, String)> {
    let profile = PathBuf::from(profile_system()?);
    if profile == toplevel {
        return None;
    }
    fs::read_dir(profile.join("specialisation"))
        .ok()?
        .flatten()
        .find(|entry| fs::canonicalize(entry.path()).is_ok_and(|path| path == toplevel))
        .map(|entry| (profile, entry.file_name().to_string_lossy().into_owned()))
}

/// A system's real `switch-to-configuration`: `-direct` when the shim replaced the other.
pub fn real_switch(toplevel: &str) -> PathBuf {
    let direct = Path::new(toplevel).join("bin/switch-to-configuration-direct");
    if direct.exists() {
        direct
    } else {
        Path::new(toplevel).join("bin/switch-to-configuration")
    }
}

/// Runs `switch-to-configuration <action>` of `toplevel` with the trial's recorded environment.
pub fn switch_command(toplevel: &str, action: &str, environment: &[(String, String)]) -> Command {
    let mut command = Command::new(real_switch(toplevel));
    command.arg(action);
    for name in RECORDED_ENVIRONMENT {
        command.env_remove(name);
    }
    command.envs(environment.iter().map(|(k, v)| (k, v)));
    command
}

/// Rejects trial IDs that could escape `/run/belay` or inject unit-name syntax.
pub fn validate_id(id: &str) -> Result<(), Failure> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(Failure::Usage(format!("invalid trial ID `{id}`")));
    }
    Ok(())
}

fn validate_specialisation(name: &str) -> Result<(), Failure> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(Failure::Usage(format!(
            "invalid specialisation name `{name}`"
        )));
    }
    Ok(())
}

fn resolve_new(
    toplevel: &Path,
    specialisation: Option<&str>,
) -> Result<(String, Option<String>), Failure> {
    let canonical = |path: &Path| {
        fs::canonicalize(path)
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(|error| Failure::Usage(format!("{}: {error}", path.display())))
    };
    match specialisation {
        None => Ok((canonical(toplevel)?, None)),
        Some(name) => {
            validate_specialisation(name)?;
            let path = toplevel.join("specialisation").join(name);
            if !path.exists() {
                return Err(Failure::Usage(format!(
                    "{} does not exist: no specialisation {name}",
                    path.display()
                )));
            }
            Ok((canonical(&path)?, Some(canonical(toplevel)?)))
        }
    }
}

fn refused(
    result: ResultKind,
    reason: RefusalReason,
    output: String,
    code: i32,
) -> Result<(Report, i32), Failure> {
    let mut report = report::host(result)?;
    report.refusal = Some(Refusal { reason, output });
    Ok((report, code))
}

/// Waits until no other `start` or `check` runs, and holds them off until it is dropped.
pub fn engine_lock() -> Result<fs::File, Error> {
    create_run_dir()?;
    lock_file(&Path::new(RUN_DIR).join("lock"))
}

/// Locks a file that only its owner may open, because any user who can open it can hold the lock.
fn lock_file(path: &Path) -> Result<fs::File, Error> {
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(Error::io("open", path))?;
    // An earlier engine left it readable by everyone.
    lock.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(Error::io("set permissions of", path))?;
    match lock.try_lock() {
        Ok(()) => return Ok(lock),
        Err(fs::TryLockError::WouldBlock) => eprintln!(
            "belay-host: waiting for another belay-host `start` or `check` to end; it holds {}",
            path.display()
        ),
        Err(fs::TryLockError::Error(error)) => return Err(Error::io("lock", path)(error)),
    }
    lock.lock().map_err(Error::io("lock", path))?;
    Ok(lock)
}

/// The refusal while a trial or the boot check is pending, asked under [`engine_lock`].
pub fn busy() -> Result<Option<(Report, i32)>, Failure> {
    let pending = systemd::pending()?;
    if pending.is_empty() {
        return Ok(None);
    }
    refused(
        ResultKind::Busy,
        RefusalReason::Busy,
        pending.join("\n"),
        exit::REFUSED,
    )
    .map(Some)
}

/// Whether `start` goes on, with the engine lock held, or answers that it does nothing.
type Look<'a> = ControlFlow<(Report, i32), (fs::File, Arm<'a>)>;

/// `belay-host start`.
pub fn start(toplevel: &Path, options: &StartOptions) -> Result<(Report, i32), Failure> {
    if !systemd::is_root() {
        return Err(Failure::Refused("starting a trial needs root".into()));
    }
    let (lock, trial) = match look(toplevel, options).map_err(Failure::before_change)? {
        ControlFlow::Break(answer) => return Ok(answer),
        ControlFlow::Continue(go) => go,
    };
    // `boot` activates nothing, so there is no trial: the new system is kept for the next boot,
    // staged when the protection defers, where `switch-to-configuration boot` would make it the
    // default.
    if options.goal == Goal::Boot {
        let Arm {
            new,
            target,
            environment,
            ..
        } = &trial;
        loader::keep(new, target, environment, loader::Activated::No)?;
        return Ok((report::host(ResultKind::Ok)?, exit::OK));
    }
    let dir = arm(trial)?;
    drop(lock);
    if options.wait {
        let (state, files) = dir.wait()?;
        let mut report = report::trial(&dir, &state, &files)?;
        report.result = if state.refusal.is_some() {
            ResultKind::Refused
        } else {
            state.result
        };
        report.refusal = state.refusal.clone();
        return Ok((report, outcome::exit_status(&state, &files)));
    }
    let state = dir.state()?;
    let report = report::trial(&dir, &state, &dir.files()?)?;
    Ok((report, exit::OK))
}

/// Everything `start` checks before it changes anything on the host.
fn look<'a>(toplevel: &Path, options: &'a StartOptions) -> Result<Look<'a>, Failure> {
    let (new, parent) = resolve_new(toplevel, options.specialisation.as_deref())?;
    for needed in ["bin/switch-to-configuration", "bin/belay-host"] {
        if !Path::new(&new).join(needed).exists() {
            return Err(Error::Invalid {
                path: Path::new(&new).join(needed),
                message: "missing; the new system needs belay.enable".into(),
            }
            .into());
        }
    }
    let config = BelayConfig::read(Path::new(&new))?;
    let lock = engine_lock()?;
    if let Some(busy) = busy()? {
        return Ok(ControlFlow::Break(busy));
    }
    if switch_lock_held()? {
        return refused(
            ResultKind::Refused,
            RefusalReason::Locked,
            format!("another switch-to-configuration holds {SWITCH_LOCK}"),
            exit::REFUSED,
        )
        .map(ControlFlow::Break);
    }
    let environment = recorded_environment();
    let running = running()?;
    let target = parent.clone().unwrap_or_else(|| new.clone());
    if options.goal != Goal::Boot {
        let check: Ran = systemd::capture(&mut switch_command(&new, "check", &environment))?;
        if !check.success() {
            return refused(
                ResultKind::Refused,
                RefusalReason::Inhibitors,
                check.output(),
                exit::REFUSED,
            )
            .map(ControlFlow::Break);
        }
        let interface =
            |toplevel: &str| read_optional(&Path::new(toplevel).join("init-interface-version"));
        if interface("/run/current-system")? != interface(&new)? {
            let mut report = report::host(ResultKind::NeedsReboot)?;
            report.refusal = Some(Refusal {
                reason: RefusalReason::InitInterface,
                output:
                    "the new system's init interface differs; it takes effect only after a reboot"
                        .into(),
            });
            report.restart = Some(report::restart(&report.booted, &new)?);
            return Ok(ControlFlow::Break((report, exit::NEEDS_REBOOT)));
        }
    }

    let mut result = ResultKind::Started;
    let mut old = running.clone();
    if running == new {
        if options.goal == Goal::Test || loader::boots_next(&new, &target) {
            let report = report::host(ResultKind::Unchanged)?;
            return Ok(ControlFlow::Break((report, exit::OK)));
        }
        // A running system that the next boot would not start is checked before it is kept.
        result = ResultKind::Unconfirmed;
        old = loader::boot_default().unwrap_or(running);
    }
    let trial = Arm {
        result,
        new,
        parent,
        old,
        target,
        config,
        environment,
        options,
    };
    Ok(ControlFlow::Continue((lock, trial)))
}

fn create_run_dir() -> Result<(), Error> {
    let run = Path::new(RUN_DIR);
    fs::create_dir_all(run).map_err(Error::io("create", run))?;
    fs::set_permissions(run, fs::Permissions::from_mode(0o755))
        .map_err(Error::io("set permissions of", run))
}

fn switch_lock_held() -> Result<bool, Error> {
    let path = Path::new(SWITCH_LOCK);
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(Error::io("open", path)(error)),
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(error)) => Err(Error::io("lock", path)(error)),
    }
}

pub fn recorded_environment() -> Vec<(String, String)> {
    RECORDED_ENVIRONMENT
        .iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| (name.to_string(), value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_lock_is_for_its_owner_only_and_waits_for_its_holder() {
        let path = std::env::temp_dir().join(format!("belay-lock-{}", std::process::id()));
        let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        // An earlier engine's lock.
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let held = lock_file(&path).unwrap();
        assert_eq!(mode(), 0o600);
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| lock_file(&path).map(drop));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!waiting.is_finished(), "two hold the lock");
            drop(held);
            waiting.join().unwrap().unwrap();
        });
        fs::remove_file(&path).unwrap();
        drop(lock_file(&path).unwrap());
        assert_eq!(mode(), 0o600);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn validates_trial_ids_and_specialisations() {
        assert!(validate_id("20261221T101500Z").is_ok());
        assert!(validate_id("20261221T101500Z-2").is_ok());
        for bad in ["", ".", "..", "../etc", "/tmp/x", "a/b", "a b", "a;b"] {
            assert!(validate_id(bad).is_err(), "{bad}");
        }
        assert!(validate_specialisation("next").is_ok());
        assert!(validate_specialisation("my.spec-1").is_ok());
        for bad in ["", ".", "..", "../other", "/tmp/evil", "a/b"] {
            assert!(validate_specialisation(bad).is_err(), "{bad}");
        }
    }
}
