//! Running a program: its input, its output until it ends, how long it may take, and what happens to
//! it when belay is told to stop.
//!
//! The end is the program's own, not that of its output: a process it leaves in the background may
//! hold the pipes open for as long as it likes.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::Scope;
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

use crate::error::{Error, Result};
use crate::interrupt;
use crate::ui::{self, errln, notice};

/// How often a program that is waited for is looked at.
const LOOK: Duration = Duration::from_millis(50);

/// Where a program's stderr goes.
#[derive(Clone, Copy)]
pub enum Stderr<'a> {
    /// The operator's terminal itself, for a local program that draws there.
    Inherit,
    /// The operator's terminal line by line as it comes, without escape sequences, and with this name
    /// before each line when several write at once. It is captured too.
    Forward(Option<&'a str>),
    /// This function, as it comes. It is captured too.
    To(&'a (dyn Fn(&[u8]) + Sync)),
    /// This function, line by line, without escape sequences. It is captured too.
    Lines(&'a (dyn Fn(&str) + Sync)),
    Capture,
}

/// What a finished program printed. `code` is `None` when a signal ended it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    /// Empty when inherited; otherwise without escape sequences, because it ends up in messages.
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// The exit status in words, for messages.
    pub fn status(&self) -> String {
        match self.code {
            Some(code) => format!("exit status {code}"),
            None => "killed by a signal".to_string(),
        }
    }
}

/// What may end a program before it ends itself.
#[derive(Debug, Clone, Copy)]
pub struct Limits<'a> {
    /// Killed at this moment.
    pub until: Option<Instant>,
    /// Whether SIGTERM or a closed terminal, which reach belay alone, are passed on. A step on a host
    /// runs to its end instead, so belay knows what to undo.
    pub stops_with_belay: bool,
    /// Told to stop once this is set.
    pub stop: Option<&'a AtomicBool>,
    /// Whether belay was told to stop before the program started. What starts after that is part of
    /// ending well, such as a hook that cleans up. So make these limits before the program.
    pub after_the_end: bool,
}

impl Default for Limits<'_> {
    fn default() -> Self {
        Limits {
            until: None,
            stops_with_belay: true,
            stop: None,
            after_the_end: interrupt::terminated(),
        }
    }
}

/// Waits for `child` to end, within `limits`. The flag says that it was killed at the time limit.
pub fn wait(child: &mut Child, limits: Limits) -> std::io::Result<(ExitStatus, bool)> {
    if limits.until.is_none() && !limits.stops_with_belay && limits.stop.is_none() {
        return Ok((child.wait()?, false));
    }
    let mut pause = Duration::from_millis(1);
    let mut told = false;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status, false));
        }
        if limits.until.is_some_and(|until| Instant::now() >= until) {
            child.kill()?;
            return Ok((child.wait()?, true));
        }
        let stopped = limits.stop.is_some_and(|stop| stop.load(Ordering::Acquire))
            || (limits.stops_with_belay && !limits.after_the_end && interrupt::terminated());
        if stopped && !told {
            told = true;
            if let Ok(pid) = i32::try_from(child.id()) {
                // It may have ended by now.
                let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
            }
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(LOOK);
    }
}

/// Hands what [`UntilEnded`] reads from `pipe` to `sink`.
pub fn drain(
    pipe: &mut (impl Read + AsFd),
    ended: &AtomicBool,
    mut sink: impl FnMut(&[u8]),
) -> std::io::Result<()> {
    let mut buffer = [0u8; 8192];
    let mut pipe = UntilEnded::new(pipe, ended);
    loop {
        match pipe.read(&mut buffer)? {
            0 => return Ok(()),
            count => sink(&buffer[..count]),
        }
    }
}

/// A program's output, which is over once the pipe closes, or once `ended` says that the program is gone
/// and what it wrote is read. What something it left behind writes later is not its output.
pub struct UntilEnded<'a, P> {
    pipe: &'a mut P,
    ended: &'a AtomicBool,
    /// What was in the pipe when the program had ended.
    left: Option<usize>,
}

impl<'a, P: Read + AsFd> UntilEnded<'a, P> {
    pub fn new(pipe: &'a mut P, ended: &'a AtomicBool) -> Self {
        UntilEnded {
            pipe,
            ended,
            left: None,
        }
    }
}

impl<P: Read + AsFd> Read for UntilEnded<'_, P> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let wait = PollTimeout::try_from(LOOK).unwrap_or(PollTimeout::ZERO);
        loop {
            if self.left.is_none() {
                if self.ended.load(Ordering::Acquire) {
                    self.left = Some(waiting_in(self.pipe)?);
                } else {
                    let looked_at = &mut [PollFd::new(self.pipe.as_fd(), PollFlags::POLLIN)];
                    match poll(looked_at, wait) {
                        Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
                        Ok(_) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            let most = self.left.unwrap_or(buffer.len()).min(buffer.len());
            match self.pipe.read(&mut buffer[..most]) {
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Ok(count) => {
                    self.left = self.left.map(|left| left - count);
                    return Ok(count);
                }
                failed => return failed,
            }
        }
    }
}

/// How many bytes can be read from `pipe` now.
fn waiting_in(pipe: &impl AsFd) -> std::io::Result<usize> {
    let mut count: libc::c_int = 0;
    // SAFETY: FIONREAD writes one int, and the descriptor is open while `pipe` is borrowed.
    let asked = unsafe { libc::ioctl(pipe.as_fd().as_raw_fd(), libc::FIONREAD, &raw mut count) };
    if asked == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(usize::try_from(count).unwrap_or(0))
}

/// [`drain`], a line at a time, without the line ends.
pub fn drain_lines(
    pipe: &mut (impl Read + AsFd),
    ended: &AtomicBool,
    mut sink: impl FnMut(&str),
) -> std::io::Result<()> {
    let mut rest: Vec<u8> = Vec::new();
    let drained = drain(pipe, ended, |bytes| {
        rest.extend_from_slice(bytes);
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = rest.drain(..=end).collect();
            sink(&String::from_utf8_lossy(&line[..end]));
        }
    });
    if !rest.is_empty() {
        sink(&String::from_utf8_lossy(&rest));
    }
    drained
}

/// Runs `command`, writing `stdin` (or nothing) to it and capturing stdout. `label` names the program
/// in errors.
pub fn capture(
    command: Command,
    label: &str,
    stdin: Option<&[u8]>,
    stderr: Stderr,
) -> Result<Output> {
    capture_within(command, label, stdin, stderr, Limits::default())
}

/// [`capture`], within `limits`. Running out of time is an error.
pub fn capture_within(
    mut command: Command,
    label: &str,
    stdin: Option<&[u8]>,
    stderr: Stderr,
    limits: Limits,
) -> Result<Output> {
    command
        .stdin(stdin_for(stdin))
        .stdout(Stdio::piped())
        .stderr(match stderr {
            Stderr::Inherit => Stdio::inherit(),
            Stderr::Forward(_) | Stderr::To(_) | Stderr::Lines(_) | Stderr::Capture => {
                Stdio::piped()
            }
        });
    let mut child = command
        .spawn()
        .map_err(|source| Error::failed(format!("cannot run `{label}`")).with_source(source))?;
    let input = child.stdin.take();
    let out = child.stdout.take();
    let err = child.stderr.take();
    let ended = AtomicBool::new(false);
    let (waited, stdout, errors) = std::thread::scope(|scope| {
        feed(scope, input, stdin, label);
        let errors = scope.spawn(|| -> std::io::Result<String> {
            let mut text = String::new();
            let Some(mut pipe) = err else {
                return Ok(text);
            };
            if let Stderr::To(listen) = stderr {
                let mut bytes = Vec::new();
                drain(&mut pipe, &ended, |chunk| {
                    listen(chunk);
                    bytes.extend_from_slice(chunk);
                })?;
                text = ui::plain_text(&String::from_utf8_lossy(&bytes));
            } else {
                drain_lines(&mut pipe, &ended, |line| {
                    let line = ui::plain_text(line);
                    match stderr {
                        Stderr::Forward(Some(name)) => errln!("{name} | {line}"),
                        Stderr::Forward(None) => errln!("{line}"),
                        Stderr::Lines(listen) => listen(&line),
                        Stderr::Inherit | Stderr::To(_) | Stderr::Capture => {}
                    }
                    text.push_str(&line);
                    text.push('\n');
                })?;
            }
            Ok(text)
        });
        let stdout = scope.spawn(|| -> std::io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = out {
                drain(&mut pipe, &ended, |chunk| bytes.extend_from_slice(chunk))?;
            }
            Ok(bytes)
        });
        let waited = wait(&mut child, limits);
        ended.store(true, Ordering::Release);
        (waited, joined(stdout), joined(errors))
    });
    let (status, timed_out) = waited.map_err(|source| {
        Error::failed(format!("waiting for `{label}` failed")).with_source(source)
    })?;
    if timed_out {
        return Err(Error::failed(format!(
            "`{label}` did not end in time and was stopped"
        )));
    }
    let read_failed =
        |source| Error::failed(format!("reading `{label}`'s output failed")).with_source(source);
    Ok(Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&stdout.map_err(read_failed)?).into_owned(),
        stderr: errors.map_err(read_failed)?,
    })
}

/// The result of a thread, whose panic goes on in this one.
pub fn joined<T>(thread: std::thread::ScopedJoinHandle<'_, T>) -> T {
    thread
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// A pipe when there is input to write, else nothing.
pub fn stdin_for(stdin: Option<&[u8]>) -> Stdio {
    if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    }
}

/// Writes `bytes` to the child's stdin from its own thread. A program that exits without reading
/// its input closes the pipe; that is its business, and its exit status tells what happened.
pub fn feed<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    pipe: Option<ChildStdin>,
    bytes: Option<&'env [u8]>,
    label: &'env str,
) {
    if let (Some(mut pipe), Some(bytes)) = (pipe, bytes) {
        scope.spawn(move || {
            if let Err(error) = pipe.write_all(bytes)
                && error.kind() != ErrorKind::BrokenPipe
            {
                notice!(
                    Warning,
                    None,
                    "writing to `{label}`'s stdin failed: {error}"
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_reader_gets_all_that_a_program_wrote() {
        let mut child = Command::new("sh")
            .args(["-c", "head -c 60000 /dev/zero; (sleep 2; echo late) &"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let ended = AtomicBool::new(false);
        let mut read = 0;
        std::thread::scope(|scope| {
            let mut pipe = child.stdout.take().unwrap();
            // A pipe may be too small for all of it, so the program ends only while it is read.
            scope.spawn(|| {
                child.wait().unwrap();
                ended.store(true, Ordering::Release);
            });
            drain(&mut pipe, &ended, |bytes| {
                if read == 0 {
                    std::thread::sleep(Duration::from_millis(1200));
                }
                read += bytes.len();
            })
            .unwrap();
        });
        assert_eq!(read, 60_000, "and nothing of what it left behind");
    }

    fn sh(script: &str, limits: Limits) -> (Result<Output>, Duration) {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let started = Instant::now();
        let output = capture_within(command, "sh", Some(b"in\n"), Stderr::Capture, limits);
        (output, started.elapsed())
    }

    #[test]
    fn the_program_ends_the_wait_and_not_what_it_leaves_behind() {
        let (output, took) = sh(
            "read -r word; echo \"$word\"; echo err >&2; sleep 20 & exit 3",
            Limits::default(),
        );
        let output = output.unwrap();
        assert_eq!(
            (output.code, output.stdout.as_str(), output.stderr.as_str()),
            (Some(3), "in\n", "err\n")
        );
        assert!(took < Duration::from_secs(10), "{took:?}");
        // All of a large output arrives, although the program is long gone.
        let (output, _) = sh("head -c 300000 /dev/zero; sleep 20 &", Limits::default());
        assert_eq!(output.unwrap().stdout.len(), 300_000);
    }

    #[test]
    fn a_program_may_leave_its_input_unread() {
        let big = vec![b'x'; 1 << 20];
        let output = capture(Command::new("true"), "true", Some(&big), Stderr::Capture).unwrap();
        assert!(output.success());
    }

    #[test]
    fn a_program_is_stopped_at_its_time_limit() {
        let limits = Limits {
            until: Some(Instant::now() + Duration::from_millis(200)),
            ..Limits::default()
        };
        let (output, took) = sh("exec sleep 20", limits);
        assert!(output.unwrap_err().to_string().contains("in time"));
        assert!(took < Duration::from_secs(10), "{took:?}");
    }
}
