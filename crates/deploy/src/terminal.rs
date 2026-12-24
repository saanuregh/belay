//! Questions on the operator's terminal.

use std::fs::OpenOptions;
use std::io::{IsTerminal, Read, Write};

use crate::interrupt;

/// Whether someone can read and answer here.
pub fn present() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Asks `question` on the terminal. No terminal, Ctrl-C, or any answer but yes means no.
pub fn yes(question: &str) -> bool {
    let _pause = crate::ui::progress::PauseGuard::acquire();
    let Ok(mut tty) = OpenOptions::new().read(true).write(true).open("/dev/tty") else {
        return false;
    };
    let asked = tty
        .write_all(format!("{question} [y/N] ").as_bytes())
        .and_then(|()| tty.flush());
    if asked.is_err() {
        return false;
    }
    // One read is one line. Read directly, because a buffered reader retries a read that Ctrl-C
    // interrupted.
    let mut answer = [0; 64];
    let Ok(length) = tty.read(&mut answer) else {
        return false;
    };
    let reply = answer[..length].trim_ascii();
    !interrupt::interrupted()
        && (reply.eq_ignore_ascii_case(b"y") || reply.eq_ignore_ascii_case(b"yes"))
}
