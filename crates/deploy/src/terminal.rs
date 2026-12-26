//! Questions and interactive pickers on the operator's terminal.

use std::fs::OpenOptions;
use std::io::{IsTerminal, Read, Write};

use demand::{Confirm, DemandOption, MultiSelect};

use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::Host;
use crate::ui::errln;
use crate::ui::{self, Palette};

/// Whether someone can read and answer here.
pub fn present() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Plain `[y/N]` question on `/dev/tty`. Used where exact prompt text is part of the interactive
/// contract (e.g. `belay switch --ask` and `belay rollback`). No terminal, Ctrl-C, or any answer
/// other than yes means no.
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

/// Restores terminal cursor visibility and `belay`'s non-`SA_RESTART` `SIGINT` handler after any
/// `demand` widget returns (even on Ctrl-C across consecutive prompts in one process).
pub fn finish_demand() {
    let _ = console::Term::stderr().show_cursor();
    interrupt::restore_ctrl_c();
}

/// Styled yes/no confirmation backed by `demand::Confirm` when running on a styled terminal,
/// falling back to plain [`yes`] when unstyled. Always defaults to No for safety.
pub fn confirm(question: &str, description: Option<&str>, palette: Palette) -> bool {
    if !present() {
        return false;
    }
    if !palette.styled {
        if let Some(desc) = description
            && !desc.is_empty()
        {
            errln!("{desc}");
        }
        return yes(question);
    }
    let _pause = crate::ui::progress::PauseGuard::acquire();
    let theme = ui::prompt_theme(palette);
    let mut prompt = Confirm::new(question)
        .affirmative("Yes")
        .negative("No")
        .selected(false)
        .theme(&theme);
    if let Some(desc) = description
        && !desc.is_empty()
    {
        prompt = prompt.description(desc);
    }
    let result = prompt.run();
    finish_demand();
    match result {
        Ok(answer) => !interrupt::interrupted() && answer,
        Err(_) => false,
    }
}

/// Fuzzy multi-select picker backed by `demand::MultiSelect` for choosing target hosts from an
/// evaluated inventory (`belay deploy --pick`, `belay restart --pick`).
pub fn pick_hosts(hosts: &[Host], title: &str, palette: Palette) -> Result<Vec<Host>> {
    if hosts.is_empty() {
        return Err(Error::usage("no deployable hosts to choose from"));
    }
    let _pause = crate::ui::progress::PauseGuard::acquire();
    let theme = ui::prompt_theme(palette);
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
        std::io::ErrorKind::Interrupted => Error::refused("selection cancelled; nothing changed"),
        _ => Error::refused("could not read host selection from terminal").with_source(err),
    })?;
    interrupt::check()?;
    let selected: Vec<Host> = hosts
        .iter()
        .filter(|host| chosen.contains(&host.name.as_str()))
        .cloned()
        .collect();
    if selected.is_empty() {
        return Err(Error::refused("no hosts selected; nothing changed"));
    }
    Ok(selected)
}
