//! The system `ssh`: argv building (pure) and a runner that feeds stdin and captures output.
//!
//! Every call carries keepalives, so a session that a switch cuts (a VPN restarting under it)
//! ends within seconds instead of hanging past a deadline; only a run's first login may take
//! [`LOGIN_WAIT`]. A fresh connection never joins or starts a multiplexed master, so it proves that
//! a new login works.

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::child::{self, Limits, Output, Stderr};
use crate::error::{Error, Result};

/// `ssh`'s exit status when it could not connect or the connection broke.
pub const UNREACHABLE: i32 = 255;

/// How long a login may take when the server holds it open until the operator has done something
/// elsewhere, such as approving it in a browser. OpenSSH counts the time until it is logged in
/// against the keepalive limits.
pub const LOGIN_WAIT: Duration = Duration::from_secs(120);

const KEEPALIVE_SECONDS: u64 = 5;
/// Keepalives without an answer after which the connection counts as broken.
const KEEPALIVES: u64 = 3;

fn options(keepalives: u64) -> [String; 6] {
    [
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        format!("ServerAliveInterval={KEEPALIVE_SECONDS}"),
        "-o".to_string(),
        format!("ServerAliveCountMax={keepalives}"),
    ]
}

const FRESH: [&str; 4] = ["-o", "ControlMaster=no", "-o", "ControlPath=none"];
const UNATTENDED: [&str; 2] = ["-o", "BatchMode=yes"];

/// Where a host is reached: an address and the login user (`None` leaves it to the ssh config).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub address: String,
    pub user: Option<String>,
}

/// Whether ssh could not connect, or the connection broke.
pub fn unreachable(output: &Output) -> bool {
    output.code == Some(UNREACHABLE)
}

/// Whether ssh's messages say that there was no connection at all, so that a login that may ask for
/// something would fail the same way. A login that ran out of time is one too: it was given all the time
/// that the next would get.
pub fn no_connection(stderr: &str) -> bool {
    [
        "Connection refused",
        "Connection timed out",
        "No route to host",
        "Network is unreachable",
        "Could not resolve hostname",
    ]
    .iter()
    .any(|reason| stderr.contains(reason))
        || ran_out(stderr).is_some()
}

/// A login that a server held open until the time was up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RanOut {
    /// Whether the server had written something first, such as a link to open.
    pub asked: bool,
}

/// Whether the login ran out of time, from ssh's messages.
pub fn ran_out(stderr: &str) -> Option<RanOut> {
    let is_end = |line: &&str| login_ran_out(line) || line.contains("Timeout, server ");
    stderr.lines().find(is_end)?;
    let asked = stderr.lines().any(|line| {
        let said = match line {
            line if login_ran_out(line) => line
                .rsplit_once("Connection to ")
                .map_or("", |(said, _)| said),
            line if line.contains("Timeout, server ") => "",
            line => line,
        };
        // ssh's own warnings ask for nothing.
        !said.trim().is_empty() && !said.starts_with("Warning: ") && !said.starts_with("** ")
    });
    Some(RanOut { asked })
}

/// OpenSSH's words for a server that answered, and then did not finish the login. What the server itself
/// wrote stands before them, on the same line when it has no end.
fn login_ran_out(line: &str) -> bool {
    line.contains("Connection to ") && line.ends_with(" timed out")
}

/// Why ssh could not log in, from its messages, without the address that the caller names.
pub fn reason(stderr: &str) -> String {
    let text = crate::ui::plain_text(stderr);
    let last = text.lines().map(str::trim).rfind(|line| !line.is_empty());
    let last = last.unwrap_or("ssh gave no reason");
    match last.strip_prefix("ssh: connect to host ") {
        Some(rest) => rest.split_once(": ").map_or(rest, |(_, why)| why),
        None if login_ran_out(last) => "the login was not finished in time",
        None => last,
    }
    .to_string()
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
    /// The first login of a run: a fresh one that may take [`LOGIN_WAIT`].
    Login,
    /// A [`Connection::Login`] that asks nothing on the terminal.
    UnattendedLogin,
}

impl Connection {
    fn keepalives(self) -> u64 {
        match self {
            Connection::Login | Connection::UnattendedLogin => {
                LOGIN_WAIT.as_secs() / KEEPALIVE_SECONDS
            }
            Connection::Shared | Connection::Fresh | Connection::Unattended => KEEPALIVES,
        }
    }

    fn may_ask(self) -> bool {
        !matches!(self, Connection::Unattended | Connection::UnattendedLogin)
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
    argv.extend(options(connection.keepalives()));
    if connection != Connection::Shared {
        argv.extend(FRESH.map(str::to_string));
    }
    if !connection.may_ask() {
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
    words
        .iter()
        .map(|word| {
            shlex::try_quote(word)
                .map(std::borrow::Cow::into_owned)
                .unwrap_or_else(|_| format!("'{}'", word.replace('\'', r#"'"'"'"#)))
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
    let ours = options(KEEPALIVES).join(" ");
    match existing.map(str::trim) {
        Some(existing) if !existing.is_empty() => format!("{existing} {ours}"),
        _ => ours,
    }
}

/// Runs one remote command whose answer the run needs. A failed connection is an `Ok` output
/// with [`UNREACHABLE`]; only a missing `ssh` is an error.
///
/// The terminal's Ctrl-C, and the hang-up of a closed terminal, reach every process of its foreground
/// group, so ssh ignores both (OpenSSH keeps an ignored signal ignored): the remote command (a trial's `start`) runs to its
/// end, and the run, which saw the signal, decides what to undo. ssh stays in the terminal's
/// process group, so its own prompts (a passphrase, a host key) still reach the terminal.
pub fn run(
    target: &Target,
    connection: Connection,
    remote: &[String],
    stdin: Option<&[u8]>,
    stderr: Stderr,
) -> Result<Output> {
    let mut command = command(target, connection, remote);
    // SAFETY: only `signal`, which is async-signal-safe, runs between fork and exec.
    unsafe {
        command.pre_exec(|| {
            for signal in [libc::SIGINT, libc::SIGHUP] {
                if libc::signal(signal, libc::SIG_IGN) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let limits = Limits {
        stops_with_belay: false,
        ..Limits::default()
    };
    child::capture_within(command, "ssh", stdin, stderr, limits)
}

/// [`run`] for a command that changes nothing on the host, such as a build or the first look at it:
/// Ctrl-C ends it.
pub fn run_until_stopped(
    target: &Target,
    connection: Connection,
    remote: &[String],
    stderr: Stderr,
) -> Result<Output> {
    child::capture(command(target, connection, remote), "ssh", None, stderr)
}

fn command(target: &Target, connection: Connection, remote: &[String]) -> Command {
    let argv = argv(target, connection, remote);
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    command
}

/// Which of a command's outputs a chunk came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Runs one remote command, handing its output to `sink` as it arrives. Returns its exit status,
/// [`UNREACHABLE`] when ssh could not connect, or `None` when a signal ended it. Unlike [`run`],
/// the terminal's Ctrl-C ends it: `belay exec` streams commands the operator may want to stop. So does
/// `stop`, once it is set.
pub fn stream(
    target: &Target,
    connection: Connection,
    remote: &[String],
    stdin: Option<&[u8]>,
    sink: &(dyn Fn(Stream, &[u8]) + Sync),
    stop: Option<&AtomicBool>,
) -> Result<Option<i32>> {
    let limits = Limits {
        stop,
        ..Limits::default()
    };
    let mut child = command(target, connection, remote)
        .stdin(child::stdin_for(stdin))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| Error::failed("cannot run `ssh`").with_source(source))?;
    let input = child.stdin.take();
    let out = child.stdout.take();
    let err = child.stderr.take();
    let ended = AtomicBool::new(false);
    let (waited, read) = std::thread::scope(|scope| {
        child::feed(scope, input, stdin, "ssh");
        let errors = scope.spawn(|| match err {
            Some(mut pipe) => child::drain(&mut pipe, &ended, |bytes| sink(Stream::Stderr, bytes)),
            None => Ok(()),
        });
        let read = scope.spawn(|| match out {
            Some(mut pipe) => child::drain(&mut pipe, &ended, |bytes| sink(Stream::Stdout, bytes)),
            None => Ok(()),
        });
        let waited = child::wait(&mut child, limits);
        ended.store(true, Ordering::Release);
        let read = child::joined(read);
        (waited, read.and(child::joined(errors)))
    });
    let (status, _) =
        waited.map_err(|source| Error::failed("waiting for `ssh` failed").with_source(source))?;
    read.map_err(|source| Error::failed("reading `ssh`'s output failed").with_source(source))?;
    Ok(status.code())
}

#[cfg(test)]
mod tests;
