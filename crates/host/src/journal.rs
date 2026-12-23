//! Shows a trial's journal to someone who waits for it on this machine.

use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Relays the trial's units' journal (worker, hooks, confirm, rollback) to stderr, from its start.
/// With `own_group`, Ctrl-C does not end the relay before the rollback it asks for.
pub fn follow(id: &str, own_group: bool) -> Option<Child> {
    let stderr = match std::io::stderr().as_fd().try_clone_to_owned() {
        Ok(fd) => fd,
        Err(error) => {
            eprintln!("belay: cannot relay the trial's journal: {error}");
            return None;
        }
    };
    let mut journalctl = Command::new("journalctl");
    if own_group {
        journalctl.process_group(0);
    }
    let spawned = journalctl
        .args([
            "--follow",
            "--lines=all",
            "--output=cat",
            "--no-pager",
            "--quiet",
            &format!("--unit=belay-*{id}*"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(stderr))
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
