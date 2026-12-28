//! `belay-host local switch|undo`: the part of `belay switch` and `belay rollback` that needs root.
//! The installed belay runs its own `belay-host` through sudo once, and this drives the engine of
//! the system it switches to only through `start`, `status` and `rollback`. So it works with every
//! engine that speaks the protocol, also the older one of an earlier generation.
//!
//! The trial runs in its own units, so this process may end at any moment and the trial still
//! settles. Ctrl-C is the one signal that undoes it, and a second one ends the waiting for that. A closed
//! terminal and `kill` only end the
//! waiting: a switch may restart the desktop, and with it the terminal belay runs in.
//!
//! With `--entries` its words go to stdout too, because belay draws on stderr: an empty line says that
//! sudo let this run, then come the journal's entries and this process' own lines as JSON objects with
//! a `MESSAGE`, a report as soon as only the next boot can start the new system, and last the report.

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use belay_host::Error;
use belay_protocol::{DecisionLink, Report, ResultKind, exit};
use serde_json::json;

use crate::journal::{self, Relay};
use crate::systemd::{self, Ran};
use crate::tell::tell;
use crate::trial::TrialDir;
use crate::{Failure, Options, shim};

/// Where the helper finds `journalctl`; the engines bring their own programs.
const PATH: &str = "/run/current-system/sw/bin";

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
/// Ctrl-C while [`UNDOING`], once a double press is over.
static AGAIN: AtomicBool = AtomicBool::new(false);
static UNDOING: AtomicBool = AtomicBool::new(false);
static ENDED: AtomicBool = AtomicBool::new(false);
/// `--entries`.
static ENTRIES: AtomicBool = AtomicBool::new(false);

/// A Ctrl-C this soon after the undoing began is the one that began it: a double press.
const SAME_PRESS: Duration = Duration::from_secs(1);

extern "C" fn on_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
    if UNDOING.load(Ordering::SeqCst) {
        AGAIN.store(true, Ordering::SeqCst);
    }
}

extern "C" fn on_end(_: libc::c_int) {
    ENDED.store(true, Ordering::SeqCst);
}

/// Turns SIGINT, SIGHUP and SIGTERM into flags, so none of them ends this process while it arms a
/// trial.
fn hold_signals() -> Result<(), Error> {
    let handlers: [(libc::c_int, extern "C" fn(libc::c_int)); 3] = [
        (libc::SIGINT, on_interrupt),
        (libc::SIGHUP, on_end),
        (libc::SIGTERM, on_end),
    ];
    for (signal, handler) in handlers {
        // SAFETY: the handlers only store to an atomic, which is async-signal-safe.
        if unsafe { libc::signal(signal, handler as libc::sighandler_t) } == libc::SIG_ERR {
            return Err(Error::Command {
                command: "signal".into(),
                message: std::io::Error::last_os_error().to_string(),
            });
        }
    }
    Ok(())
}

/// Prints a line for belay on stdout. journalctl, which writes there too, may have stopped in the middle of
/// one of its own.
fn print(line: &str) {
    let begin = if ENTRIES.load(Ordering::SeqCst) {
        "\n"
    } else {
        ""
    };
    let _ = write!(std::io::stdout(), "{begin}{line}");
}

/// Prints a line for the user. A terminal that is gone or takes no output must not keep this process from
/// seeing a Ctrl-C.
fn say(text: &str) {
    if ENTRIES.load(Ordering::SeqCst) {
        print(&format!("{}\n", json!({"MESSAGE": text})));
    } else {
        tell(text.to_string());
    }
}

/// Whether belay ended and left this process behind. A closed terminal ends belay, and sudo does not always
/// pass its hangup on.
fn nobody_reads() -> bool {
    if !ENTRIES.load(Ordering::SeqCst) {
        return false;
    }
    let mut stdout = libc::pollfd {
        fd: libc::STDOUT_FILENO,
        events: 0,
        revents: 0,
    };
    // SAFETY: `stdout` is one valid pollfd, and a timeout of 0 returns at once.
    let ready = unsafe { libc::poll(&raw mut stdout, 1, 0) };
    ready == 1 && stdout.revents & libc::POLLERR != 0
}

/// `belay-host local …`; returns the exit status.
pub fn run(args: &[String]) -> i32 {
    let (message, code) = match local(args) {
        Ok(code) => return code,
        Err(Failure::Usage(message)) => (message, exit::USAGE),
        Err(Failure::Refused(message) | Failure::RefusedWith(_, message)) => {
            (message, exit::REFUSED)
        }
        Err(Failure::Error(error)) => (error.to_string(), exit::NEEDS_HUMAN),
    };
    say(&format!("belay: {message}"));
    code
}

fn local(args: &[String]) -> Result<i32, Failure> {
    let Some((action, rest)) = args.split_first() else {
        return Err(Failure::Usage("local needs switch or undo".into()));
    };
    let mut options = Options::parse(rest)?;
    if options.flag("--entries") {
        ENTRIES.store(true, Ordering::SeqCst);
        let _ = writeln!(std::io::stdout());
    }
    if !systemd::is_root() {
        return Err(Failure::Refused("switching this machine needs root".into()));
    }
    if !shim::systemd_runs() {
        return Err(Failure::Refused(
            "switching this machine needs systemd as PID 1".into(),
        ));
    }
    // SAFETY: no thread has started yet, so nothing reads the environment concurrently.
    unsafe { std::env::set_var("PATH", PATH) };
    match action.as_str() {
        "switch" => {
            let system = options
                .value("--system")?
                .ok_or_else(|| Failure::Usage("local switch needs --system PATH".into()))?;
            let goal = options
                .value("--goal")?
                .unwrap_or_else(|| "switch".to_string());
            options.finish()?;
            switch(&Engine::of(Path::new(&system))?, &goal)
        }
        "undo" => {
            options.finish()?;
            undo()
        }
        other => Err(Failure::Usage(format!("unknown local action {other}"))),
    }
}

/// A system's own `bin/belay-host`.
#[derive(Clone)]
struct Engine {
    program: PathBuf,
}

impl Engine {
    fn of(system: &Path) -> Result<Engine, Failure> {
        let program = system.join("bin/belay-host");
        if !program.exists() {
            return Err(Failure::Refused(format!(
                "{} has no belay engine (belay.enable)",
                system.display()
            )));
        }
        Ok(Engine { program })
    }

    /// Runs the engine in a process group of its own, so Ctrl-C reaches only this process.
    fn call(&self, args: &[&str]) -> Result<Ran, Error> {
        systemd::capture(
            Command::new(&self.program)
                .args(args)
                .arg("--json")
                .process_group(0),
        )
    }

    /// Starts the rollback of the trial that runs, and leaves it to end by itself. It is refused when the
    /// trial was kept in the same moment, which its report then shows.
    fn roll_back(&self) -> Result<(), Error> {
        Command::new(&self.program)
            .args(["rollback", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map(drop)
            .map_err(|source| Error::Command {
                command: format!("{} rollback --json", self.program.display()),
                message: format!("cannot run: {source}"),
            })
    }
}

fn code(ran: &Ran) -> i32 {
    ran.code.unwrap_or(exit::NEEDS_HUMAN)
}

/// Shows what an engine call told the user.
fn relay_messages(ran: &Ran) {
    let messages = ran.stderr.trim_end();
    if !messages.is_empty() {
        say(messages);
    }
}

/// Passes an answer on: its messages to the user, its report to belay.
fn pass_on(ran: &Ran) {
    relay_messages(ran);
    print(&ran.stdout);
}

/// Runs a trial of the engine's system and waits until it settled. Prints the engine's last
/// report; exits as the engine does, 100 when the new system waits for a reboot, and 130 after a
/// Ctrl-C.
fn switch(engine: &Engine, goal: &str) -> Result<i32, Failure> {
    hold_signals()?;
    let interrupted = || INTERRUPTED.load(Ordering::SeqCst);
    let started = engine.call(&["start", "--confirm", "self", "--goal", goal])?;
    let report = Report::last_in(&started.stdout);
    let result = report.as_ref().map(|report| report.result);
    let trial = match result {
        Some(ResultKind::Started | ResultKind::Unconfirmed) => {
            report.and_then(|report| report.trial)
        }
        // Nothing was changed yet.
        Some(ResultKind::NeedsReboot) if interrupted() => return Ok(exit::INTERRUPTED),
        Some(ResultKind::NeedsReboot) => {
            if ENTRIES.load(Ordering::SeqCst) {
                // Belay shows then that nothing is on trial any more.
                print(&started.stdout);
            }
            // Nothing can activate it now, so it is kept for the next boot, as a deploy does.
            let kept = engine.call(&["start", "--confirm", "self", "--goal", "boot"])?;
            pass_on(&kept);
            return Ok(match code(&kept) {
                exit::OK => exit::NEEDS_REBOOT,
                other => other,
            });
        }
        _ => None,
    };
    let Some(trial) = trial else {
        pass_on(&started);
        // A system kept for the next boot is kept whole; belay says so.
        return Ok(match code(&started) {
            exit::OK if goal == "boot" && interrupted() => exit::INTERRUPTED,
            other => other,
        });
    };
    relay_messages(&started);
    let relay = if ENTRIES.load(Ordering::SeqCst) {
        Relay::Entries
    } else {
        Relay::Text
    };
    let relay = journal::follow(&trial.id, true, relay);
    // A system that ran before the trial leaves nothing to go back to: undoing would activate the
    // boot default, which may never have run.
    let undoes = result == Some(ResultKind::Started);
    let settled = wait(engine, undoes);
    journal::stop(relay);
    let Some(settled) = settled? else {
        return Ok(exit::PENDING);
    };
    pass_on(&settled);
    Ok(if interrupted() {
        exit::INTERRUPTED
    } else {
        code(&settled)
    })
}

/// Waits until the trial settled, and rolls it back on Ctrl-C when it `undoes`. `None` when a signal ended the
/// waiting; the trial, or its rollback, goes on.
fn wait(engine: &Engine, undoes: bool) -> Result<Option<Ran>, Error> {
    let mut child = Command::new(&engine.program)
        .args(["status", "--wait", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|source| Error::Command {
            command: format!("{} status --wait --json", engine.program.display()),
            message: format!("cannot run: {source}"),
        })?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    // Kill and reap `child` on any early return (e.g. rollback or `try_wait` error) before
    // `thread::scope` joins the pipe-reader threads, otherwise the scope would block on live pipes.
    struct KillChild(Option<std::process::Child>);
    impl Drop for KillChild {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    let read_pipe = |pipe: Option<&mut dyn std::io::Read>| -> String {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    };
    std::thread::scope(|scope| {
        let out =
            scope.spawn(move || read_pipe(stdout.as_mut().map(|p| p as &mut dyn std::io::Read)));
        let err =
            scope.spawn(move || read_pipe(stderr.as_mut().map(|p| p as &mut dyn std::io::Read)));
        let mut guard = KillChild(Some(child));
        let mut undoing: Option<Instant> = None;
        let status = loop {
            if let Some(status) = guard
                .0
                .as_mut()
                .expect("child present until wait finishes")
                .try_wait()
                .map_err(|source| Error::Command {
                    command: format!("{} status --wait --json", engine.program.display()),
                    message: format!("cannot wait: {source}"),
                })?
            {
                guard.0 = None;
                break status;
            }
            if ENDED.load(Ordering::SeqCst) || nobody_reads() {
                return Ok(None);
            }
            if undoes && undoing.is_none() && INTERRUPTED.load(Ordering::SeqCst) {
                undoing = Some(Instant::now());
                // Before the line, which a terminal may hold up while the trial goes on and is kept.
                engine.roll_back()?;
                say(
                    "belay: interrupted; going back to the old system; Ctrl-C again leaves at once",
                );
            }
            if undoing.is_some_and(|since| since.elapsed() >= SAME_PRESS) {
                UNDOING.store(true, Ordering::SeqCst);
            }
            if AGAIN.load(Ordering::SeqCst) {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        Ok(Some(Ran {
            code: status.code(),
            stdout: out.join().unwrap_or_default(),
            stderr: err.join().unwrap_or_default(),
        }))
    })
}

/// Rolls back the trial that runs now, with the engine that started it.
fn undo() -> Result<i32, Failure> {
    let running = TrialDir::latest()?;
    let running = match running {
        Some(dir) if dir.decision()? != Some(DecisionLink::Confirmed) => dir,
        _ => return Err(Failure::Refused("there is no trial to undo".into())),
    };
    hold_signals()?;
    let answer = Engine::of(&running.file("new"))?.call(&["rollback"])?;
    pass_on(&answer);
    Ok(code(&answer))
}
