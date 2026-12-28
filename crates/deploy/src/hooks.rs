//! The operator's hooks: programs from the settings, run at five points of a deploy with one JSON
//! object on stdin. Each hook gets `BELAY_RUN_DIR`, a directory private to the run, and
//! `BELAY_SESSION`, its own end of a socket pair through which `belay exec` reaches the run's
//! hosts (`exec.rs`). No secret is handed to a hook.
//!
//! A hook's output goes to stderr, each line prefixed with the hook's name. A failing `beforeRun`
//! hook refuses the run, a failing `beforeBuild` or `beforeActivate` hook refuses its host, and a
//! failing `afterHost` or `afterRun` hook is a warning.

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use belay_protocol::exit;
use serde::Serialize;
use serde_json::json;
use strum::IntoStaticStr;
use tempfile::TempDir;

use crate::child::{self, Limits};
use crate::error::{Error, Result};
use crate::exec;
use crate::interrupt;
use crate::inventory::Host;
use crate::programs::Programs;
use crate::session::Session;
use crate::settings::{Hook, Hooks};
use crate::snapshot::Snapshot;
use crate::ui::{self, errln, notice};

/// The environment variable that names the run's private directory.
pub const RUN_DIR_ENV: &str = "BELAY_RUN_DIR";
/// The name in it that belay keeps for itself.
pub const OWN: &str = ".belay";

#[derive(Debug, Clone, Copy, PartialEq, Eq, IntoStaticStr)]
#[strum(serialize_all = "camelCase")]
pub enum Point {
    BeforeRun,
    BeforeBuild,
    BeforeActivate,
    AfterHost,
    AfterRun,
}

impl Point {
    pub fn name(self) -> &'static str {
        self.into()
    }

    fn hooks(self, hooks: &Hooks) -> &BTreeMap<String, Hook> {
        match self {
            Point::BeforeRun => &hooks.before_run,
            Point::BeforeBuild => &hooks.before_build,
            Point::BeforeActivate => &hooks.before_activate,
            Point::AfterHost => &hooks.after_host,
            Point::AfterRun => &hooks.after_run,
        }
    }

    /// A failing hook before a change stops; one after it only warns.
    fn stops(self) -> bool {
        matches!(
            self,
            Point::BeforeRun | Point::BeforeBuild | Point::BeforeActivate
        )
    }
}

/// The host part of a hook's input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookHost {
    pub name: String,
    pub address: String,
    pub user: Option<String>,
    pub system: String,
    pub tags: Vec<String>,
    pub wave: i64,
}

impl HookHost {
    pub fn new(host: &Host, address: &str) -> HookHost {
        HookHost {
            name: host.name.clone(),
            address: address.to_string(),
            user: host.deploy.user.clone(),
            system: host.system.clone(),
            tags: host.deploy.tags.clone(),
            wave: host.deploy.wave,
        }
    }
}

/// What every hook of one run shares.
pub struct Runner<'a> {
    pub hooks: &'a Hooks,
    pub programs: &'a Programs,
    /// The commit being deployed, when `beforeBuild` hooks may change only what they declare.
    pub snapshot: Option<&'a Snapshot>,
    pub session: &'a Session,
    pub run_dir: &'a RunDir,
    pub run_id: &'a str,
    /// Every selected host, in wave order.
    pub hosts: &'a [String],
    /// Held while a hook runs, so hooks run one at a time, also for hosts driven in parallel.
    pub one_at_a_time: Mutex<()>,
}

impl Runner<'_> {
    /// The JSON object a hook reads on stdin.
    pub fn input(
        &self,
        point: Point,
        host: Option<&HookHost>,
        new: Option<&str>,
        outcome: Option<serde_json::Value>,
    ) -> serde_json::Value {
        json!({
            "version": 1,
            "point": point.name(),
            "run": {"id": self.run_id, "hosts": self.hosts},
            "host": host,
            "new": new,
            "outcome": outcome,
        })
    }

    /// Runs the hooks at `point` in name order. Before a change, the first failure stops and is
    /// returned, as the interruption when belay was told to stop, which ends hooks too; after one,
    /// every hook runs and failures are printed as warnings.
    pub fn run(
        &self,
        point: Point,
        host: Option<&HookHost>,
        new: Option<&str>,
        outcome: Option<serde_json::Value>,
    ) -> Result<()> {
        let input = self.input(point, host, new, outcome).to_string();
        let on = host.map_or_else(String::new, |host| format!(" for {}", host.name));
        for (name, hook) in point.hooks(self.hooks) {
            let run = || self.run_one(point, name, &hook.command, &input);
            let ran = match self.snapshot {
                Some(snapshot) if point == Point::BeforeBuild => {
                    snapshot.around(&hook.may_change, run)
                }
                _ => run(),
            };
            let Err(error) = ran else {
                continue;
            };
            if point.stops() && error.exit == exit::INTERRUPTED {
                return Err(error);
            }
            let error = Error::refused(format!("the {} hook `{name}`{on} failed", point.name()))
                .with_source(error);
            if point.stops() && interrupt::interrupted() {
                notice!(Error, None, "{error}");
                return Err(interrupt::error());
            }
            if point.stops() {
                return Err(error);
            }
            notice!(Warning, None, "warning: {error}");
        }
        Ok(())
    }

    fn run_one(&self, point: Point, name: &str, argv: &[String], input: &str) -> Result<()> {
        let _turn = self
            .one_at_a_time
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Another host's hook may have had its turn when belay was told to stop.
        if point.stops() {
            interrupt::check()?;
        }
        let _pause = crate::ui::progress::PauseGuard::acquire();
        let (program, arguments) = argv
            .split_first()
            .ok_or_else(|| Error::failed("its command is empty"))?;
        let (ours, theirs) = UnixStream::pair()
            .map_err(|source| Error::failed("cannot open its session").with_source(source))?;
        let theirs_fd = theirs.as_raw_fd();
        let mut command = self.programs.command(program);
        command
            .args(arguments)
            .env(exec::ENV, theirs_fd.to_string())
            .env(RUN_DIR_ENV, &self.run_dir.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // SAFETY: only `fcntl`, which is async-signal-safe, runs between fork and exec. It
        // lets the hook inherit its end of the session; every other child of this process
        // does not.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(theirs_fd, libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let limits = Limits::default();
        let mut child = command.spawn().map_err(|source| {
            Error::failed(format!("cannot run `{program}`")).with_source(source)
        })?;
        drop(theirs);
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let shutdown = ours.try_clone();
        let ended = AtomicBool::new(false);
        let label = format!("[{name}]");
        let (status, _) = std::thread::scope(|scope| {
            let session = self.session;
            scope.spawn(|| exec::serve(session, ours, &ended));
            scope.spawn(move || {
                if let Some(mut stdin) = stdin
                    && let Err(error) = stdin.write_all(input.as_bytes())
                    && error.kind() != std::io::ErrorKind::BrokenPipe
                {
                    notice!(
                        Warning,
                        None,
                        "writing the {name} hook's input failed: {error}"
                    );
                }
            });
            scope.spawn(|| prefix_lines(&label, stderr, &ended));
            scope.spawn(|| prefix_lines(&label, stdout, &ended));
            let status = child::wait(&mut child, limits);
            ended.store(true, Ordering::Release);
            // A process the hook left behind may hold the session open; stop serving it.
            if let Ok(socket) = &shutdown {
                let _ = socket.shutdown(Shutdown::Both);
            }
            status
        })
        .map_err(|source| {
            Error::failed(format!("waiting for `{program}` failed")).with_source(source)
        })?;
        if status.success() {
            Ok(())
        } else {
            Err(Error::failed(format!("`{program}` ended with {status}")))
        }
    }
}

/// Copies a hook's output to stderr, line by line after its `label`, until the hook `ended`.
fn prefix_lines(label: &str, pipe: Option<impl Read + AsFd>, ended: &AtomicBool) {
    let Some(mut pipe) = pipe else { return };
    if let Err(error) = child::drain_lines(&mut pipe, ended, |line| {
        errln!("{label} {}", ui::plain_text(line));
    }) {
        notice!(
            Warning,
            None,
            "reading the output of the hook {label} failed: {error}"
        );
    }
}

/// The run's private directory (mode 0700), removed with everything in it when dropped. Hooks may use
/// any name in it but [`OWN`], which holds belay's own files.
#[derive(Debug)]
pub struct RunDir {
    _dir: TempDir,
    pub path: PathBuf,
}

/// Every run directory of this process, for [`RunDir::remove_all`].
static RUN_DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

impl RunDir {
    pub fn create(id: &str) -> Result<RunDir> {
        let dir = tempfile::Builder::new()
            .prefix(&format!("belay-{id}-"))
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .map_err(|source| {
                Error::failed("cannot create the run directory").with_source(source)
            })?;
        let path = dir.path().to_path_buf();
        let known = || RUN_DIRS.lock().unwrap_or_else(PoisonError::into_inner);
        known().push(path.clone());
        let own = path.join(OWN);
        std::fs::create_dir(&own).map_err(|source| {
            Error::failed(format!("cannot create {}", own.display())).with_source(source)
        })?;
        Ok(RunDir { _dir: dir, path })
    }

    /// Removes them without a drop, for a process that ends in the middle, also where its terminal takes no
    /// output.
    pub fn remove_all() {
        let dirs = RUN_DIRS.lock().unwrap_or_else(PoisonError::into_inner);
        for dir in dirs.iter().filter(|dir| dir.exists()) {
            if let Err(error) = std::fs::remove_dir_all(dir) {
                let kept = format!("cannot remove {}: {error}", dir.display());
                ui::patiently(move || notice!(Warning, None, "{kept}"));
            }
        }
    }

    /// The folder of belay's own files.
    pub fn own(&self) -> PathBuf {
        self.path.join(OWN)
    }
}

/// A run ID from the current UTC time, e.g. `20261221T101500Z`.
pub fn run_id() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    belay_protocol::units::utc_stamp(seconds)
}

#[cfg(test)]
mod tests;
