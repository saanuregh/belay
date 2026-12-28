//! Ctrl-C, `kill` and a closed terminal: SIGINT, SIGTERM and SIGHUP only set a flag, so the run can
//! tell its hosts' trials to roll back, give the terminal its echo back, remove its files, and report
//! before it exits with 130. A second Ctrl-C does not wait for any of that: it wakes a thread that ends
//! belay at once.
//!
//! The handler is installed without `SA_RESTART`, so a blocking read of the terminal (the password
//! prompt) returns `Interrupted` and the prompt can restore the terminal.

use std::io::{PipeReader, Read};
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::time::{Duration, Instant};

use belay_protocol::exit;
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

use crate::error::{Error, Result};
use crate::ui::PATIENCE;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// A signal that reached belay alone, unlike the terminal's Ctrl-C.
static TERMINATED: AtomicBool = AtomicBool::new(false);

/// When the first signal came, in milliseconds of the monotonic clock; 0 before that.
static FIRST: AtomicI64 = AtomicI64::new(0);

/// A Ctrl-C this soon after the first signal is the same one: a double press.
const SAME_PRESS_MS: i64 = 1000;

/// Where the handler writes to wake the thread that ends belay; -1 before [`on_second`].
static WAKE: AtomicI32 = AtomicI32::new(-1);

/// Another program answers the second Ctrl-C.
static ELSEWHERE: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(signal: libc::c_int) {
    if signal != libc::SIGINT {
        TERMINATED.store(true, Ordering::SeqCst);
    }
    INTERRUPTED.store(true, Ordering::SeqCst);
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_gettime` and `write` are async-signal-safe, and errno is put back for the code that
    // the signal interrupted.
    unsafe {
        let errno = *libc::__errno_location();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now);
        let now = now.tv_sec * 1000 + now.tv_nsec / 1_000_000;
        let first = FIRST.compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst);
        let again = first.is_err_and(|first| now - first >= SAME_PRESS_MS);
        let wake = WAKE.load(Ordering::SeqCst);
        if again && signal == libc::SIGINT && wake >= 0 {
            libc::write(wake, [1u8].as_ptr().cast(), 1);
        }
        *libc::__errno_location() = errno;
    }
}

/// Runs `leave`, which is to end belay, at the first Ctrl-C that comes a moment after another signal. It
/// has a thread of its own, because every other may be waiting for a host. Where another program answers
/// that Ctrl-C, belay ends with it, or runs `give_up` once its stdout or stderr is stuck.
pub fn on_second(
    leave: impl FnOnce() + Send + 'static,
    give_up: impl FnOnce() + Send + 'static,
) -> Result<()> {
    let failed = |source: std::io::Error| Error::failed("cannot handle Ctrl-C").with_source(source);
    let (mut woken, wake) = std::io::pipe().map_err(failed)?;
    std::thread::Builder::new()
        .spawn(move || {
            // The signals are for the threads whose reads they end, such as the password prompt's.
            let _ = SigSet::all().thread_block();
            if !wait_for_byte(&mut woken) {
                return;
            }
            if !ELSEWHERE.load(Ordering::SeqCst) {
                return leave();
            }
            let outputs = [libc::STDOUT_FILENO, libc::STDERR_FILENO];
            while outputs.iter().all(|&fd| takes_output(fd, PATIENCE)) {
                std::thread::sleep(PATIENCE);
            }
            give_up();
        })
        .map_err(failed)?;
    WAKE.store(wake.into_raw_fd(), Ordering::SeqCst);
    Ok(())
}

fn wait_for_byte(pipe: &mut PipeReader) -> bool {
    pipe.read_exact(&mut [0]).is_ok()
}

/// From now on the program that belay waits for answers a second Ctrl-C, and belay ends with it.
pub fn leave_second_to_child() {
    ELSEWHERE.store(true, Ordering::SeqCst);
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
        // SAFETY: `on_signal` does only what is async-signal-safe.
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
    // SAFETY: `on_signal` does only what is async-signal-safe.
    let _ = unsafe { sigaction(Signal::SIGINT, &action) };
}

/// The terminal's cursor, which live rows hide.
const SHOW_CURSOR: &[u8] = b"\x1b[?25h";

/// Whether `fd` takes output, now or `within` that time. Safe in a signal handler.
fn takes_output(fd: libc::c_int, within: Duration) -> bool {
    let mut output = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    let within = libc::c_int::try_from(within.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: `output` is one valid pollfd.
    let ready = unsafe { libc::poll(&raw mut output, 1, within) };
    ready == 1 && output.revents & libc::POLLOUT != 0
}

/// Ends belay as the signal does by default, with the cursor back when the terminal takes it at once. One
/// that Ctrl-S or a stalled SSH connection holds up does not.
extern "C" fn on_end(signal: libc::c_int) {
    let drawing = crate::ui::progress::is_active();
    // SAFETY: `signal`, `poll`, `write` and `raise` are async-signal-safe. This thread holds the signal back
    // until this returns.
    unsafe {
        // First, so that another signal ends belay should the write wait after all.
        libc::signal(signal, libc::SIG_DFL);
        if drawing && takes_output(libc::STDERR_FILENO, Duration::ZERO) {
            libc::write(
                libc::STDERR_FILENO,
                SHOW_CURSOR.as_ptr().cast(),
                SHOW_CURSOR.len(),
            );
        }
        libc::raise(signal);
    }
}

/// Lets SIGTERM and SIGHUP end belay at once, for a switch of this machine, whose trial goes on. Only
/// Ctrl-C undoes it.
pub fn only_ctrl_c() -> Result<()> {
    let end = SigAction::new(
        SigHandler::Handler(on_end),
        SaFlags::empty(),
        SigSet::empty(),
    );
    for signal in [Signal::SIGTERM, Signal::SIGHUP] {
        let failed = |source: nix::Error| {
            Error::failed(format!("cannot reset the handler of {signal}"))
                .with_source(std::io::Error::from(source))
        };
        // SAFETY: `on_end` does only what is async-signal-safe, and an ignored signal has no preconditions.
        let before = unsafe { sigaction(signal, &end) }.map_err(failed)?;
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
