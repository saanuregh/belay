//! A login that may take the operator's time. A server can hold one open until something happens
//! elsewhere, such as an approval in a browser, and says what in a message before it lets anyone in.

use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::child::{Output, Stderr};
use crate::error::Result;
use crate::ssh::{self, Connection, Target};
use crate::ui::{self, errln};

/// When several log in at once, one that goes on for this long after a message may wait for somebody,
/// who then has to see it. One that ends sooner says so itself.
const PATIENCE: Duration = Duration::from_secs(3);
const LOOK: Duration = Duration::from_millis(100);

/// What ssh wrote.
#[derive(Default)]
struct Said {
    bytes: Vec<u8>,
    since: Option<Instant>,
    /// How many of the bytes were shown.
    shown: usize,
}

impl Said {
    /// Shows what is new, also a last line that has no end yet, because ssh writes no more until the
    /// login is done.
    fn show(&mut self, prefix: &str) {
        let new = String::from_utf8_lossy(&self.bytes[self.shown..]);
        for line in ui::plain_text(&new).lines() {
            errln!("{prefix}{line}");
        }
        self.shown = self.bytes.len();
    }
}

/// Runs `script` at `target` over a [`Connection::Login`], and shows what ssh writes as it comes. Over a
/// [`Connection::UnattendedLogin`], several of which go on at once, it shows that with the name of `host`,
/// and only when the login takes long or succeeded; a failed one leaves it to the caller.
pub fn run(
    host: &str,
    target: &Target,
    connection: Connection,
    script: &[String],
) -> Result<Output> {
    let alone = connection == Connection::Login;
    let (prefix, patience) = if alone {
        (String::new(), Duration::ZERO)
    } else {
        (format!("{host} | "), PATIENCE)
    };
    let said = &Mutex::new(Said::default());
    let (ended, wait) = channel::<()>();
    let output = std::thread::scope(|scope| {
        let prefix = &prefix;
        scope.spawn(move || {
            while wait.recv_timeout(LOOK) == Err(RecvTimeoutError::Timeout) {
                let mut said = lock(said);
                if said.since.is_none_or(|since| since.elapsed() < patience) {
                    continue;
                }
                let first = said.shown == 0;
                said.show(prefix);
                if first && !alone {
                    errln!(
                        "belay: {host} has not answered yet. If it asks for something above, belay \
                         waits up to {} minutes for it.",
                        ssh::LOGIN_WAIT.as_secs() / 60
                    );
                }
            }
        });
        let listen = |bytes: &[u8]| {
            let mut said = lock(said);
            said.since.get_or_insert_with(Instant::now);
            said.bytes.extend_from_slice(bytes);
        };
        let output = ssh::run_until_stopped(target, connection, script, Stderr::To(&listen));
        drop(ended);
        output
    })?;
    if alone || !ssh::unreachable(&output) {
        lock(said).show(&prefix);
    }
    Ok(output)
}

fn lock(said: &Mutex<Said>) -> MutexGuard<'_, Said> {
    said.lock().unwrap_or_else(PoisonError::into_inner)
}
