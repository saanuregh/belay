//! `belay exec`: runs a command on hosts, as root with `--sudo`.
//!
//! Inside a hook, `BELAY_SESSION` names a socket inherited from the running deploy, and the
//! command goes through it: the deploy runs it with the address and password it holds, so a hook
//! gets root on a host without ever seeing a password. One request is one JSON line,
//! `{"exec":{"host","sudo","argv"}}`; the answer is frames, each a JSON header line
//! (`{"stdout":N}` or `{"stderr":N}` followed by N raw bytes), ending with `{"exit":N}` or
//! `{"error":"…","exit":N}`. Requests on one session are served one at a time, and an answer
//! names no request, so each client holds a lock on a file in `BELAY_RUN_DIR` from its request
//! to its answer: commands a hook runs at once each read their own answer.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{BorrowedFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, PoisonError};

use belay_protocol::exit;
use nix::sys::stat::{SFlag, fstat};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cli::Global;
use crate::error::{Error, Result};
use crate::hooks;
use crate::interrupt;
use crate::inventory::{self, Selection, Selector};
use crate::reach::{self, Contacts};
use crate::root;
use crate::session::Session;
use crate::setup::OnDemand;
use crate::ssh::{Stream, UNREACHABLE};
use crate::ui::{Palette, errln, notice};

/// The environment variable that names a hook's end of the session.
pub const ENV: &str = "BELAY_SESSION";

#[derive(Debug, Serialize, Deserialize)]
struct Request {
    exec: ExecRequest,
}

#[derive(Debug, Serialize, Deserialize)]
struct ExecRequest {
    host: String,
    sudo: bool,
    argv: Vec<String>,
}

/// `belay exec`: through the session inside a hook, else directly.
pub fn exec(global: &Global, selection: &Selection, sudo: bool, argv: &[String]) -> Result<i32> {
    match std::env::var(ENV) {
        Ok(fd) => through_session(&fd, selection, sudo, argv),
        Err(_) => direct(global, selection, sudo, argv),
    }
}

/// Reaches the selected hosts, settles root on them when asked, and runs the command on each in
/// wave order. Returns the first non-zero exit status.
fn direct(global: &Global, selection: &Selection, sudo: bool, argv: &[String]) -> Result<i32> {
    let hosts = inventory::in_wave_order(inventory::selected(&global.source, selection)?);
    let Contacts { found, at_once } = reach::contact_all(&hosts, &BTreeMap::new());
    interrupt::check()?;
    let contacted = found.into_iter().collect::<Result<Vec<_>>>()?;
    let on_demand = OnDemand::new(&global.source);
    let session = if sudo {
        let named: Vec<_> = hosts
            .iter()
            .map(|host| host.name.as_str())
            .zip(&contacted)
            .collect();
        root::session(global, &on_demand, false, &named, at_once)?.0
    } else {
        let session = Session::default();
        for (host, (target, _)) in hosts.iter().zip(contacted) {
            session.reached(&host.name, target);
        }
        session
    };
    let sink = |stream: Stream, bytes: &[u8]| write_out(stream, bytes);
    let mut first = exit::OK;
    let palette = Palette::stderr(global.color);
    // On stderr, so that stdout holds only what the commands print.
    let say = |line: String| {
        let _ = std::io::stdout().flush();
        errln!("{line}");
    };
    for host in &hosts {
        interrupt::check()?;
        if hosts.len() > 1 {
            say(palette.step_heading(&host.name));
        }
        let code = session.stream(&host.name, argv, sudo, &sink, None)?;
        let code = code.unwrap_or(UNREACHABLE);
        if hosts.len() > 1 && code != exit::OK {
            let host = palette.bold(&host.name);
            say(format!("{} {host} exited {code}", palette.cross_mark()));
        }
        if first == exit::OK {
            first = code;
        }
    }
    Ok(first)
}

fn write_out(stream: Stream, bytes: &[u8]) {
    // Output that cannot be written (a closed pipe) is the reader's business.
    let _ = match stream {
        Stream::Stdout => std::io::stdout().lock().write_all(bytes),
        Stream::Stderr => std::io::stderr().lock().write_all(bytes),
    };
}

/// Sends one request per named host through the session. Returns the first non-zero status.
fn through_session(fd: &str, selection: &Selection, sudo: bool, argv: &[String]) -> Result<i32> {
    if selection.all {
        return Err(Error::usage(
            "inside a hook, `belay exec` takes host names, not globs, tags or --all",
        ));
    }
    let hosts = selection
        .selectors
        .iter()
        .map(|selector| match selector {
            Selector::Name(name) => Ok(name.clone()),
            _ => Err(Error::usage(
                "inside a hook, `belay exec` takes host names, not globs, tags or --all",
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    if hosts.is_empty() {
        return Err(Error::usage("`belay exec` needs a host name"));
    }
    let fd: RawFd = fd
        .parse()
        .ok()
        .filter(|&fd| fd >= 3)
        .ok_or_else(|| Error::usage(format!("{ENV}={fd} is not a valid session descriptor")))?;
    // Verify `fd` is an open socket before taking ownership so an invalid env var cannot close
    // an unrelated file descriptor.
    // SAFETY: `fstat` only queries metadata on `fd` without taking ownership.
    let stat = fstat(unsafe { BorrowedFd::borrow_raw(fd) })
        .ok()
        .filter(|stat| SFlag::from_bits_truncate(stat.st_mode).contains(SFlag::S_IFSOCK));
    if stat.is_none() {
        return Err(Error::usage(format!(
            "{ENV}={fd} is not an open session socket"
        )));
    }
    // SAFETY: verified open socket descriptor >= 3 inherited from the hook runner.
    let socket = unsafe { UnixStream::from_raw_fd(fd) };
    let mut first = exit::OK;
    for host in hosts {
        let request = Request {
            exec: ExecRequest {
                host,
                sudo,
                argv: argv.to_vec(),
            },
        };
        let turn = session_turn()?;
        let code = ask(&socket, &request).map_err(|source| {
            Error::failed(format!("the belay session in {ENV} failed")).with_source(source)
        })?;
        drop(turn);
        if first == exit::OK {
            first = code;
        }
    }
    Ok(first)
}

/// Waits for this client's turn on the session: an exclusive lock on a file in the
/// run's directory, released when the file is dropped. Without `BELAY_RUN_DIR`, no lock.
fn session_turn() -> Result<Option<File>> {
    let Some(dir) = std::env::var_os(hooks::RUN_DIR_ENV) else {
        return Ok(None);
    };
    let path = std::path::Path::new(&dir)
        .join(hooks::OWN)
        .join("session.lock");
    let failed =
        |source| Error::failed(format!("cannot lock {}", path.display())).with_source(source);
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(failed)?;
    file.lock().map_err(failed)?;
    Ok(Some(file))
}

fn ask(socket: &UnixStream, request: &Request) -> std::io::Result<i32> {
    let mut line = serde_json::to_string(request).map_err(std::io::Error::other)?;
    line.push('\n');
    (&*socket).write_all(line.as_bytes())?;
    let mut reader = BufReader::new(socket);
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the deploy closed the session",
            ));
        }
        let frame: serde_json::Value =
            serde_json::from_str(&header).map_err(std::io::Error::other)?;
        for stream in [Stream::Stdout, Stream::Stderr] {
            let key = if stream == Stream::Stdout {
                "stdout"
            } else {
                "stderr"
            };
            if let Some(length) = frame.get(key).and_then(serde_json::Value::as_u64) {
                let mut bytes = vec![0; usize::try_from(length).map_err(std::io::Error::other)?];
                reader.read_exact(&mut bytes)?;
                write_out(stream, &bytes);
            }
        }
        if let Some(error) = frame.get("error").and_then(serde_json::Value::as_str) {
            errln!("belay exec: {error}");
        }
        if let Some(code) = frame.get("exit").and_then(serde_json::Value::as_i64) {
            return Ok(i32::try_from(code).unwrap_or(exit::FAILED));
        }
    }
}

/// Serves `belay exec` requests on one hook's end of the session until every copy of the other
/// end is closed or `socket` is shut down. A command that still runs once the hook is `over` is ended.
pub fn serve(session: &Session, socket: UnixStream, over: &AtomicBool) {
    let writer = match socket.try_clone() {
        Ok(writer) => Mutex::new(writer),
        Err(error) => {
            notice!(Error, None, "cannot serve the hooks' session: {error}");
            return;
        }
    };
    let send = |header: serde_json::Value, bytes: &[u8]| {
        let mut writer = writer.lock().unwrap_or_else(PoisonError::into_inner);
        let mut line = header.to_string();
        line.push('\n');
        // A hook that went away cannot be told anything.
        let _ = writer
            .write_all(line.as_bytes())
            .and_then(|()| writer.write_all(bytes));
    };
    let mut reader = BufReader::new(socket);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let request = match serde_json::from_str::<Request>(&line) {
            Ok(request) => request.exec,
            Err(error) => {
                let message = format!("cannot read the request: {error}");
                send(json!({"error": message, "exit": exit::USAGE}), b"");
                continue;
            }
        };
        let sink = |stream: Stream, bytes: &[u8]| {
            let key = match stream {
                Stream::Stdout => "stdout",
                Stream::Stderr => "stderr",
            };
            send(json!({ key: bytes.len() }), bytes);
        };
        match session.stream(
            &request.host,
            &request.argv,
            request.sudo,
            &sink,
            Some(over),
        ) {
            Ok(code) => send(json!({"exit": code.unwrap_or(UNREACHABLE)}), b""),
            Err(error) => send(json!({"error": error.to_string(), "exit": error.exit}), b""),
        }
    }
}
