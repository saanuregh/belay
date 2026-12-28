//! What the user sees of a build on this machine: the build tree, the package diff, and the same
//! switch without belay. Both `rom` and `dix` are compiled directly into `belay`.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::cli::{DeployGoal, Global, LocalBuild};
use crate::error::{Error, Result};
use crate::hooks::RunDir;
use crate::interrupt;
use crate::inventory::{Source, nix_string};
use crate::nix_ui::{self, View, Work};
use crate::ssh;
use crate::ui::{self, Palette, errln};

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

/// A system that was built, and how long that took.
pub struct Built {
    pub system: String,
    pub took: Duration,
}

/// Builds `host`'s system and says that it did.
pub fn build(global: &Global, host: &str, options: &LocalBuild, run_dir: &RunDir) -> Result<Built> {
    let started = Instant::now();
    let palette = Palette::stderr(global.color);
    let link = run_dir.own().join("system");
    let link_text = link.to_string_lossy();
    // Without a live terminal, Nix's own lines are the better log.
    let live = nix_ui::use_live_monitor(global.color);
    let everything = global.verbose > 0;
    if palette.styled && (everything || !live) {
        errln!("{}", palette.step_heading(&format!("Building {host}")));
    }
    let argv = build_command(&global.source, host, &link_text, &options.nix_args, live);
    let mut nix = Command::new(&argv[0]);
    nix.args(&argv[1..]);
    let (status, work) = if live {
        let view = if everything {
            View::Everything
        } else {
            View::System(host)
        };
        let (output, work) = nix_ui::run_monitored_nix(nix, global.color, view)?;
        ((!output.success()).then(|| output.status()), work)
    } else {
        let status = nix
            .status()
            .map_err(|source| Error::failed("cannot run `nix build`").with_source(source))?;
        interrupt::check()?;
        let failed = (!status.success()).then(|| status.to_string());
        (failed, Work::default())
    };
    if let Some(status) = status {
        return Err(Error::failed(format!(
            "building {host}'s system failed ({status}); nothing changed"
        )));
    }
    let system = std::fs::canonicalize(&link).map_err(|source| {
        Error::failed("`nix build` made no link to the system").with_source(source)
    })?;
    let took = started.elapsed();
    if palette.styled {
        let seconds = ui::format_seconds(took.as_secs());
        errln!(
            "{} {}{}",
            palette.check_mark(),
            palette.bold(&format!("built {host}")),
            palette.dim(&format!(" · {seconds}{}", work.words()))
        );
    }
    Ok(Built {
        system: system.to_string_lossy().into_owned(),
        took,
    })
}

/// Prints which packages `new` changes. A diff that fails never stops a switch.
pub fn changes(global: &Global, new: &str) {
    let palette = Palette::stdout(global.color);
    nix_ui::print_local_diff(Path::new(super::CURRENT), new, global.verbose > 0, palette);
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
