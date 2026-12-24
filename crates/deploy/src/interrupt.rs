//! Ctrl-C and `kill`: SIGINT and SIGTERM only set a flag, so the run can tell its hosts' trials to
//! roll back, give the terminal its echo back, and report before it exits with 130.
//!
//! The handler is installed without `SA_RESTART`, so a blocking read of the terminal (the password
//! prompt) returns `Interrupted` and the prompt can restore the terminal.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use belay_protocol::exit;
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

use crate::error::{Error, Result};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Routes SIGINT and SIGTERM to the flag without `SA_RESTART`.
pub fn install() -> Result<()> {
    let action = SigAction::new(
        SigHandler::Handler(on_signal),
        SaFlags::empty(),
        SigSet::empty(),
    );
    for signal in [Signal::SIGINT, Signal::SIGTERM] {
        // SAFETY: `on_signal` only stores to an `AtomicBool`, which is async-signal-safe.
        unsafe { sigaction(signal, &action) }.map_err(|source| {
            Error::failed("cannot handle Ctrl-C").with_source(std::io::Error::from(source))
        })?;
    }
    Ok(())
}

/// Re-installs SIGINT without `SA_RESTART`. Must be called after `demand` prompts, which use
/// `signal-hook` and overwrite `SIGINT`'s flags with `SA_RESTART`.
pub fn restore_ctrl_c() {
    let action = SigAction::new(
        SigHandler::Handler(on_signal),
        SaFlags::empty(),
        SigSet::empty(),
    );
    // SAFETY: `on_signal` only stores to an `AtomicBool`, which is async-signal-safe.
    let _ = unsafe { sigaction(Signal::SIGINT, &action) };
}

/// Gives SIGTERM its default back, for a switch of this machine: it ends belay, and the trial goes
/// on. Only Ctrl-C undoes it.
pub fn only_ctrl_c() -> Result<()> {
    let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
    // SAFETY: restoring the default handler has no preconditions.
    unsafe { sigaction(Signal::SIGTERM, &default) }.map_err(|source| {
        Error::failed("cannot reset the handler of SIGTERM")
            .with_source(std::io::Error::from(source))
    })?;
    Ok(())
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// The error a step returns when the run was interrupted.
pub fn error() -> Error {
    Error::new(exit::INTERRUPTED, "interrupted")
}

/// Fails with [`error`] once the run was interrupted.
pub fn check() -> Result<()> {
    if interrupted() { Err(error()) } else { Ok(()) }
}

/// Sleeps `duration`, waking early when the run is interrupted. Returns false when interrupted.
pub fn sleep(duration: Duration) -> bool {
    let until = Instant::now() + duration;
    while !interrupted() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
    false
}
