//! Ctrl-C and `kill`: SIGINT and SIGTERM only set a flag, so the run can tell its hosts' trials to
//! roll back, give the terminal its echo back, and report before it exits with 130.
//!
//! The handler is installed without `SA_RESTART`, so a blocking read of the terminal (the password
//! prompt) returns `Interrupted` and the prompt can restore the terminal.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use belay_protocol::exit;

use crate::error::{Error, Result};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Routes SIGINT and SIGTERM to the flag.
pub fn install() -> Result<()> {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: `sigaction` is plain data; the handler only stores to an atomic, which is
        // async-signal-safe.
        let failed = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut()) != 0
        };
        if failed {
            return Err(
                Error::failed("cannot handle Ctrl-C").with_source(std::io::Error::last_os_error())
            );
        }
    }
    Ok(())
}

/// Gives SIGTERM its default back, for a switch of this machine: it ends belay, and the trial goes
/// on. Only Ctrl-C undoes it.
pub fn only_ctrl_c() -> Result<()> {
    // SAFETY: restoring a default handler has no preconditions.
    if unsafe { libc::signal(libc::SIGTERM, libc::SIG_DFL) } == libc::SIG_ERR {
        return Err(Error::failed("cannot reset the handler of SIGTERM")
            .with_source(std::io::Error::last_os_error()));
    }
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
