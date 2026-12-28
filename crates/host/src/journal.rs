//! Shows a trial's journal to someone who waits for it on this machine.

use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use belay_protocol::units;

/// Where the relayed lines go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relay {
    /// To stderr, as text.
    Text,
    /// To stdout, as journalctl's JSON, with the unit and the process of each line.
    Entries,
}

/// Relays the journal of the trial's units (worker, hooks, confirm, rollback and their timers), from its
/// start. With `own_group`, Ctrl-C does not end the relay before the rollback it asks for.
pub fn follow(id: &str, own_group: bool, relay: Relay) -> Option<Child> {
    let stream = match relay {
        Relay::Text => std::io::stderr().as_fd().try_clone_to_owned(),
        Relay::Entries => std::io::stdout().as_fd().try_clone_to_owned(),
    };
    let stream = match stream {
        Ok(fd) => fd,
        Err(error) => {
            eprintln!("belay: cannot relay the trial's journal: {error}");
            return None;
        }
    };
    let format: &[&str] = match relay {
        Relay::Text => &["--output=cat"],
        // Without `--all` a long line is null.
        Relay::Entries => &[
            "--output=json",
            "--all",
            "--output-fields=MESSAGE,_PID,_SYSTEMD_UNIT",
        ],
    };
    // The pattern, for the hooks, matches only units that have logged before journalctl starts. So the
    // others are named.
    let units = [
        format!("belay-*{id}*"),
        units::trial_service(id),
        units::confirm_service(id),
        units::rollback_service(id),
        units::rollback_activation_timer(id),
        units::rollback_confirm_timer(id),
    ];
    let mut journalctl = Command::new("journalctl");
    if own_group {
        journalctl.process_group(0);
    }
    let spawned = journalctl
        .args(["--follow", "--lines=all", "--no-pager", "--quiet"])
        .args(format)
        .args(units.map(|unit| format!("--unit={unit}")))
        .stdin(Stdio::null())
        .stdout(Stdio::from(stream))
        .spawn();
    match spawned {
        Ok(child) => Some(child),
        Err(error) => {
            eprintln!("belay: cannot relay the trial's journal: journalctl: {error}");
            None
        }
    }
}

/// Lets the relay catch up with what the units logged last, then ends it.
pub fn stop(relay: Option<Child>) {
    let Some(mut relay) = relay else {
        return;
    };
    if let Err(error) = Command::new("journalctl")
        .arg("--sync")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
    {
        eprintln!("belay: journalctl --sync: {error}");
    }
    std::thread::sleep(Duration::from_millis(500));
    // kill() fails only when journalctl already exited, which needs no action.
    let _ = relay.kill();
    let _ = relay.wait();
}
