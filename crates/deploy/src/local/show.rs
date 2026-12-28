//! What the user sees of a build on this machine: the build tree, the package diff, and the same
//! switch without belay. Both `rom` and `dix` are compiled directly into `belay`.

use std::path::Path;
use std::process::Command;

use crate::cli::DeployGoal;
use crate::error::{Error, Result};
use crate::hooks::RunDir;
use crate::interrupt;
use crate::inventory::{Source, nix_string};
use crate::nix_ui;
use crate::ssh;
use crate::ui::{ColorMode, Palette};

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
pub fn build(
    source: &Source,
    host: &str,
    nix_args: &[String],
    run_dir: &RunDir,
    color: ColorMode,
    everything: bool,
) -> Result<String> {
    let link = run_dir.own().join("system");
    let link_text = link.to_string_lossy();
    // Without a live terminal, Nix's own lines are the better log.
    let live = nix_ui::use_live_monitor(color);
    let argv = build_command(source, host, &link_text, nix_args, live);
    let mut nix = Command::new(&argv[0]);
    nix.args(&argv[1..]);
    if live {
        let output = nix_ui::run_monitored_nix(nix, color, everything)?;
        if !output.success() {
            return Err(Error::failed(format!(
                "building {host}'s system failed ({}); nothing changed",
                output.status()
            )));
        }
    } else {
        let status = nix
            .status()
            .map_err(|source| Error::failed("cannot run `nix build`").with_source(source))?;
        interrupt::check()?;
        if !status.success() {
            return Err(Error::failed(format!(
                "building {host}'s system failed ({status}); nothing changed"
            )));
        }
    }
    let system = std::fs::canonicalize(&link).map_err(|source| {
        Error::failed("`nix build` made no link to the system").with_source(source)
    })?;
    Ok(system.to_string_lossy().into_owned())
}

/// Prints which packages differ. A diff that fails never stops a switch.
pub fn diff(old: &Path, new: &str, full: bool, palette: Palette) {
    nix_ui::print_local_diff(old, new, full, palette);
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
