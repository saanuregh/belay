//! The reach phase: before any secret or build, every selected host is reached over a fresh SSH
//! connection, its current engine is asked for its status (a pending trial refuses the host),
//! and the trust probe decides where its system is built.
//!
//! A host accepts a system built on the operator's machine when the login is root, the login
//! is a trusted Nix user, or the host's live `trusted-public-keys` contain the operator's signing
//! key (`build.signingPublicKeyFile`). The probe needs no sudo.

mod contact;
mod login;

use std::collections::BTreeMap;
use std::process::Command;

use belay_protocol::{Protection, Report, TrialReport, exit};
use serde::Deserialize;

use crate::child::{self, Stderr};
use crate::engine;
use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::{BuildOn, Host};
use crate::parallel;
use crate::report::next::Typed;
use crate::report::word;
use crate::settings::Settings;
use crate::ssh::{self, Target};
use crate::sudo::Login;
use crate::ui::progress::Step;

pub use contact::{
    Contact, Contacts, contact_all, contact_each, contacting, try_contact, written_at,
};

/// The engine every belay host carries in its running system.
pub const ENGINE: &str = "/run/current-system/bin/belay-host";
/// A link to the engine's program itself, where [`ENGINE`] is a script.
pub const LINKED_ENGINE: &str = "/run/current-system/sw/bin/belay-host";

/// Prints the login's uid, where the engine's program is, the live trusted-public-keys (or, when `nix
/// config show` fails, its messages on one line), and the engine's `status --json` after its exit
/// status, or `engine=absent`.
const PROBE: &str = r#"printf 'uid=%s\n' "$(id -u)"
printf 'engine-path=%s\n' "$(readlink -e "$2" 2>/dev/null)"
show() { nix --extra-experimental-features nix-command config show trusted-public-keys; }
if keys=$(show 2>/dev/null); then
  printf 'trusted-public-keys=%s\n' "$keys"
else
  printf 'trusted-public-keys-error=%s\n' "$(show 2>&1 >/dev/null | tr '\n' ' ')"
fi
if [ -x "$1" ]; then
  report=$("$1" status --json)
  printf 'engine=%s\n%s\n' "$?" "$report"
else
  echo engine=absent
fi"#;

/// What the probe script printed.
#[derive(Debug)]
pub struct Probe {
    pub uid: u32,
    /// Where the engine's program is in the store.
    pub engine_path: Option<String>,
    /// The live trusted-public-keys, or why `nix config show` did not tell them.
    pub trusted_keys: Result<Vec<String>, String>,
    /// The engine's exit status and report; `None` on a host not yet on belay.
    pub engine: Option<(Option<i32>, Report)>,
}

/// Why a host accepts, or does not accept, a system built elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    Root,
    TrustedUser,
    SigningKey,
    /// Not accepted, and why.
    None(String),
}

/// Where a host's system is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Local,
    Target,
}

impl From<Side> for BuildOn {
    fn from(side: Side) -> Self {
        match side {
            Side::Local => BuildOn::Local,
            Side::Target => BuildOn::Target,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildPlan {
    pub side: Side,
    pub reason: String,
    /// Whether belay chose the side (`buildOn = auto`).
    pub chosen: bool,
    /// Whether the host checks signatures on a copy; false when the login may skip them (root or
    /// a trusted user), so an unsigned local build is accepted.
    pub check_sigs: bool,
}

/// A host after the reach phase.
#[derive(Debug, Clone)]
pub struct Reached {
    pub host: Host,
    /// The address and login every later call uses.
    pub target: Target,
    /// The login is root, so no sudo is needed.
    pub root: bool,
    /// The current engine's status; `None` on a host not yet on belay.
    pub engine: Option<Report>,
    pub build: BuildPlan,
}

impl Reached {
    pub fn login(&self) -> Login<'_> {
        Login {
            name: &self.host.name,
            target: &self.target,
            root: self.root,
        }
    }

    /// The boot protection the current engine reports.
    pub fn protection(&self) -> Option<Protection> {
        Some(self.engine.as_ref()?.boot.as_ref()?.protection)
    }
}

/// What the operator's machine brings to the trust probe.
#[derive(Debug, Clone)]
pub struct Operator {
    /// The systems this machine builds: `system` and `extra-platforms`.
    pub systems: Vec<String>,
    signing_key: SigningKey,
}

#[derive(Debug, Clone)]
enum SigningKey {
    Unset,
    Key(String),
    /// The file named in the settings cannot be read; the message says why.
    Unreadable(String),
}

/// Reads the local Nix configuration and the operator's signing public key.
pub fn operator(settings: &Settings) -> Result<Operator> {
    let mut command = Command::new("nix");
    command.args([
        "--extra-experimental-features",
        "nix-command",
        "config",
        "show",
    ]);
    let output = child::capture(command, "nix config show", None, Stderr::Forward(None))?;
    if !output.success() {
        return Err(Error::failed(format!(
            "`nix config show` failed ({}); its messages are above",
            output.status()
        )));
    }
    let systems = parse_config_show(&output.stdout)?;
    let signing_key = match &settings.build.signing_public_key_file {
        None => SigningKey::Unset,
        Some(path) => match std::fs::read_to_string(path) {
            Ok(text) if !text.trim().is_empty() => SigningKey::Key(text.trim().to_string()),
            Ok(_) => SigningKey::Unreadable(format!("the signing key file {path} is empty")),
            Err(error) => {
                SigningKey::Unreadable(format!("cannot read the signing key file {path}: {error}"))
            }
        },
    };
    Ok(Operator {
        systems,
        signing_key,
    })
}

/// What the reach phase found.
#[derive(Debug)]
pub struct Reach {
    pub reached: Vec<Reached>,
    /// The hosts that cannot be deployed now, and why.
    pub refused: Vec<(String, Error)>,
    /// How many of the reached hosts may be talked to at once.
    pub at_once: usize,
}

impl Reach {
    /// Refuses the run (exit 3) when any host was refused.
    pub fn complete(mut self) -> Result<(Vec<Reached>, usize)> {
        match self.refused.len() {
            0 => Ok((self.reached, self.at_once)),
            1 => Err(self.refused.remove(0).1),
            count => Err(Error::refused(format!(
                "{count} hosts were refused before any change:\n{}",
                self.refused
                    .iter()
                    .map(|(_, error)| format!("  - {error}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ))),
        }
    }
}

/// Reaches every host at its first address that answers (or the one `addresses` names). A host that
/// cannot be reached or has a trial pending is refused. `build_on` overrides the hosts' `buildOn`.
pub fn reach_all(
    hosts: &[Host],
    operator: &Operator,
    build_on: Option<BuildOn>,
    addresses: &BTreeMap<String, String>,
) -> Result<Reach> {
    let Contacts { found, at_once } = contact_all(hosts, addresses);
    let contacted: Vec<_> = hosts.iter().zip(found).collect();
    // A login that may ask something needs the terminal to itself.
    let _step = (at_once > 1).then(|| Step::start("reading the hosts' Nix trust"));
    let results = parallel::map(contacted, at_once, |(host, found)| {
        let wanted = build_on.unwrap_or(host.deploy.build_on);
        found.and_then(|contacted| reach(host, contacted, wanted, operator))
    });
    interrupt::check()?;
    let mut reach = Reach {
        reached: Vec::new(),
        refused: Vec::new(),
        at_once,
    };
    for (host, result) in hosts.iter().zip(results) {
        match result {
            Ok(reached) => reach.reached.push(reached),
            Err(error) => reach.refused.push((host.name.clone(), error)),
        }
    }
    Ok(reach)
}

/// Decides what a deploy does with a host that answered.
fn reach(
    host: &Host,
    (target, probe): (Target, Probe),
    wanted: BuildOn,
    operator: &Operator,
) -> Result<Reached> {
    let name = &host.name;
    let (code, engine) = match probe.engine {
        Some((code, report)) => (code, Some(report)),
        None => (None, None),
    };
    if let Some(report) = &engine
        && let Some(refusal) = pending_trial(name, code, report)
    {
        return Err(refusal);
    }
    let root = probe.uid == 0;
    let (build, _) = plan_build(host, &target, root, &probe.trusted_keys, wanted, operator)?;
    Ok(Reached {
        host: host.clone(),
        target,
        root,
        engine,
        build,
    })
}

/// Where the host's system is built, and whether the host accepts it from here when that matters.
pub fn plan_build(
    host: &Host,
    target: &Target,
    root: bool,
    keys: &Result<Vec<String>, String>,
    wanted: BuildOn,
    operator: &Operator,
) -> Result<(BuildPlan, Option<Trust>)> {
    let trust = needs_trust(wanted, &host.system, &operator.systems)
        .then(|| probe_trust(target, root, keys, operator))
        .transpose()?;
    let build = decide(wanted, &host.system, &operator.systems, trust.as_ref());
    Ok((build, trust))
}

fn probe_trust(
    target: &Target,
    root: bool,
    keys: &Result<Vec<String>, String>,
    operator: &Operator,
) -> Result<Trust> {
    if root {
        return Ok(Trust::Root);
    }
    let url = ssh::store_url(target);
    let mut command = Command::new("nix");
    command
        .args([
            "--extra-experimental-features",
            "nix-command",
            "store",
            "info",
        ])
        .args(["--store", &url, "--json"])
        .env(
            "NIX_SSHOPTS",
            ssh::nix_sshopts(std::env::var("NIX_SSHOPTS").ok().as_deref()),
        );
    let output = child::capture(command, "nix store info", None, Stderr::Capture)?;
    if !output.success() {
        return Err(Error::refused(format!(
            "cannot open the Nix store at {url} ({}): {}",
            output.status(),
            output.stderr.trim()
        )));
    }
    if parse_store_info(&output.stdout)? {
        return Ok(Trust::TrustedUser);
    }
    let key = match &operator.signing_key {
        SigningKey::Key(key) => key,
        SigningKey::Unset => {
            return Ok(Trust::None(
                "the login is neither root nor a trusted Nix user, and no \
                 `build.signingPublicKeyFile` is set"
                    .to_string(),
            ));
        }
        SigningKey::Unreadable(why) => {
            return Ok(Trust::None(format!(
                "the login is neither root nor a trusted Nix user, and {why}"
            )));
        }
    };
    if key_trusted(Some(key), keys.as_ref().ok()) {
        return Ok(Trust::SigningKey);
    }
    let name = key.split(':').next().unwrap_or(key);
    Ok(Trust::None(match keys {
        Ok(_) => format!(
            "the login is neither root nor a trusted Nix user, and the host's \
             trusted-public-keys lack the signing key `{name}`"
        ),
        Err(why) => format!(
            "the login is neither root nor a trusted Nix user, and `nix config show` failed on \
             the host: {why}"
        ),
    }))
}

/// Reads the probe script's output.
pub fn parse_probe(text: &str) -> Result<Probe> {
    let mut uid = None;
    let mut engine_path = None;
    let mut trusted_keys = Err("the probe printed no trusted-public-keys".to_string());
    let mut rest = text;
    loop {
        let Some((line, tail)) = rest.split_once('\n') else {
            return Err(Error::failed("the probe's output ended before `engine=`"));
        };
        rest = tail;
        if let Some(value) = line.strip_prefix("uid=") {
            uid = Some(value.trim().parse::<u32>().map_err(|source| {
                Error::failed(format!("the probe printed the uid `{value}`")).with_source(source)
            })?);
        } else if let Some(value) = line.strip_prefix("engine-path=") {
            engine_path = (!value.is_empty()).then(|| value.to_string());
        } else if let Some(value) = line.strip_prefix("trusted-public-keys=") {
            trusted_keys = Ok(value.split_whitespace().map(str::to_string).collect());
        } else if let Some(value) = line.strip_prefix("trusted-public-keys-error=") {
            trusted_keys = Err(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("engine=") {
            let uid = uid.ok_or_else(|| Error::failed("the probe printed no uid"))?;
            let engine = match value.trim() {
                "absent" => None,
                code => {
                    let report = match serde_json::from_str(rest.trim()) {
                        Ok(report) => report,
                        Err(source) => Report::last_in(rest).ok_or_else(|| {
                            Error::failed(format!(
                                "cannot read the output of `{ENGINE} status --json`"
                            ))
                            .with_source(source)
                        })?,
                    };
                    Some((code.parse().ok(), engine::harmless(report)))
                }
            };
            return Ok(Probe {
                uid,
                engine_path,
                trusted_keys,
                engine,
            });
        }
    }
}

/// What keeps an engine from starting a trial.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Busy<'a> {
    Trial(&'a TrialReport),
    /// It says only that something goes on.
    Working,
}

/// Whether the engine is busy, from its exit status and report.
pub fn busy(code: Option<i32>, report: &Report) -> Option<Busy<'_>> {
    match engine::open_trial(report) {
        Some(trial) => Some(Busy::Trial(trial)),
        None => (code == Some(exit::PENDING)).then_some(Busy::Working),
    }
}

/// A refusal when the engine reports a trial that has not settled.
pub fn pending_trial(host: &str, code: Option<i32>, report: &Report) -> Option<Error> {
    let typed = Typed::now();
    let settle = format!(
        "wait for it to settle, or settle it with `{}` or `{}`",
        typed.confirm(host),
        typed.rollback(&[host])
    );
    Some(match busy(code, report)? {
        Busy::Trial(trial) => Error::refused(format!(
            "{host} has a trial in progress (id {}, phase {}); {settle}",
            trial.id,
            word(&trial.phase)
        )),
        Busy::Working => Error::refused(format!(
            "{host}'s engine reports work in progress; {settle}"
        )),
    })
}

/// The systems in `nix config show` output: `system`, then `extra-platforms`.
pub fn parse_config_show(text: &str) -> Result<Vec<String>> {
    let setting = |name: &str| {
        text.lines().find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == name).then(|| value.trim().to_string())
        })
    };
    let system = setting("system")
        .filter(|system| !system.is_empty())
        .ok_or_else(|| Error::failed("`nix config show` printed no `system`"))?;
    let mut systems = vec![system];
    for extra in setting("extra-platforms")
        .unwrap_or_default()
        .split_whitespace()
    {
        if !systems.iter().any(|known| known == extra) {
            systems.push(extra.to_string());
        }
    }
    Ok(systems)
}

/// Whether `nix store info --json` says the daemon trusts the login.
pub fn parse_store_info(text: &str) -> Result<bool> {
    #[derive(Deserialize)]
    struct Info {
        #[serde(default)]
        trusted: Option<bool>,
    }
    let info: Info = serde_json::from_str(text).map_err(|source| {
        Error::failed("cannot read the output of `nix store info --json`").with_source(source)
    })?;
    Ok(info.trusted.unwrap_or(false))
}

/// Whether the trust probe matters: only when a local build is asked for or possible.
pub fn needs_trust(wanted: BuildOn, system: &str, systems: &[String]) -> bool {
    match wanted {
        BuildOn::Target => false,
        BuildOn::Local => true,
        BuildOn::Auto => systems.iter().any(|known| known == system),
    }
}

/// Where to build, and why.
pub fn decide(
    wanted: BuildOn,
    system: &str,
    systems: &[String],
    trust: Option<&Trust>,
) -> BuildPlan {
    let check_sigs = !matches!(trust, Some(Trust::Root | Trust::TrustedUser));
    let plan = |side, reason: String| BuildPlan {
        side,
        reason,
        chosen: wanted == BuildOn::Auto,
        check_sigs,
    };
    match (wanted, trust) {
        (BuildOn::Target, _) => plan(Side::Target, "buildOn = target".to_string()),
        (BuildOn::Local, _) => plan(Side::Local, "buildOn = local".to_string()),
        (BuildOn::Auto, _) if !systems.iter().any(|known| known == system) => plan(
            Side::Target,
            format!(
                "this machine cannot build {system} (it builds {})",
                systems.join(", ")
            ),
        ),
        (BuildOn::Auto, Some(Trust::Root)) => {
            plan(Side::Local, "the host logs in as root".to_string())
        }
        (BuildOn::Auto, Some(Trust::TrustedUser)) => plan(
            Side::Local,
            "the login is a trusted user of the host's Nix".to_string(),
        ),
        (BuildOn::Auto, Some(Trust::SigningKey)) => plan(
            Side::Local,
            "the host trusts this machine's signing key".to_string(),
        ),
        (BuildOn::Auto, Some(Trust::None(why))) => plan(
            Side::Target,
            format!("the host does not accept this machine's builds: {why}"),
        ),
        (BuildOn::Auto, None) => plan(Side::Target, "the host's trust was not probed".to_string()),
    }
}

/// Whether the operator's signing key is among the host's live trusted keys.
pub fn key_trusted(key: Option<&str>, keys: Option<&Vec<String>>) -> bool {
    match (key, keys) {
        (Some(key), Some(keys)) => keys.iter().any(|trusted| trusted == key),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
