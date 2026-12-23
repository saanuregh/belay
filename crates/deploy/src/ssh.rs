//! The system `ssh`: argv building (pure) and a runner that feeds stdin and captures output.
//!
//! Every call carries keepalives, so a session that a switch cuts (a VPN restarting under it)
//! ends within seconds instead of hanging past a deadline. A fresh connection never joins or
//! starts a multiplexed master, so it proves that a new login works.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{ChildStdin, Command, Stdio};
use std::thread::Scope;

use crate::error::{Error, Result};

/// `ssh`'s exit status when it could not connect or the connection broke.
pub const UNREACHABLE: i32 = 255;

const OPTIONS: [&str; 6] = [
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ServerAliveInterval=5",
    "-o",
    "ServerAliveCountMax=3",
];
const FRESH: [&str; 4] = ["-o", "ControlMaster=no", "-o", "ControlPath=none"];
const UNATTENDED: [&str; 2] = ["-o", "BatchMode=yes"];

/// Where a host is reached: an address and the login user (`None` leaves it to the ssh config).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub address: String,
    pub user: Option<String>,
}

/// Whether a call may use the operator's connection sharing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    /// Whatever the ssh config says, including a shared master.
    Shared,
    /// A new connection that neither uses nor offers a shared master.
    Fresh,
    /// A fresh one that fails instead of asking for a passphrase or a host key: several at once
    /// would ask on the same terminal.
    Unattended,
}

/// Where a command's stderr goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stderr {
    /// The operator's terminal, so prompts and login URLs (a VPN's browser check) show at once.
    Inherit,
    Capture,
}

/// What a finished command printed. `code` is `None` when a signal ended it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    /// Empty unless captured.
    pub stderr: String,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// ssh could not connect, or the connection broke.
    pub fn unreachable(&self) -> bool {
        self.code == Some(UNREACHABLE)
    }

    /// The exit status in words, for messages.
    pub fn status(&self) -> String {
        match self.code {
            Some(code) => format!("exit status {code}"),
            None => "killed by a signal".to_string(),
        }
    }
}

/// Rejects an SSH destination that could be parsed as an option or split into several words.
pub fn validate_address(address: &str) -> Result<()> {
    if address.is_empty()
        || address.starts_with('-')
        || address.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(Error::usage(format!(
            "invalid SSH address `{address}`: must be non-empty, not start with `-`, and contain \
             no whitespace or control characters"
        )));
    }
    Ok(())
}

/// Rejects an SSH login user that could be parsed as an option or break URL/command syntax.
pub fn validate_user(user: &str) -> Result<()> {
    if user.is_empty()
        || user.starts_with('-')
        || user.contains('@')
        || user.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(Error::usage(format!(
            "invalid SSH user `{user}`: must be non-empty, not start with `-`, and contain no \
             `@`, whitespace or control characters"
        )));
    }
    Ok(())
}

/// `ssh <options> [-l user] -- address <remote>`, with `remote` quoted into one word for the
/// login shell, which splits it again. Putting `--` before `address` ensures an address can never
/// be parsed as an `ssh` option.
pub fn argv(target: &Target, connection: Connection, remote: &[String]) -> Vec<String> {
    let mut argv = vec!["ssh".to_string()];
    argv.extend(OPTIONS.map(str::to_string));
    if connection != Connection::Shared {
        argv.extend(FRESH.map(str::to_string));
    }
    if connection == Connection::Unattended {
        argv.extend(UNATTENDED.map(str::to_string));
    }
    if let Some(user) = &target.user {
        argv.extend(["-l".to_string(), user.clone()]);
    }
    argv.extend(["--".to_string(), target.address.clone(), quote(remote)]);
    argv
}

/// Joins words into one POSIX shell command line that splits back into the same words.
pub fn quote(words: &[String]) -> String {
    let safe =
        |character: char| character.is_ascii_alphanumeric() || "_-/.:,=@%+".contains(character);
    words
        .iter()
        .map(|word| {
            if !word.is_empty() && word.chars().all(safe) {
                word.clone()
            } else {
                format!("'{}'", word.replace('\'', r#"'"'"'"#))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The Nix store URL for the host's login. Bare IPv6 literals are bracketed for URI syntax.
pub fn store_url(target: &Target) -> String {
    let host = if is_bare_ipv6(&target.address) {
        format!("[{}]", target.address)
    } else {
        target.address.clone()
    };
    match &target.user {
        Some(user) => format!("ssh-ng://{user}@{host}"),
        None => format!("ssh-ng://{host}"),
    }
}

fn is_bare_ipv6(address: &str) -> bool {
    if address.starts_with('[') {
        return false;
    }
    let bare = address.split_once('%').map_or(address, |(addr, _)| addr);
    bare.parse::<std::net::Ipv6Addr>().is_ok()
}

/// `NIX_SSHOPTS` for Nix's own ssh: the operator's value, then the same options as [`argv`].
pub fn nix_sshopts(existing: Option<&str>) -> String {
    let ours = OPTIONS.join(" ");
    match existing.map(str::trim) {
        Some(existing) if !existing.is_empty() => format!("{existing} {ours}"),
        _ => ours,
    }
}

/// Runs one remote command whose answer the run needs. A failed connection is an `Ok` output
/// with [`UNREACHABLE`]; only a missing `ssh` is an error.
///
/// The terminal's Ctrl-C reaches every process of its foreground group, so ssh ignores SIGINT
/// (OpenSSH keeps an ignored SIGINT ignored): the remote command (a trial's `start`) runs to its
/// end, and the run, which saw the Ctrl-C, decides what to undo. ssh stays in the terminal's
/// process group, so its own prompts (a passphrase, a host key) still reach the terminal.
pub fn run(
    target: &Target,
    connection: Connection,
    remote: &[String],
    stdin: Option<&[u8]>,
    stderr: Stderr,
) -> Result<Output> {
    let argv = argv(target, connection, remote);
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    // SAFETY: only `signal`, which is async-signal-safe, runs between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::signal(libc::SIGINT, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    capture(command, "ssh", stdin, stderr)
}

/// Which of a command's outputs a chunk came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Runs one remote command, handing its output to `sink` as it arrives. Returns its exit status,
/// [`UNREACHABLE`] when ssh could not connect, or `None` when a signal ended it. Unlike [`run`],
/// the terminal's Ctrl-C ends it: `belay exec` streams commands the operator may want to stop.
pub fn stream(
    target: &Target,
    connection: Connection,
    remote: &[String],
    stdin: Option<&[u8]>,
    sink: &(dyn Fn(Stream, &[u8]) + Sync),
) -> Result<Option<i32>> {
    let argv = argv(target, connection, remote);
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(stdin_for(stdin))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| Error::failed("cannot run `ssh`").with_source(source))?;
    let input = child.stdin.take();
    let out = child.stdout.take();
    let err = child.stderr.take();
    let forward = |pipe: Option<&mut dyn Read>, stream: Stream| -> std::io::Result<()> {
        let Some(pipe) = pipe else { return Ok(()) };
        let mut buffer = [0u8; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(count) => sink(stream, &buffer[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    };
    let read = std::thread::scope(|scope| {
        feed(scope, input, stdin, "ssh");
        let errors = scope.spawn(move || {
            let mut err = err;
            forward(
                err.as_mut().map(|pipe| pipe as &mut dyn Read),
                Stream::Stderr,
            )
        });
        let mut out = out;
        let read = forward(
            out.as_mut().map(|pipe| pipe as &mut dyn Read),
            Stream::Stdout,
        );
        let errors = errors
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        read.and(errors)
    });
    let status = child
        .wait()
        .map_err(|source| Error::failed("waiting for `ssh` failed").with_source(source))?;
    read.map_err(|source| Error::failed("reading `ssh`'s output failed").with_source(source))?;
    Ok(status.code())
}

/// Runs `command`, writing `stdin` (or nothing) to it and capturing stdout, and stderr when
/// asked. `label` names the program in errors.
pub fn capture(
    mut command: Command,
    label: &str,
    stdin: Option<&[u8]>,
    stderr: Stderr,
) -> Result<Output> {
    command
        .stdin(stdin_for(stdin))
        .stdout(Stdio::piped())
        .stderr(match stderr {
            Stderr::Inherit => Stdio::inherit(),
            Stderr::Capture => Stdio::piped(),
        });
    let mut child = command
        .spawn()
        .map_err(|source| Error::failed(format!("cannot run `{label}`")).with_source(source))?;
    let input = child.stdin.take();
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let (stdout, stderr) = std::thread::scope(|scope| {
        feed(scope, input, stdin, label);
        let errors = scope.spawn(move || read_all(err.as_mut()));
        let stdout = read_all(out.as_mut());
        let stderr = errors
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (stdout, stderr)
    });
    let status = child.wait().map_err(|source| {
        Error::failed(format!("waiting for `{label}` failed")).with_source(source)
    })?;
    let read_failed =
        |source| Error::failed(format!("reading `{label}`'s output failed")).with_source(source);
    Ok(Output {
        code: status.code(),
        stdout: stdout.map_err(read_failed)?,
        stderr: stderr.map_err(read_failed)?,
    })
}

/// A pipe when there is input to write, else nothing.
fn stdin_for(stdin: Option<&[u8]>) -> Stdio {
    if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    }
}

/// Writes `bytes` to the child's stdin from its own thread. A program that exits without reading
/// its input closes the pipe; that is its business, and its exit status tells what happened.
fn feed<'scope, 'env>(
    scope: &'scope Scope<'scope, 'env>,
    pipe: Option<ChildStdin>,
    bytes: Option<&'env [u8]>,
    label: &'env str,
) {
    if let (Some(mut pipe), Some(bytes)) = (pipe, bytes) {
        scope.spawn(move || {
            if let Err(error) = pipe.write_all(bytes)
                && error.kind() != std::io::ErrorKind::BrokenPipe
            {
                eprintln!("belay: writing to `{label}`'s stdin failed: {error}");
            }
        });
    }
}

fn read_all(pipe: Option<&mut impl Read>) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        pipe.read_to_end(&mut bytes)?;
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests;
