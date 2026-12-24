//! Root on the hosts: whether a login needs sudo and a password, getting the passwords from the
//! operator's `passwordCommand` or the terminal, and running privileged commands.
//!
//! A password lives only in a [`Secret`] in this process: it reaches a host as the first line of
//! `sudo --stdin`'s input, never in argv, the environment or a file, and its buffer is zeroed
//! when dropped. [`protect_process`] keeps it out of core dumps and away from debuggers.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};

use crate::error::{Error, Result};
use crate::interrupt;
use crate::programs::Programs;
use crate::ssh::{self, Connection, Output, Stderr, Target};

/// Password prompts per host before the run is refused.
const ATTEMPTS: usize = 3;
/// The longest password the prompt reads.
const MAX_PASSWORD: usize = 1024;
/// The most the password command may print.
const MAX_PASSWORD_OUTPUT: usize = 64 * 1024;

/// Bytes that are zeroed when dropped and never printed. The buffer never grows, so no copy is
/// left behind in freed memory.
pub struct Secret {
    bytes: Vec<u8>,
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Secret {
    pub fn with_capacity(capacity: usize) -> Self {
        Secret {
            bytes: Vec::with_capacity(capacity),
        }
    }

    pub fn copy_of(bytes: &[u8]) -> Self {
        let mut secret = Secret::with_capacity(bytes.len());
        secret.bytes.extend_from_slice(bytes);
        secret
    }

    /// Appends a byte; fails instead of growing the buffer.
    pub fn push(&mut self, byte: u8) -> Result<()> {
        if self.bytes.len() == self.bytes.capacity() {
            return Err(Error::refused("the password is too long"));
        }
        self.bytes.push(byte);
        Ok(())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Reads `reader` to its end into a buffer of `limit` bytes.
    fn read_from(reader: &mut impl Read, limit: usize) -> std::io::Result<Secret> {
        let mut secret = Secret {
            bytes: vec![0; limit],
        };
        let mut filled = 0;
        loop {
            if filled == limit {
                return Err(std::io::Error::other(format!(
                    "more than {limit} bytes of output"
                )));
            }
            match reader.read(&mut secret.bytes[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        secret.bytes.truncate(filled);
        Ok(secret)
    }

    /// Zeroes the whole buffer, spare capacity included, and empties it.
    pub fn wipe(&mut self) {
        let start = self.bytes.as_mut_ptr();
        for offset in 0..self.bytes.capacity() {
            // SAFETY: `offset` is inside the allocation; volatile writes are not optimised away.
            unsafe { start.add(offset).write_volatile(0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        self.bytes.clear();
    }

    #[cfg(test)]
    pub fn buffer_is_zero(&self) -> bool {
        let start = self.bytes.as_ptr();
        // SAFETY: `wipe` initialised every byte of the allocation.
        (0..self.bytes.capacity()).all(|offset| unsafe { start.add(offset).read_volatile() } == 0)
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.wipe();
    }
}

/// Turns off core dumps and makes the process non-dumpable, so no password ends up in a core
/// file or in a same-user debugger.
pub fn protect_process() -> Result<()> {
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: plain system calls with valid arguments.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0 {
        return Err(Error::refused("cannot turn off core dumps")
            .with_source(std::io::Error::last_os_error()));
    }
    // SAFETY: as above.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0 as libc::c_ulong) } != 0 {
        return Err(Error::refused("cannot mark the process non-dumpable")
            .with_source(std::io::Error::last_os_error()));
    }
    Ok(())
}

/// A host's login, as far as getting root is concerned.
#[derive(Debug, Clone, Copy)]
pub struct Login<'a> {
    pub name: &'a str,
    pub target: &'a Target,
    /// The login is root, so no sudo is needed.
    pub root: bool,
}

/// How root is reached on one host.
#[derive(Debug)]
pub enum Access {
    /// The login is root.
    Root,
    /// Through sudo, with the verified password, or `None` when sudo needs none.
    Sudo(Option<Secret>),
}

/// The run's way to root on each host, by host name.
#[derive(Debug, Default)]
pub struct Credentials {
    access: BTreeMap<String, Access>,
}

impl Credentials {
    pub fn access(&self, host: &str) -> Option<&Access> {
        self.access.get(host)
    }

    /// Drops a host's password once the run is done with the host.
    pub fn forget(&mut self, host: &str) {
        self.access.remove(host);
    }
}

/// `sudo -k --prompt= --stdin -- env -- <argv>`: no cached credentials, no prompt text, the
/// password from the first stdin line. sudo always runs `env`, so a sudoers rule for one command
/// never applies (a NOPASSWD rule would leave the password on the command's stdin), and
/// [`PASSWORDLESS_PROBE`] asks about exactly this command.
pub fn sudo_argv(argv: &[String]) -> Vec<String> {
    let mut sudo: Vec<String> = ["sudo", "-k", "--prompt=", "--stdin", "--", "env", "--"]
        .map(str::to_string)
        .to_vec();
    sudo.extend(argv.iter().cloned());
    sudo
}

/// The remote argv and stdin for running `argv` as root with `rest` as its input.
pub fn privileged(access: &Access, argv: &[String], rest: &[u8]) -> (Vec<String>, Option<Secret>) {
    let input = |prefix: &[u8]| {
        let mut secret = Secret::with_capacity(prefix.len() + rest.len());
        secret.bytes.extend_from_slice(prefix);
        secret.bytes.extend_from_slice(rest);
        secret
    };
    match access {
        Access::Root => (argv.to_vec(), (!rest.is_empty()).then(|| input(b""))),
        Access::Sudo(None) => (sudo_argv(argv), (!rest.is_empty()).then(|| input(b""))),
        Access::Sudo(Some(password)) => {
            let mut stdin = Secret::with_capacity(password.bytes.len() + 1 + rest.len());
            stdin.bytes.extend_from_slice(&password.bytes);
            stdin.bytes.push(b'\n');
            stdin.bytes.extend_from_slice(rest);
            (sudo_argv(argv), Some(stdin))
        }
    }
}

/// Runs `argv` as root on the host.
pub fn run_privileged(
    target: &Target,
    connection: Connection,
    access: &Access,
    argv: &[String],
    stdin: &[u8],
    stderr: Stderr,
) -> Result<Output> {
    let (remote, input) = privileged(access, argv, stdin);
    ssh::run(
        target,
        connection,
        &remote,
        input.as_ref().map(Secret::as_bytes),
        stderr,
    )
}

/// Succeeds when sudo runs the wrapper [`sudo_argv`] uses without a password. `-k` ignores and
/// keeps no cached credentials, as every privileged command does.
pub const PASSWORDLESS_PROBE: [&str; 6] = ["sudo", "-k", "-n", "--", "env", "true"];

/// Finds how to reach root on each host and gets, verifies or asks for the passwords sudo
/// needs. Runs `password_command` at most once. Without `interactive`, a password that is missing
/// or rejected refuses the run (exit 3). Changes nothing on the hosts.
pub fn collect(
    hosts: &[Login],
    password_command: Option<&[String]>,
    programs: &Programs,
    interactive: bool,
) -> Result<Credentials> {
    let mut credentials = Credentials::default();
    let mut need: Vec<&Login> = Vec::new();
    for login in hosts {
        let name = login.name;
        if login.root {
            credentials.access.insert(name.to_string(), Access::Root);
            continue;
        }
        let output = ssh::run(
            login.target,
            Connection::Shared,
            &PASSWORDLESS_PROBE.map(str::to_string),
            None,
            Stderr::Capture,
        )?;
        if output.unreachable() {
            return Err(unreachable(name, &output));
        }
        if output.success() {
            credentials
                .access
                .insert(name.to_string(), Access::Sudo(None));
        } else {
            need.push(login);
        }
    }
    if need.is_empty() {
        return Ok(credentials);
    }
    let names: Vec<String> = need.iter().map(|login| login.name.to_string()).collect();
    let mut batch = BTreeMap::new();
    if let Some(argv) = password_command {
        let (program, arguments) = argv
            .split_first()
            .ok_or_else(|| Error::refused("`sudo.passwordCommand` is empty"))?;
        let mut command = programs.command(program);
        command.args(arguments);
        let output = run_password_command(command, program, &names)?;
        interrupt::check()?;
        let (passwords, warnings) = parse_passwords(&output, &names);
        for warning in warnings {
            eprintln!("belay: {warning}");
        }
        batch = passwords;
    }
    for login in need {
        let name = login.name;
        let candidate = batch.remove(name);
        if candidate.is_none() && password_command.is_some() {
            eprintln!("belay: the password command gave no sudo password for {name}");
        }
        let verify = |password: &Secret| verify(login, password);
        let password = settle(
            name,
            candidate,
            verify,
            interactive.then_some(|| prompt(name)),
        )?;
        credentials
            .access
            .insert(name.to_string(), Access::Sudo(Some(password)));
    }
    Ok(credentials)
}

fn unreachable(name: &str, output: &Output) -> Error {
    Error::refused(format!(
        "cannot reach {name} over SSH while checking sudo ({}): {}",
        output.status(),
        output.stderr.trim()
    ))
}

/// Whether sudo on the host accepts `password`.
fn verify(login: &Login, password: &Secret) -> Result<bool> {
    let output = run_privileged(
        login.target,
        Connection::Shared,
        &Access::Sudo(Some(Secret::copy_of(password.as_bytes()))),
        &["true".to_string()],
        b"",
        Stderr::Capture,
    )?;
    if output.unreachable() {
        return Err(unreachable(login.name, &output));
    }
    Ok(output.success())
}

/// The password command's input: the host names, one per line.
pub fn password_command_stdin(hosts: &[String]) -> Vec<u8> {
    hosts
        .iter()
        .flat_map(|host| host.bytes().chain(*b"\n"))
        .collect()
}

/// Runs the password command with the host names on stdin and returns what it printed. Its
/// stderr and the terminal stay the operator's, so a password manager can ask for its own
/// password.
pub fn run_password_command(mut command: Command, label: &str, hosts: &[String]) -> Result<Secret> {
    let failed = |message: String| Error::refused(message);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|source| {
            failed(format!("cannot run the password command `{label}`")).with_source(source)
        })?;
    let input = password_command_stdin(hosts);
    let mut pipe = child.stdin.take();
    let mut out = child.stdout.take();
    let output = std::thread::scope(|scope| {
        let writer = scope.spawn(move || match pipe.as_mut() {
            Some(pipe) => pipe.write_all(&input),
            None => Ok(()),
        });
        let output = match out.as_mut() {
            Some(out) => Secret::read_from(out, MAX_PASSWORD_OUTPUT),
            None => Ok(Secret::with_capacity(0)),
        };
        (output, writer.join())
    });
    let status = child.wait().map_err(|source| {
        failed(format!("waiting for the password command `{label}` failed")).with_source(source)
    })?;
    let (output, written) = output;
    if !status.success() {
        return Err(failed(format!(
            "the password command `{label}` failed ({status})"
        )));
    }
    match written {
        Ok(Ok(())) => {}
        Ok(Err(source)) if source.kind() == std::io::ErrorKind::BrokenPipe => {}
        Ok(Err(source)) => {
            return Err(failed(format!(
                "writing host names to the password command `{label}` failed"
            ))
            .with_source(source));
        }
        Err(panic) => std::panic::resume_unwind(panic),
    }
    output.map_err(|source| {
        failed(format!(
            "reading the password command `{label}`'s output failed"
        ))
        .with_source(source)
    })
}

/// Reads `host=password` lines (split at the first `=`) for the `wanted` hosts. Warnings name a
/// line by its number only: any part of it may belong to a password that has a line break.
pub fn parse_passwords(
    output: &Secret,
    wanted: &[String],
) -> (BTreeMap<String, Secret>, Vec<String>) {
    let mut passwords = BTreeMap::new();
    let mut warnings = Vec::new();
    for (index, line) in output.as_bytes().split(|byte| *byte == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let number = index + 1;
        let Some(split) = line.iter().position(|byte| *byte == b'=') else {
            warnings.push(format!(
                "line {number} of the password command's output has no `=` and is ignored"
            ));
            continue;
        };
        let (host, password) = (&line[..split], &line[split + 1..]);
        match wanted.iter().find(|name| name.as_bytes() == host) {
            Some(name) if !password.is_empty() => {
                passwords.insert(name.clone(), Secret::copy_of(password));
            }
            Some(_) => {}
            None => warnings.push(format!(
                "line {number} of the password command's output names no host of this run and \
                 is ignored"
            )),
        }
    }
    (passwords, warnings)
}

/// Settles one host's password: the candidate if `verify` accepts it, else up to three typed
/// with `prompt`. Without a prompt, a missing or rejected candidate refuses the run.
pub fn settle(
    host: &str,
    candidate: Option<Secret>,
    mut verify: impl FnMut(&Secret) -> Result<bool>,
    mut prompt: Option<impl FnMut() -> Result<Secret>>,
) -> Result<Secret> {
    if let Some(candidate) = candidate {
        if verify(&candidate)? {
            return Ok(candidate);
        }
        eprintln!("belay: sudo on {host} rejected the password from the password command");
    }
    let Some(prompt) = prompt.as_mut() else {
        return Err(Error::refused(format!(
            "{host} needs a sudo password and none was accepted; belay asks on the terminal \
             only without --non-interactive"
        )));
    };
    for attempt in 1..=ATTEMPTS {
        let typed = prompt()?;
        if verify(&typed)? {
            return Ok(typed);
        }
        if attempt < ATTEMPTS {
            eprintln!("belay: sudo on {host} rejected the password; try again");
        }
    }
    Err(Error::refused(format!(
        "sudo on {host} rejected the password {ATTEMPTS} times"
    )))
}

struct RestoreEcho {
    descriptor: libc::c_int,
    original: libc::termios,
    restored: bool,
}

impl RestoreEcho {
    fn restore(&mut self) -> std::io::Result<()> {
        if self.restored {
            return Ok(());
        }
        self.restored = true;
        // SAFETY: `descriptor` is an open tty and `original` came from `tcgetattr`.
        if unsafe { libc::tcsetattr(self.descriptor, libc::TCSAFLUSH, &self.original) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for RestoreEcho {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Asks for `host`'s sudo password on the terminal with echo off.
fn prompt(host: &str) -> Result<Secret> {
    let _pause = crate::ui::progress::PauseGuard::acquire();
    let no_terminal = |source: std::io::Error| {
        Error::refused(format!(
            "{host} needs a sudo password, and there is no terminal to ask for it"
        ))
        .with_source(source)
    };
    let mut tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(no_terminal)?;
    let descriptor = tty.as_raw_fd();
    // SAFETY: `termios` is plain data that `tcgetattr` fills.
    let mut original: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: a valid descriptor and pointer.
    if unsafe { libc::tcgetattr(descriptor, &mut original) } != 0 {
        return Err(no_terminal(std::io::Error::last_os_error()));
    }
    let mut hidden = original;
    hidden.c_lflag &= !libc::ECHO;
    hidden.c_lflag |= libc::ECHONL;
    // Disable echo before printing the prompt so typeahead never prints on screen.
    // SAFETY: as above.
    if unsafe { libc::tcsetattr(descriptor, libc::TCSAFLUSH, &hidden) } != 0 {
        return Err(no_terminal(std::io::Error::last_os_error()));
    }
    let mut guard = RestoreEcho {
        descriptor,
        original,
        restored: false,
    };
    write!(tty, "sudo password for {host}: ")
        .and_then(|()| tty.flush())
        .map_err(no_terminal)?;
    let typed = read_line(&mut tty);
    if let Err(source) = guard.restore() {
        return Err(Error::failed("cannot turn the terminal's echo back on").with_source(source));
    }
    typed
}

fn read_line(tty: &mut File) -> Result<Secret> {
    let mut password = Secret::with_capacity(MAX_PASSWORD);
    let mut byte = Secret { bytes: vec![0; 1] };
    loop {
        match tty.read(&mut byte.bytes) {
            Ok(0) if password.as_bytes().is_empty() => {
                return Err(Error::refused("no password was typed"));
            }
            Ok(0) => break,
            Ok(_) if byte.bytes[0] == b'\n' => break,
            Ok(_) => password.push(byte.bytes[0])?,
            // Ctrl-C: return, so the caller turns echo back on before the run ends.
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => interrupt::check()?,
            Err(error) => {
                return Err(Error::refused("reading the password failed").with_source(error));
            }
        }
    }
    Ok(password)
}

#[cfg(test)]
mod tests;
