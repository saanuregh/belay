//! Ctrl-C, `kill` and a closed terminal: SIGINT, SIGTERM and SIGHUP only set a flag, so the run can
//! tell its hosts' trials to roll back, give the terminal its echo back, remove its files, and report
//! before it exits with 130.
//!
//! The handler is installed without `SA_RESTART`, so a blocking read of the terminal (the password
//! prompt) returns `Interrupted` and the prompt can restore the terminal.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use belay_protocol::exit;
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

use crate::error::{Error, Result};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// A signal that reached belay alone, unlike the terminal's Ctrl-C.
static TERMINATED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(signal: libc::c_int) {
    if signal != libc::SIGINT {
        TERMINATED.store(true, Ordering::SeqCst);
    }
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Routes SIGINT, SIGTERM and SIGHUP to the flag without `SA_RESTART`. `nohup` keeps SIGHUP ignored.
pub fn install() -> Result<()> {
    let action = SigAction::new(
        SigHandler::Handler(on_signal),
        SaFlags::empty(),
        SigSet::empty(),
    );
    for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
        let failed = |source: nix::Error| {
            Error::failed("cannot handle Ctrl-C").with_source(std::io::Error::from(source))
        };
        // SAFETY: `on_signal` only stores to `AtomicBool`s, which is async-signal-safe.
        let before = unsafe { sigaction(signal, &action) }.map_err(failed)?;
        if signal == Signal::SIGHUP && matches!(before.handler(), SigHandler::SigIgn) {
            // SAFETY: ignoring a signal has no preconditions.
            unsafe { sigaction(signal, &before) }.map_err(failed)?;
        }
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

/// Gives SIGTERM and SIGHUP their defaults back, for a switch of this machine: they end belay, and the
/// trial goes on. Only Ctrl-C undoes it.
pub fn only_ctrl_c() -> Result<()> {
    let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
    for signal in [Signal::SIGTERM, Signal::SIGHUP] {
        let failed = |source: nix::Error| {
            Error::failed(format!("cannot reset the handler of {signal}"))
                .with_source(std::io::Error::from(source))
        };
        // SAFETY: neither the default handler nor an ignored signal has preconditions.
        let before = unsafe { sigaction(signal, &default) }.map_err(failed)?;
        if matches!(before.handler(), SigHandler::SigIgn) {
            unsafe { sigaction(signal, &before) }.map_err(failed)?;
        }
    }
    Ok(())
}

/// Whether Ctrl-Z does nothing, or stops belay as usual.
pub fn ignore_ctrl_z(on: bool) {
    let handler = if on {
        SigHandler::SigIgn
    } else {
        SigHandler::SigDfl
    };
    let action = SigAction::new(handler, SaFlags::empty(), SigSet::empty());
    // SAFETY: neither the default handler nor an ignored signal has preconditions.
    let _ = unsafe { sigaction(Signal::SIGTSTP, &action) };
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Whether belay was told to stop by a signal that its children did not get.
pub fn terminated() -> bool {
    TERMINATED.load(Ordering::SeqCst)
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
