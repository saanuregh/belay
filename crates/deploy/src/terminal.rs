//! Questions and interactive pickers on the operator's terminal.

use std::fs::OpenOptions;
use std::io::{IsTerminal, Read, Write};

use demand::{DemandOption, MultiSelect};
use nix::sys::termios::{FlushArg, tcflush};

use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::Host;
use crate::ui;

/// Whether someone can read and answer here.
pub fn present() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Asks a `[y/N]` question on `/dev/tty`. No terminal, Ctrl-C, or any answer other than yes means no.
pub fn yes(question: &str) -> bool {
    answer(&format!("{question} [y/N]")).is_some_and(|reply| is(&reply, "yes"))
}

/// Whether `reply` is `word` or its first letter.
pub fn is(reply: &str, word: &str) -> bool {
    reply.eq_ignore_ascii_case(word) || reply.eq_ignore_ascii_case(&word[..1])
}

/// Asks on `/dev/tty` and returns the line typed: the one way belay asks for a yes. `None` without a
/// terminal or after Ctrl-C.
pub fn answer(question: &str) -> Option<String> {
    let _pause = crate::ui::progress::PauseGuard::acquire();
    let mut tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    // What was typed before the question does not answer it.
    let _ = tcflush(&tty, FlushArg::TCIFLUSH);
    tty.write_all(format!("{question} ").as_bytes())
        .and_then(|()| tty.flush())
        .ok()?;
    // One read is one line. Read directly, because a buffered reader retries a read that Ctrl-C
    // interrupted.
    let mut answer = [0; 64];
    let length = tty.read(&mut answer).ok()?;
    let reply = String::from_utf8_lossy(answer[..length].trim_ascii()).into_owned();
    (!interrupt::interrupted()).then_some(reply)
}

/// Restores terminal cursor visibility and `belay`'s non-`SA_RESTART` `SIGINT` handler after any
/// `demand` widget returns (even on Ctrl-C across consecutive prompts in one process).
pub fn finish_demand() {
    let _ = console::Term::stderr().show_cursor();
    interrupt::restore_ctrl_c();
}

/// Fuzzy multi-select picker backed by `demand::MultiSelect` for choosing target hosts from an
/// evaluated inventory (`belay deploy --pick`, `belay restart --pick`).
pub fn pick_hosts(hosts: &[Host], title: &str) -> Result<Vec<Host>> {
    if hosts.is_empty() {
        return Err(Error::usage("no deployable hosts to choose from"));
    }
    let _pause = crate::ui::progress::PauseGuard::acquire();
    let theme = ui::prompt_theme();
    let options: Vec<DemandOption<&str>> = hosts
        .iter()
        .map(|host| {
            let mut detail = format!("wave {}", host.deploy.wave);
            if !host.deploy.tags.is_empty() {
                let tags: Vec<String> = host.deploy.tags.iter().map(|t| format!("@{t}")).collect();
                detail.push_str(&format!(" · {}", tags.join(" ")));
            }
            if let Some(addr) = host.deploy.addresses.first()
                && addr != &host.name
            {
                detail.push_str(&format!(" · {addr}"));
            }
            DemandOption::new(host.name.as_str())
                .label(&host.name)
                .description(&detail)
        })
        .collect();
    let result = MultiSelect::new(title)
        .description("Space to toggle, type `/` to filter, Enter to confirm")
        .filterable(true)
        .min(1)
        .options(options)
        .theme(&theme)
        .run();
    finish_demand();
    let chosen = result.map_err(|err| match err.kind() {
        std::io::ErrorKind::Interrupted => Error::declined("nothing chosen; nothing changed"),
        _ => Error::refused("could not read host selection from terminal").with_source(err),
    })?;
    interrupt::check()?;
    let selected: Vec<Host> = hosts
        .iter()
        .filter(|host| chosen.contains(&host.name.as_str()))
        .cloned()
        .collect();
    if selected.is_empty() {
        return Err(Error::declined("nothing chosen; nothing changed"));
    }
    Ok(selected)
}
