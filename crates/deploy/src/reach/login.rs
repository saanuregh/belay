//! A login that may take the operator's time. A server can hold one open until something happens
//! elsewhere, such as an approval in a browser, and says what in a message before it lets anyone in.

use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::child::{Output, Stderr};
use crate::error::Result;
use crate::ssh::{self, Connection, Target};
use crate::ui::errln;

/// A login that goes on for this long after a message waits for somebody, who then has to see it. A
/// login that fails or succeeds sooner says so itself.
const PATIENCE: Duration = Duration::from_secs(3);
const LOOK: Duration = Duration::from_millis(100);

/// What ssh wrote.
#[derive(Default)]
struct Said {
    lines: Vec<String>,
    since: Option<Instant>,
    /// How many of the lines were shown.
    shown: usize,
}

impl Said {
    fn show(&mut self, host: &str) {
        for line in &self.lines[self.shown..] {
            errln!("{host} | {line}");
        }
        self.shown = self.lines.len();
    }
}

/// Runs `script` at `target` over a login that asks nothing on the terminal, so that several can go on
/// at once. What ssh writes is shown with the name of `host` when the login waits for somebody, or
/// once it succeeded; a failed one leaves it to the caller.
pub fn run(host: &str, target: &Target, script: &[String]) -> Result<Output> {
    let said = &Mutex::new(Said::default());
    let (ended, wait) = channel::<()>();
    let output = std::thread::scope(|scope| {
        scope.spawn(move || {
            while wait.recv_timeout(LOOK) == Err(RecvTimeoutError::Timeout) {
                let mut said = lock(said);
                if said.since.is_none_or(|since| since.elapsed() < PATIENCE) {
                    continue;
                }
                let first = said.shown == 0;
                said.show(host);
                if first {
                    errln!(
                        "belay: {host} has not let belay in yet. If it asks for something above, belay \
                         waits up to {} minutes for it.",
                        ssh::LOGIN_WAIT.as_secs() / 60
                    );
                }
            }
        });
        let listen = |line: &str| {
            let mut said = lock(said);
            said.since.get_or_insert_with(Instant::now);
            said.lines.push(line.to_string());
        };
        let output = ssh::run_until_stopped(
            target,
            Connection::UnattendedLogin,
            script,
            Stderr::To(&listen),
        );
        drop(ended);
        output
    })?;
    if !ssh::unreachable(&output) {
        lock(said).show(host);
    }
    Ok(output)
}

fn lock(said: &Mutex<Said>) -> MutexGuard<'_, Said> {
    said.lock().unwrap_or_else(PoisonError::into_inner)
}
