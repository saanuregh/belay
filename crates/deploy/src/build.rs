//! Evaluating, building and copying the selected hosts' systems, before any host activates.
//!
//! Two lanes run in parallel: the local lane builds every locally built host in one
//! `nix build` and copies each closure to its host; the target lane copies each derivation and
//! builds it on the host. A copy the host rejects for its signatures falls back to the target
//! lane for that host, with the reason printed.

mod progress;

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;
use std::sync::{Mutex, PoisonError};

use serde::Deserialize;

use progress::Builds;

use crate::child::{self, Output, Stderr};
use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::{self, BuildOn, Outputs, Source};
use crate::nix_ui;
use crate::parallel;
use crate::reach::{Reached, Side};
use crate::ssh::{self, Connection, Target};
use crate::ui::progress::{self as rows, HostsStep, Step};
use crate::ui::{self, ColorMode, Palette, errln, notice};

/// What Nix prints when a store refuses a path for its signatures.
const SIGNATURE_ERRORS: [&str; 3] = [
    "lacks a signature",
    "not signed",
    "is not valid, so checking is not possible",
];

/// How many hosts one `nix eval` takes. Each adds about 400 MB.
const HOSTS_PER_EVALUATION: usize = 5;
/// How many `nix eval` run at once.
const EVALUATIONS: usize = 2;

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

/// Evaluates the named hosts' systems. Runs after the `beforeBuild` hooks, which may change what
/// they evaluate to.
pub fn evaluate(source: &Source, names: &[String]) -> BTreeMap<String, Result<Toplevel>> {
    let Known {
        mut systems,
        failed,
    } = evaluate_known(source, names);
    names
        .iter()
        .map(|name| {
            let system = systems.remove(name).ok_or_else(|| {
                let why = failed.iter().find(|(names, _)| names.contains(name));
                Error::failed(why.map_or_else(
                    || format!("the evaluation returned no system for {name}"),
                    |(_, error)| error.to_string(),
                ))
            });
            (name.clone(), system)
        })
        .collect()
}

/// The systems that could be evaluated.
#[derive(Debug, Default)]
pub struct Known {
    pub systems: BTreeMap<String, Toplevel>,
    /// Hosts evaluated together, and why that failed.
    pub failed: Vec<(Vec<String>, Error)>,
}

/// Evaluates the systems of the named hosts that `source` has, a few hosts to a process: one process
/// keeps every host it evaluated in memory until it ends.
pub fn evaluate_known(source: &Source, names: &[String]) -> Known {
    let chunks: Vec<&[String]> = names.chunks(HOSTS_PER_EVALUATION).collect();
    // Two progress bars would draw over each other.
    let stderr = if chunks.len() > 1 {
        Stderr::Forward(None)
    } else {
        rows::nix_stderr()
    };
    let step = (!source.may_ask()).then(|| {
        Step::start(match names {
            [name] => format!("evaluating {name}"),
            several => format!("evaluating {} systems", several.len()),
        })
    });
    let results = parallel::map(chunks, EVALUATIONS, |names| {
        (names, evaluate_together(source, names, stderr))
    });
    drop(step);
    let mut known = Known::default();
    for (names, result) in results {
        match result {
            Ok(systems) => known.systems.extend(systems),
            Err(error) => known.failed.push((names.to_vec(), error)),
        }
    }
    known
}

/// [`evaluate_known`], saying for which hosts it cannot tell the system.
pub fn known_or_say(source: Result<Source>, names: &[String]) -> BTreeMap<String, Toplevel> {
    let known = match source {
        Ok(source) => evaluate_known(&source, names),
        Err(error) => Known {
            failed: vec![(names.to_vec(), error)],
            ..Known::default()
        },
    };
    if !interrupt::interrupted() {
        for (_, error) in &known.failed {
            notice!(Warning, None, "cannot tell what would change: {error}");
        }
    }
    known.systems
}

fn evaluate_together(
    source: &Source,
    names: &[String],
    stderr: Stderr,
) -> Result<BTreeMap<String, Toplevel>> {
    interrupt::check()?;
    let argv = toplevels_command(source, names);
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    let output = child::capture(command, "nix eval", None, stderr)?;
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
    // One host's failure leaves the others' systems to build.
    if drvs.len() > 1 {
        argv.push("--keep-going".to_string());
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
        ui::plain_text(stdout.trim())
    )))
}

/// Builds every host's system and puts it in the host's store, returning each host's result by
/// name. Returns only when both lanes are done, so no host activates before every copy finished.
pub fn build_and_copy(
    hosts: &[Reached],
    evaluated: BTreeMap<String, Result<Toplevel>>,
    at_once: usize,
    color: ColorMode,
    all_lines: bool,
) -> BTreeMap<String, Result<Built>> {
    let mut toplevels = BTreeMap::new();
    let mut results = BTreeMap::new();
    for (name, toplevel) in evaluated {
        match toplevel {
            Ok(toplevel) => {
                toplevels.insert(name, toplevel);
            }
            Err(error) => {
                results.insert(name, Err(error));
            }
        }
    }
    let hosts = || {
        hosts
            .iter()
            .filter(|reached| toplevels.contains_key(&reached.host.name))
    };
    let nix_sshopts = ssh::nix_sshopts(std::env::var("NIX_SSHOPTS").ok().as_deref());
    let (local, target): (Vec<&Reached>, Vec<&Reached>) =
        hosts().partition(|reached| reached.build.side == Side::Local);
    say_where(&local, &target, Palette::stderr(color));
    // Use the live `rom` build graph only when the local lane owns stderr (no target builds
    // interleaved on the same terminal).
    let live_local = target.is_empty() && nix_ui::use_live_monitor(color);
    // A login that may ask something needs the terminal to itself.
    let builds = (at_once > 1 && !live_local)
        .then(|| {
            let here = (!local.is_empty()).then_some(None);
            let on_hosts = target.iter().map(|on| Some(on.host.name.clone()));
            Builds::start(here.into_iter().chain(on_hosts).collect(), all_lines)
        })
        .flatten();
    let lane = Lane {
        toplevels: &toplevels,
        nix_sshopts: &nix_sshopts,
        at_once,
        color,
        live_local,
        builds: builds.as_ref(),
        all_lines,
    };
    std::thread::scope(|scope| {
        let local = scope.spawn(|| {
            let built = lane.local(&local);
            if let Some(builds) = lane.builds {
                let ok = built.values().all(Result::is_ok);
                builds.ended(None, if ok { "done" } else { "failed" });
            }
            built
        });
        let on_target = parallel::map(target, at_once, |reached| {
            let built = lane.on_target(reached, &reached.build.reason);
            if let Some(builds) = lane.builds {
                let how = if built.is_ok() { "done" } else { "failed" };
                builds.ended(Some(&reached.host.name), how);
            }
            (reached.host.name.clone(), built)
        });
        results.extend(on_target);
        results.extend(child::joined(local));
        results
    })
}

/// Says where each host's system is built: all of them in one line on a terminal, with the reason only
/// where belay chose.
fn say_where(local: &[&Reached], target: &[&Reached], palette: Palette) {
    if !palette.styled {
        for reached in local.iter().chain(target) {
            errln!(
                "belay: {}: building {} ({})",
                reached.host.name,
                BuildOn::from(reached.build.side).words(),
                reached.build.reason
            );
        }
        return;
    }
    let sides: Vec<String> = [local, target]
        .into_iter()
        .filter_map(|side| {
            let names: Vec<&str> = side.iter().map(|on| on.host.name.as_str()).collect();
            let words = BuildOn::from(side.first()?.build.side).words();
            Some(format!("{} {words}", names.join(", ")))
        })
        .collect();
    if sides.is_empty() {
        return;
    }
    errln!(
        "{}",
        palette.step_heading(&format!("Building {}", sides.join("; ")))
    );
    for reached in target.iter().filter(|reached| reached.build.chosen) {
        let why = format!("{}: {}", reached.host.name, reached.build.reason);
        errln!("  {}", ui::wrap_indent(&why, 2, ui::terminal_width()));
    }
}

/// The local lane after its build, for the row of the builds.
fn copying(left: &BTreeSet<String>) -> String {
    if left.is_empty() {
        return "done".to_string();
    }
    let names: Vec<&str> = left.iter().map(String::as_str).collect();
    format!("copying to {}", names.join(", "))
}

struct Lane<'a> {
    toplevels: &'a BTreeMap<String, Toplevel>,
    nix_sshopts: &'a str,
    /// How many hosts are talked to at once.
    at_once: usize,
    color: ColorMode,
    live_local: bool,
    builds: Option<&'a Builds>,
    all_lines: bool,
}

impl Lane<'_> {
    fn toplevel(&self, host: &str) -> Result<&Toplevel> {
        self.toplevels
            .get(host)
            .ok_or_else(|| Error::failed(format!("no system was evaluated for {host}")))
    }

    fn nix(&self, argv: &[String], stderr: Stderr) -> Result<Output> {
        let mut command = Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .env("NIX_SSHOPTS", self.nix_sshopts);
        child::capture(command, "nix", None, stderr)
    }

    /// Runs a `nix build` whose lines go into the row, or where there is none to `otherwise`.
    fn build(
        &self,
        host: Option<&str>,
        otherwise: Stderr,
        run: impl FnOnce(Stderr) -> Result<Output>,
    ) -> Result<Output> {
        let Some(builds) = self.builds else {
            return run(otherwise);
        };
        let output = builds.watch(host, run)?;
        if !output.success() {
            // Its error says that the messages are above, so an interrupted build must not get that far.
            interrupt::check()?;
            builds.explain(host, &output.stderr);
        }
        Ok(output)
    }

    /// One `nix build` for every local host, then a copy to each.
    fn local(&self, hosts: &[&Reached]) -> BTreeMap<String, Result<Built>> {
        if hosts.is_empty() {
            return BTreeMap::new();
        }
        let drvs: Result<Vec<String>> = hosts
            .iter()
            .map(|reached| Ok(self.toplevel(&reached.host.name)?.drv.clone()))
            .collect();
        let built = drvs.and_then(|drvs| {
            let mut argv = local_build_command(&drvs);
            if self.live_local {
                argv.extend(["--log-format", "internal-json", "--verbose"].map(String::from));
                let mut command = Command::new(&argv[0]);
                command
                    .args(&argv[1..])
                    .env("NIX_SSHOPTS", self.nix_sshopts);
                let view = if self.all_lines {
                    nix_ui::View::Everything
                } else {
                    nix_ui::View::Running
                };
                nix_ui::run_monitored_nix(command, self.color, view).map(|(output, _)| output)
            } else {
                self.build(None, Stderr::Inherit, |stderr| self.nix(&argv, stderr))
            }
        });
        if let Some(builds) = self.builds {
            let ok = built.as_ref().is_ok_and(Output::success);
            let names = hosts.iter().map(|reached| reached.host.name.clone());
            let how = if ok {
                copying(&names.collect())
            } else {
                "failed".to_string()
            };
            builds.ended(None, how);
        }
        let why = match built {
            Ok(output) if output.success() => {
                return self.copy_all(hosts, |name| {
                    check_built(&output.stdout, self.toplevel(name)?, name)
                });
            }
            Ok(output) => format!("{}; nix's messages are above", output.status()),
            Err(error) => error.to_string(),
        };
        // Which of them it built before it failed.
        self.copy_all(hosts, |name| {
            let out = &self.toplevel(name)?.out;
            let valid = !interrupt::interrupted()
                && self
                    .nix(&nix(&["path-info", out]), Stderr::Capture)?
                    .success();
            if valid {
                Ok(())
            } else {
                Err(Error::failed(format!(
                    "building {name} here failed ({why})"
                )))
            }
        })
    }

    /// Copies the systems that `is_built` finds to their hosts.
    fn copy_all(
        &self,
        hosts: &[&Reached],
        is_built: impl Fn(&str) -> Result<()> + Sync,
    ) -> BTreeMap<String, Result<Built>> {
        let names = hosts.iter().map(|reached| reached.host.name.clone());
        let left: Mutex<BTreeSet<String>> = Mutex::new(names.clone().collect());
        // A login that may ask something needs the terminal to itself, and the builds have their own row.
        let step = (self.at_once > 1 && self.builds.is_none())
            .then(|| HostsStep::start("copying systems", "still copying", names));
        parallel::map(hosts.to_vec(), self.at_once, |reached| {
            let name = &reached.host.name;
            let copied = is_built(name).and_then(|()| self.copy(reached));
            if let Some(step) = &step {
                step.done(name);
            }
            if let Some(builds) = self.builds {
                let mut left = left.lock().unwrap_or_else(PoisonError::into_inner);
                left.remove(name);
                builds.ended(None, copying(&left));
            }
            (name.clone(), copied)
        })
        .into_iter()
        .collect()
    }

    fn copy(&self, reached: &Reached) -> Result<Built> {
        interrupt::check()?;
        let name = &reached.host.name;
        let toplevel = self.toplevel(name)?;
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
            notice!(
                Warning,
                Some(name),
                "the host rejected the copy's signatures ({rejection}); building \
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
        // A program that starts after belay was told to stop is not told again.
        interrupt::check()?;
        let prefixed = Stderr::Forward((self.at_once > 1).then_some(name));
        let output = self.build(Some(name), prefixed, |stderr| {
            ssh::run_until_stopped(
                &reached.target,
                Connection::Shared,
                &remote_build_command(&toplevel.drv),
                stderr,
            )
        })?;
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
