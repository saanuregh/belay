//! A trial's state in `/run/belay/<id>/state.json`, written atomically.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use belay_protocol::{CheckReport, ConfirmMode, Goal, Phase, Refusal, ResultKind};
use serde::{Deserialize, Serialize};

use crate::Error;
use crate::config::FailedUnits;

/// The state format this engine writes. A file with another version belongs to another engine,
/// which owns the trial.
pub const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrialState {
    pub state_version: u32,
    pub id: String,
    /// `started`, or `unconfirmed` when the new system already ran and only its checks and
    /// confirm remain.
    pub result: ResultKind,
    pub goal: Goal,
    pub confirm: ConfirmMode,
    pub specialisation: Option<String>,
    /// The toplevel whose specialisation is on trial; the system profile points at it.
    pub parent: Option<String>,
    /// The system a rollback returns to: the one running before the trial, or the boot default
    /// when the new system already ran.
    pub old: String,
    /// The system on trial.
    pub new: String,
    /// The new system already runs, so the worker does not activate it.
    pub skip_activation: bool,
    /// `NIXOS_NO_CHECK` and `NIXOS_INSTALL_BOOTLOADER` as the caller set them, for every
    /// `switch-to-configuration` the trial runs.
    pub environment: Vec<(String, String)>,
    /// The system profile already pointed at the new system when the trial started (a tool set
    /// it), so a rollback restores it.
    pub profile_had_new: bool,
    pub phase: Phase,
    /// Seconds after activation in which the trial must be confirmed. Only the worker of the engine
    /// that wrote it reads it; an earlier engine's state has none.
    #[serde(default)]
    pub timeout: u64,
    /// From the new system's `belay.json`.
    pub stable_seconds: u64,
    pub failed_units: FailedUnits,
    /// Units already failed when the trial started; they are only warnings.
    pub failed_before: Vec<String>,
    /// Since when every check has passed, if they do now.
    pub window: Option<StabilityWindow>,
    /// The checks as of the worker's last round, without their output.
    #[serde(default)]
    pub checks: Vec<CheckReport>,
    /// Why the trial is rolled back, or warnings.
    #[serde(default)]
    pub message: Option<String>,
    /// The trial ended before anything was activated.
    #[serde(default)]
    pub refusal: Option<Refusal>,
}

/// Every check has passed in every round since `start`, and no long-running check restarted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StabilityWindow {
    /// Monotonic time in microseconds.
    pub start_usec: u64,
    /// `NRestarts` and `ActiveEnterTimestampMonotonic` of each long-running check at `start`.
    pub baselines: Vec<Baseline>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    pub name: String,
    pub n_restarts: u32,
    pub active_enter_mono: u64,
}

/// What a state file holds.
#[derive(Debug, Clone, PartialEq)]
pub enum StateFile {
    Current(Box<TrialState>),
    /// Written by an engine with another state format (0 when the field is missing). Callers
    /// treat the trial as busy and leave it to its owner.
    OtherVersion(u64),
}

/// Reads a state file; `Ok(None)` when it does not exist.
pub fn read(path: &Path) -> Result<Option<StateFile>, Error> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io("read", path)(error)),
    };
    let value: serde_json::Value = serde_json::from_str(&text).map_err(Error::json(path))?;
    let version = value
        .get("state_version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    if version != u64::from(STATE_VERSION) {
        return Ok(Some(StateFile::OtherVersion(version)));
    }
    let state = serde_json::from_value(value).map_err(Error::json(path))?;
    Ok(Some(StateFile::Current(Box::new(state))))
}

/// Writes the state to a temporary file beside `path`, flushes it, and renames it over `path`,
/// so a reader sees the old or the new state, never a part.
pub fn write(path: &Path, state: &TrialState) -> Result<(), Error> {
    let temporary = temporary_path(path);
    let text = serde_json::to_vec(state).map_err(Error::json(path))?;
    let mut file = fs::File::create(&temporary).map_err(Error::io("create", &temporary))?;
    file.write_all(&text)
        .map_err(Error::io("write", &temporary))?;
    file.sync_all().map_err(Error::io("flush", &temporary))?;
    fs::rename(&temporary, path).map_err(Error::io("replace", path))
}

fn temporary_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch_dir() -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "belay-state-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn state() -> TrialState {
        TrialState {
            state_version: STATE_VERSION,
            id: "20261221T101500Z".into(),
            result: ResultKind::Started,
            goal: Goal::Switch,
            confirm: ConfirmMode::Remote,
            specialisation: None,
            parent: None,
            old: "/nix/store/o".into(),
            new: "/nix/store/n".into(),
            skip_activation: false,
            environment: vec![("NIXOS_NO_CHECK".into(), "1".into())],
            profile_had_new: false,
            phase: Phase::Checking,
            timeout: 180,
            stable_seconds: 15,
            failed_units: FailedUnits::Fail,
            failed_before: vec!["old.service".into()],
            window: Some(StabilityWindow {
                start_usec: 5,
                baselines: vec![Baseline {
                    name: "app".into(),
                    n_restarts: 1,
                    active_enter_mono: 2,
                }],
            }),
            checks: vec![],
            message: None,
            refusal: None,
        }
    }

    #[test]
    fn write_then_read_round_trips_and_leaves_no_temporary_file() {
        let dir = scratch_dir();
        let path = dir.join("state.json");
        write(&path, &state()).expect("write");
        let mut changed = state();
        changed.phase = Phase::AwaitingConfirm;
        write(&path, &changed).expect("overwrite");
        assert_eq!(
            read(&path).unwrap(),
            Some(StateFile::Current(Box::new(changed)))
        );
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["state.json"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_file_is_none() {
        let dir = scratch_dir();
        assert_eq!(read(&dir.join("state.json")).unwrap(), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn another_state_version_is_reported_not_parsed() {
        let dir = scratch_dir();
        let path = dir.join("state.json");
        fs::write(&path, r#"{"state_version":2,"anything":"else"}"#).unwrap();
        assert_eq!(read(&path).unwrap(), Some(StateFile::OtherVersion(2)));
        fs::write(&path, r#"{"id":"x"}"#).unwrap();
        assert_eq!(read(&path).unwrap(), Some(StateFile::OtherVersion(0)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_broken_file_is_an_error_naming_it() {
        let dir = scratch_dir();
        let path = dir.join("state.json");
        fs::write(&path, "{").unwrap();
        let error = read(&path).unwrap_err().to_string();
        assert!(error.starts_with(&format!("cannot parse {}: ", path.display())));
        fs::write(&path, r#"{"state_version":1}"#).unwrap();
        assert!(read(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_write_names_the_temporary_file() {
        let path = Path::new("/nonexistent-belay-dir/state.json");
        let error = write(path, &state()).unwrap_err().to_string();
        assert!(error.starts_with("cannot create /nonexistent-belay-dir/state.json.tmp: "));
    }
}
