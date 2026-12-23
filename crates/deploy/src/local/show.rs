//! What the user sees of a build on this machine: the build tree, the package diff, and the same
//! switch without belay. `rom` and `dix` are compiled in by `nix/package.nix`.

use std::io::IsTerminal;
use std::os::fd::AsFd;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use crate::cli::DeployGoal;
use crate::error::{Error, Result};
use crate::hooks::RunDir;
use crate::interrupt;
use crate::inventory::{Source, nix_string};
use crate::ssh;

const VIEWER: &str = match option_env!("BELAY_ROM") {
    Some(program) => program,
    None => "rom",
};
const DIFF: &str = match option_env!("BELAY_DIX") {
    Some(program) => program,
    None => "dix",
};

/// The `nix build` of `host`'s system. `link` keeps the result until the trial has a root of its
/// own; `for_viewer` logs what the viewer reads.
pub fn build_command(
    source: &Source,
    host: &str,
    link: &str,
    nix_args: &[String],
    for_viewer: bool,
) -> Vec<String> {
    let system = |configurations: &str| {
        format!(
            "{configurations}.{}.config.system.build.toplevel",
            nix_string(host)
        )
    };
    let mut argv: Vec<String> = [
        "nix",
        "--extra-experimental-features",
        "nix-command flakes",
        "build",
        "--out-link",
        link,
    ]
    .map(String::from)
    .to_vec();
    match source {
        Source::Flake(reference) | Source::Commit(reference) => argv.extend([
            // belay never changes the working tree; `nix flake lock` writes the lock file.
            "--no-write-lock-file".to_string(),
            format!("{reference}#{}", system("nixosConfigurations")),
        ]),
        Source::File { path, attr } => {
            argv.extend(["--file".to_string(), path.clone(), system(attr)]);
        }
    }
    if for_viewer {
        argv.extend(["--log-format", "internal-json", "--verbose"].map(String::from));
    }
    argv.extend(nix_args.iter().cloned());
    argv
}

/// Builds `host`'s system and returns its store path.
pub fn build(source: &Source, host: &str, nix_args: &[String], run_dir: &RunDir) -> Result<String> {
    let link = run_dir.own().join("system");
    let link_text = link.to_string_lossy();
    // Without a terminal, Nix's own lines are the better log.
    let viewer = if std::io::stderr().is_terminal() {
        viewer()
    } else {
        None
    };
    let argv = build_command(source, host, &link_text, nix_args, viewer.is_some());
    let mut nix = Command::new(&argv[0]);
    nix.args(&argv[1..]);
    let mut viewer = viewer;
    if let Some(input) = viewer.as_mut().and_then(|viewer| viewer.stdin.take()) {
        nix.stderr(Stdio::from(input));
    }
    let status = nix.status();
    // Closes belay's copy of the pipe, so the viewer sees the end of the log.
    drop(nix);
    if let Some(mut viewer) = viewer {
        // Only the display; Nix's status decides.
        let _ = viewer.wait();
    }
    let status =
        status.map_err(|source| Error::failed("cannot run `nix build`").with_source(source))?;
    interrupt::check()?;
    if !status.success() {
        return Err(Error::failed(format!(
            "building {host}'s system failed ({status}); nothing changed"
        )));
    }
    let system = std::fs::canonicalize(&link).map_err(|source| {
        Error::failed("`nix build` made no link to the system").with_source(source)
    })?;
    Ok(system.to_string_lossy().into_owned())
}

/// The viewer of Nix's log, or none when it cannot run.
fn viewer() -> Option<Child> {
    let stderr = std::io::stderr().as_fd().try_clone_to_owned().ok()?;
    Command::new(VIEWER)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(stderr))
        .spawn()
        .ok()
}

/// Prints which packages differ. A diff that fails never stops a switch.
pub fn diff(old: &Path, new: &str) {
    match Command::new(DIFF).arg("diff").arg(old).arg(new).status() {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("belay: warning: cannot show the package diff ({status})"),
        Err(error) => eprintln!("belay: warning: cannot show the package diff: {error}"),
    }
}

/// The command that makes the same switch without belay.
pub fn plain_switch(source: &Source, host: &str, goal: DeployGoal, nix_args: &[String]) -> String {
    let goal = match goal {
        DeployGoal::Switch => "switch",
        DeployGoal::Boot => "boot",
    };
    let mut words: Vec<String> = match source {
        Source::Flake(reference) | Source::Commit(reference) => {
            vec!["--flake".into(), format!("{reference}#{host}")]
        }
        Source::File { path, attr } => vec![
            "--file".into(),
            path.clone(),
            "--attr".into(),
            format!("{attr}.{host}"),
        ],
    };
    words.extend(nix_args.iter().cloned());
    format!("sudo nixos-rebuild {goal} {}", ssh::quote(&words))
}
