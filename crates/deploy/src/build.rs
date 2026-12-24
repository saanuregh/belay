//! Evaluating, building and copying the selected hosts' systems, before any host activates.
//!
//! Two lanes run in parallel: the local lane builds every locally built host in one
//! `nix build` and copies each closure to its host; the target lane copies each derivation and
//! builds it on the host. A copy the host rejects for its signatures falls back to the target
//! lane for that host, with the reason printed.

use std::collections::BTreeMap;
use std::process::Command;

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::{self, Outputs, Source};
use crate::nix_ui;
use crate::reach::{Reached, Side};
use crate::ssh::{self, Connection, Stderr, Target};
use crate::ui::ColorMode;

/// What Nix prints when a store refuses a path for its signatures.
const SIGNATURE_ERRORS: [&str; 3] = [
    "lacks a signature",
    "not signed",
    "is not valid, so checking is not possible",
];

/// A host's system: its derivation and the output path it builds.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Toplevel {
    pub drv: String,
    pub out: String,
}

/// A host's system, built and present in the host's store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub toplevel: String,
    pub side: Side,
    pub reason: String,
}

pub fn is_signature_error(text: &str) -> bool {
    let text = text.to_lowercase();
    SIGNATURE_ERRORS.iter().any(|marker| text.contains(marker))
}

/// A `nix` argv for the commands that need no flakes.
pub fn nix(words: &[&str]) -> Vec<String> {
    ["nix", "--extra-experimental-features", "nix-command"]
        .iter()
        .chain(words)
        .map(|word| word.to_string())
        .collect()
}

/// `nix eval` of the named hosts' toplevel `drvPath` and `outPath`. Evaluating `drvPath` writes
/// the derivations to the local store.
pub fn toplevels_command(source: &Source, names: &[String]) -> Vec<String> {
    inventory::eval_with(
        source,
        Outputs::Configurations,
        format!(
            "configurations: builtins.mapAttrs (name: host: {{ \
             drv = host.config.system.build.toplevel.drvPath; \
             out = host.config.system.build.toplevel.outPath; \
             }}) ({})",
            inventory::chosen(Some(names))
        ),
    )
}

pub fn parse_toplevels(json: &str) -> Result<BTreeMap<String, Toplevel>> {
    serde_json::from_str(json)
        .map_err(|source| Error::failed("cannot read the evaluated systems").with_source(source))
}

/// The named hosts' systems; each must have one.
pub fn all_of(
    mut all: BTreeMap<String, Toplevel>,
    names: &[String],
) -> Result<BTreeMap<String, Toplevel>> {
    names
        .iter()
        .map(|name| {
            all.remove(name)
                .map(|toplevel| (name.clone(), toplevel))
                .ok_or_else(|| {
                    Error::failed(format!("the evaluation returned no system for {name}"))
                })
        })
        .collect()
}

/// Evaluates the named hosts' systems. Runs after the `beforeBuild` hooks, which may change what
/// they evaluate to.
pub fn evaluate(source: &Source, names: &[String]) -> Result<BTreeMap<String, Toplevel>> {
    all_of(evaluate_known(source, names)?, names)
}

/// Evaluates the systems of the named hosts that `source` has.
pub fn evaluate_known(source: &Source, names: &[String]) -> Result<BTreeMap<String, Toplevel>> {
    let argv = toplevels_command(source, names);
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    let output = ssh::capture(command, "nix eval", None, Stderr::Inherit)?;
    if !output.success() {
        return Err(Error::failed(format!(
            "evaluating the systems of {} failed ({}); nix's messages are above",
            names.join(", "),
            output.status()
        )));
    }
    parse_toplevels(&output.stdout)
}

/// One `nix build` of the derivations, each once.
pub fn local_build_command(drvs: &[String]) -> Vec<String> {
    let mut argv = nix(&["build", "--no-link", "--print-out-paths"]);
    for drv in drvs {
        let installable = format!("{drv}^out");
        if !argv.contains(&installable) {
            argv.push(installable);
        }
    }
    argv
}

/// Copies a built closure; the host substitutes what it can from its own caches. Without
/// `check_sigs` (a root or trusted login) the host takes unsigned paths.
pub fn copy_command(target: &Target, out: &str, check_sigs: bool) -> Vec<String> {
    let url = ssh::store_url(target);
    let mut argv = nix(&["copy", "--to", &url, "--substitute-on-destination"]);
    if !check_sigs {
        argv.push("--no-check-sigs".to_string());
    }
    argv.push(out.to_string());
    argv
}

pub fn copy_derivation_command(target: &Target, drv: &str) -> Vec<String> {
    nix(&["copy", "--derivation", "--to", &ssh::store_url(target), drv])
}

/// The remote `nix build` of a copied derivation.
pub fn remote_build_command(drv: &str) -> Vec<String> {
    nix(&[
        "build",
        &format!("{drv}^out"),
        "--no-link",
        "--print-out-paths",
    ])
}

/// Checks that a build printed the evaluated output path.
pub fn check_built(stdout: &str, toplevel: &Toplevel, host: &str) -> Result<()> {
    if stdout.lines().any(|line| line.trim() == toplevel.out) {
        return Ok(());
    }
    Err(Error::failed(format!(
        "building {host} did not print {}; it printed: {}",
        toplevel.out,
        stdout.trim()
    )))
}

/// Builds every host's system and puts it in the host's store, returning each host's result by
/// name. Returns only when both lanes are done, so no host activates before every copy finished.
pub fn build_and_copy(
    hosts: &[Reached],
    toplevels: &BTreeMap<String, Toplevel>,
    color: ColorMode,
) -> BTreeMap<String, Result<Built>> {
    let nix_sshopts = ssh::nix_sshopts(std::env::var("NIX_SSHOPTS").ok().as_deref());
    let (local, target): (Vec<&Reached>, Vec<&Reached>) = hosts
        .iter()
        .partition(|reached| reached.build.side == Side::Local);
    for reached in hosts {
        let side = match reached.build.side {
            Side::Local => "here",
            Side::Target => "on the host",
        };
        eprintln!(
            "belay: {}: building {side} ({})",
            reached.host.name, reached.build.reason
        );
    }
    let lane = Lane {
        toplevels,
        nix_sshopts: &nix_sshopts,
        color,
        // Use the live `rom` build graph only when the local lane owns stderr (no target builds
        // interleaved on the same terminal).
        live_local: target.is_empty() && nix_ui::use_live_monitor(color),
    };
    std::thread::scope(|scope| {
        let local = scope.spawn(|| lane.local(&local));
        let mut results: BTreeMap<String, Result<Built>> = target
            .iter()
            .map(|reached| {
                let built = lane.on_target(reached, &reached.build.reason);
                (reached.host.name.clone(), built)
            })
            .collect();
        results.extend(
            local
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        );
        results
    })
}

struct Lane<'a> {
    toplevels: &'a BTreeMap<String, Toplevel>,
    nix_sshopts: &'a str,
    color: ColorMode,
    live_local: bool,
}

impl Lane<'_> {
    fn toplevel(&self, host: &str) -> Result<&Toplevel> {
        self.toplevels
            .get(host)
            .ok_or_else(|| Error::failed(format!("no system was evaluated for {host}")))
    }

    fn nix(&self, argv: &[String], stderr: Stderr) -> Result<ssh::Output> {
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .env("NIX_SSHOPTS", self.nix_sshopts);
        ssh::capture(command, "nix", None, stderr)
    }

    /// One `nix build` for every local host, then a copy to each.
    fn local(&self, hosts: &[&Reached]) -> BTreeMap<String, Result<Built>> {
        if hosts.is_empty() {
            return BTreeMap::new();
        }
        let names: Vec<&str> = hosts
            .iter()
            .map(|reached| reached.host.name.as_str())
            .collect();
        let drvs: Result<Vec<String>> = names
            .iter()
            .map(|name| Ok(self.toplevel(name)?.drv.clone()))
            .collect();
        let built = drvs.and_then(|drvs| {
            let mut argv = local_build_command(&drvs);
            if self.live_local {
                argv.extend(["--log-format", "internal-json", "--verbose"].map(String::from));
                let mut command = Command::new(&argv[0]);
                command
                    .args(&argv[1..])
                    .env("NIX_SSHOPTS", self.nix_sshopts);
                nix_ui::run_monitored_nix(command, self.color)
            } else {
                self.nix(&argv, Stderr::Inherit)
            }
        });
        let stdout = match built {
            Ok(output) if output.success() => output.stdout,
            failed => {
                let why = match failed {
                    Ok(output) => format!("{}; nix's messages are above", output.status()),
                    Err(error) => error.to_string(),
                };
                return names
                    .iter()
                    .map(|name| {
                        let error = Error::failed(format!(
                            "building {} here failed ({why})",
                            names.join(", ")
                        ));
                        (name.to_string(), Err(error))
                    })
                    .collect();
            }
        };
        hosts
            .iter()
            .map(|reached| (reached.host.name.clone(), self.copy(reached, &stdout)))
            .collect()
    }

    fn copy(&self, reached: &Reached, built: &str) -> Result<Built> {
        interrupt::check()?;
        let name = &reached.host.name;
        let toplevel = self.toplevel(name)?;
        check_built(built, toplevel, name)?;
        let argv = copy_command(&reached.target, &toplevel.out, reached.build.check_sigs);
        let output = self.nix(&argv, Stderr::Capture)?;
        if output.success() {
            return Ok(Built {
                toplevel: toplevel.out.clone(),
                side: Side::Local,
                reason: reached.build.reason.clone(),
            });
        }
        if is_signature_error(&output.stderr) {
            let rejection = output
                .stderr
                .lines()
                .find(|line| is_signature_error(line))
                .unwrap_or_default()
                .trim();
            eprintln!(
                "belay: {name}: the host rejected the copy's signatures ({rejection}); building \
                 on the host instead"
            );
            let reason = format!("the host rejected the copy's signatures: {rejection}");
            return self.on_target(reached, &reason);
        }
        Err(Error::failed(format!(
            "copying {name}'s system to {} failed ({}): {}",
            ssh::store_url(&reached.target),
            output.status(),
            output.stderr.trim()
        )))
    }

    /// Copies the derivation to the host and builds it there.
    fn on_target(&self, reached: &Reached, reason: &str) -> Result<Built> {
        interrupt::check()?;
        let name = &reached.host.name;
        let toplevel = self.toplevel(name)?;
        let copy = self.nix(
            &copy_derivation_command(&reached.target, &toplevel.drv),
            Stderr::Capture,
        )?;
        if !copy.success() {
            return Err(Error::failed(format!(
                "copying {name}'s derivation to {} failed ({}): {}",
                ssh::store_url(&reached.target),
                copy.status(),
                copy.stderr.trim()
            )));
        }
        let output = ssh::run(
            &reached.target,
            Connection::Shared,
            &remote_build_command(&toplevel.drv),
            None,
            Stderr::Inherit,
        )?;
        if !output.success() {
            return Err(Error::failed(format!(
                "building {name} on the host failed ({}); its messages are above",
                output.status()
            )));
        }
        check_built(&output.stdout, toplevel, name)?;
        Ok(Built {
            toplevel: toplevel.out.clone(),
            side: Side::Target,
            reason: reason.to_string(),
        })
    }
}

#[cfg(test)]
mod tests;
