//! The run's hosts and their way to root, shared by the threads that drive hosts and by the
//! hooks' `belay exec` requests (`exec.rs`).
//!
//! A host becomes available once the run reached it, and available as root once its credentials
//! are settled; its password is dropped after its `afterHost` hooks.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::child::{Output, Stderr};
use crate::error::{Error, Result};
use crate::ssh::{self, Connection, Stream, Target};
use crate::sudo::{self, Credentials, Secret};

#[derive(Debug, Default)]
pub struct Session {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    targets: BTreeMap<String, Target>,
    credentials: Option<Credentials>,
    finished: BTreeSet<String>,
}

/// A remote command ready to run: where, what, and its stdin (which holds the password).
struct Prepared {
    target: Target,
    remote: Vec<String>,
    stdin: Option<Secret>,
}

impl Session {
    fn state(&self) -> MutexGuard<'_, State> {
        // A panic in another thread leaves the maps consistent; keep going.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records where a host was reached; every later call uses this address and login.
    pub fn reached(&self, host: &str, target: Target) {
        self.state().targets.insert(host.to_string(), target);
    }

    pub fn set_credentials(&self, credentials: Credentials) {
        self.state().credentials = Some(credentials);
    }

    /// Drops a host's password: nothing runs as root on it any more in this run.
    pub fn finish(&self, host: &str) {
        let mut state = self.state();
        if let Some(credentials) = state.credentials.as_mut() {
            credentials.forget(host);
        }
        state.finished.insert(host.to_string());
    }

    fn prepare(&self, host: &str, argv: &[String], root: bool) -> Result<Prepared> {
        let state = self.state();
        let Some(target) = state.targets.get(host).cloned() else {
            return Err(Error::refused(format!(
                "{host} is not available in this session yet: belay has not reached it at this \
                 point of the run"
            )));
        };
        if !root {
            return Ok(Prepared {
                target,
                remote: argv.to_vec(),
                stdin: None,
            });
        }
        let access = state
            .credentials
            .as_ref()
            .and_then(|credentials| credentials.access(host));
        let Some(access) = access else {
            let why = if state.finished.contains(host) {
                "its sudo password was dropped after its afterHost hooks"
            } else {
                "its sudo access is not settled at this point of the run"
            };
            return Err(Error::refused(format!(
                "root on {host} is not available in this session: {why}"
            )));
        };
        let (remote, stdin) = sudo::privileged(access, argv, b"");
        Ok(Prepared {
            target,
            remote,
            stdin,
        })
    }

    /// Runs `argv` on the host, as root when `root`, capturing its output.
    pub fn run(
        &self,
        host: &str,
        connection: Connection,
        argv: &[String],
        root: bool,
        stderr: Stderr,
    ) -> Result<Output> {
        let prepared = self.prepare(host, argv, root)?;
        ssh::run(
            &prepared.target,
            connection,
            &prepared.remote,
            prepared.stdin.as_ref().map(Secret::as_bytes),
            stderr,
        )
    }

    /// Runs `argv` on the host, as root when `root`, handing its output to `sink` as it arrives,
    /// until it ends or `stop` is set.
    pub fn stream(
        &self,
        host: &str,
        argv: &[String],
        root: bool,
        sink: &(dyn Fn(Stream, &[u8]) + Sync),
        stop: Option<&AtomicBool>,
    ) -> Result<Option<i32>> {
        let prepared = self.prepare(host, argv, root)?;
        ssh::stream(
            &prepared.target,
            Connection::Shared,
            &prepared.remote,
            prepared.stdin.as_ref().map(Secret::as_bytes),
            sink,
            stop,
        )
    }
}
