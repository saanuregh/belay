//! The hosts the command can deploy: one `nix eval` over the configurations, then the pure steps
//! that pick, check and order them.
//!
//! The evaluation reads only `belay.enable`, `belay.deploy`, `belay.protocols`, `belay.checks`,
//! `belay.bootCheck.timeout` and the host's platform, never a toplevel, so it stays fast and
//! builds nothing.

use std::collections::BTreeMap;
use std::fmt;
use std::process::Command;

use belay_protocol::PROTOCOL;
use serde::{Deserialize, Serialize};

use crate::child;
use crate::error::{Error, Result};
use crate::settings::{locked_belay, own_arguments, unreadable};
use crate::ui::progress::{self, Step};

/// `belay.bootCheck.timeout`'s default, for an engine module that does not declare it.
const DEFAULT_BOOT_CHECK_TIMEOUT: u64 = 300;

/// Where the host configurations come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `--flake REF`: `REF#nixosConfigurations`.
    Flake(String),
    /// A flake at one commit, for a committed-only deploy. Its lock file is part of the commit, so
    /// one that is out of date is an error.
    Commit(String),
    /// `--file PATH --attr A`: an attribute set of NixOS systems.
    File { path: String, attr: String },
}

impl Source {
    /// [`fetch_may_ask`] for this source.
    pub fn may_ask(&self) -> bool {
        match self {
            Source::Flake(reference) | Source::Commit(reference) => fetch_may_ask(reference),
            Source::File { .. } => false,
        }
    }
}

/// Whether fetching the flake may ask for a passphrase or a host key, which a live row would draw over.
pub fn fetch_may_ask(reference: &str) -> bool {
    reference.contains("ssh")
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Source::Flake(reference) | Source::Commit(reference) => reference,
            Source::File { path, .. } => path,
        })
    }
}

impl Default for Source {
    fn default() -> Self {
        Source::Flake(".".to_string())
    }
}

/// `belay.deploy` as the module defines it (`nix/deploy-options.nix`). An option this build does not
/// know is an error, as in the settings: the installed belay may be older than the hosts' module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Deploy {
    /// Never empty after [`parse`]: an empty list becomes the host's attribute name.
    pub addresses: Vec<String>,
    pub user: Option<String>,
    pub tags: Vec<String>,
    pub wave: i64,
    pub build_on: BuildOn,
    pub checks: BTreeMap<String, OutsideCheck>,
    pub restart: Restart,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutsideCheck {
    pub command: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildOn {
    Auto,
    Local,
    Target,
}

impl BuildOn {
    /// Where that is, seen from the operator.
    pub fn words(self) -> &'static str {
        match self {
            BuildOn::Auto => "auto",
            BuildOn::Local => "here",
            BuildOn::Target => "on the host",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Restart {
    pub when: RestartWhen,
    pub message: Option<String>,
    pub timeout: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RestartWhen {
    Ask,
    Auto,
    Never,
}

/// A host with `belay.enable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// The attribute name in the configurations.
    pub name: String,
    pub deploy: Deploy,
    /// The engine's protocol versions (`belay.protocols`).
    pub protocols: Vec<u32>,
    /// `pkgs.stdenv.hostPlatform.system`, e.g. `aarch64-linux`.
    pub system: String,
    /// `belay.bootCheck.timeout`: how long the boot check may take after a restart.
    pub boot_check_timeout: u64,
    /// Whether a check has `required = false`, so a deploy waits for it after the keep.
    pub optional_checks: bool,
}

/// What the evaluation found, in name order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inventory {
    pub hosts: Vec<Host>,
    /// Evaluated configurations without `belay.enable`, named only in error messages.
    pub disabled: Vec<String>,
    /// Those with `belay.enable` but `belay.deploy.enable = false`.
    pub switch_themselves: Vec<String>,
}

/// One command-line host selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Name(String),
    /// A name pattern where `*` matches any run of characters.
    Glob(String),
    /// `@tag`: hosts whose `belay.deploy.tags` contain it.
    Tag(String),
}

impl Selector {
    pub fn parse(text: &str) -> Selector {
        if let Some(tag) = text.strip_prefix('@') {
            Selector::Tag(tag.to_string())
        } else if text.contains(['*', '?']) {
            Selector::Glob(text.to_string())
        } else {
            Selector::Name(text.to_string())
        }
    }

    /// Whether it names `name`, itself or as a pattern. A tag names no host.
    pub fn matches_name(&self, name: &str) -> bool {
        match self {
            Selector::Name(wanted) => wanted == name,
            Selector::Glob(pattern) => glob_matches(pattern, name),
            Selector::Tag(_) => false,
        }
    }
}

/// The hosts a command was asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub selectors: Vec<Selector>,
    pub all: bool,
}

impl Selection {
    /// The names to restrict the evaluation to, or `None` when a tag, a glob, `--all` or no
    /// selector needs every configuration.
    pub fn names_only(&self) -> Option<Vec<String>> {
        if self.all || self.selectors.is_empty() {
            return None;
        }
        self.selectors
            .iter()
            .map(|selector| match selector {
                Selector::Name(name) => Some(name.clone()),
                Selector::Glob(_) | Selector::Tag(_) => None,
            })
            .collect()
    }
}

/// Hosts sharing one `belay.deploy.wave`, in name order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wave {
    pub number: i64,
    pub hosts: Vec<Host>,
}

/// The `nix eval` argv for `source`, restricted to `names` when given.
pub fn eval_command(source: &Source, names: Option<&[String]>) -> Vec<String> {
    eval_with(source, Outputs::Configurations, apply_expression(names))
}

/// What a `nix eval` reads of a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outputs {
    /// `nixosConfigurations`, or the attribute `--attr` names.
    Configurations,
    /// Every output of the flake, or the whole file.
    All,
}

/// `nix eval --json` of `source`, applying `apply`. Never writes the flake's lock file.
pub fn eval_with(source: &Source, outputs: Outputs, apply: String) -> Vec<String> {
    let mut argv: Vec<String> = [
        "nix",
        "--extra-experimental-features",
        "nix-command flakes",
        "eval",
        "--json",
    ]
    .map(str::to_string)
    .to_vec();
    let attribute = match outputs {
        Outputs::Configurations => "nixosConfigurations",
        Outputs::All => ".",
    };
    match source {
        Source::Flake(reference) => {
            argv.push("--no-write-lock-file".to_string());
            argv.push(format!("{reference}#{attribute}"));
        }
        Source::Commit(reference) => {
            argv.push("--no-update-lock-file".to_string());
            argv.push(format!("{reference}#{attribute}"));
        }
        Source::File { path, attr } => {
            let attribute = match outputs {
                Outputs::Configurations => attr.clone(),
                Outputs::All => String::new(),
            };
            argv.extend(["--file".to_string(), path.clone(), attribute]);
        }
    }
    argv.extend(["--apply".to_string(), apply]);
    argv
}

/// A Nix expression for the configurations named in `names`, or all of them, inside a function
/// of `configurations`.
pub fn chosen(names: Option<&[String]>) -> String {
    match names {
        None => "configurations".to_string(),
        Some(names) => {
            let list: Vec<String> = names.iter().map(|name| nix_string(name)).collect();
            format!(
                "builtins.intersectAttrs (builtins.listToAttrs (map (name: {{ inherit name; \
                 value = null; }}) [ {} ])) configurations",
                list.join(" ")
            )
        }
    }
}

/// The `--apply` function: per host `{ enable; deploy; protocols; system; bootCheckTimeout;
/// optionalChecks; }`, or only `{ enable = false; }` for a host without `belay.enable`, with
/// `switchesItself = true` for one with `belay.deploy.enable = false`.
pub fn apply_expression(names: Option<&[String]>) -> String {
    format!(
        "configurations: ({}) ({})",
        include_str!("inventory.nix"),
        chosen(names)
    )
}

/// A Nix string literal holding `text`.
pub fn nix_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for character in text.chars() {
        match character {
            '"' | '\\' | '$' => {
                quoted.push('\\');
                quoted.push(character);
            }
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// Evaluates the hosts; nix's own messages go to the terminal.
pub fn evaluate(source: &Source, names: Option<&[String]>) -> Result<Inventory> {
    let json = run_evaluation(source, eval_command(source, names))?;
    read(&json, source, names)
}

/// The inventory in what an evaluation of `names` printed, kept for completions when it is all of them.
pub fn read(json: &str, source: &Source, names: Option<&[String]>) -> Result<Inventory> {
    let inventory = parse(json, source)?;
    if names.is_none() {
        crate::cli::complete::cache_inventory(&inventory);
    }
    Ok(inventory)
}

/// Runs an evaluation of the hosts and returns what it prints.
pub fn run_evaluation(source: &Source, argv: Vec<String>) -> Result<String> {
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    let step = (!source.may_ask()).then(|| Step::start("evaluating the hosts"));
    let output = child::capture(command, "nix eval", None, progress::nix_stderr())?;
    drop(step);
    if !output.success() {
        return Err(Error::failed(format!(
            "`nix eval` of the host configurations failed ({}); its messages are above",
            output.status()
        )));
    }
    Ok(output.stdout)
}

/// Evaluates every deployable host in `source` (for interactive `--pick`), returning them in wave
/// order or a usage error if none exist.
pub fn all_deployable(source: &Source) -> Result<Vec<Host>> {
    let inventory = evaluate(source, None)?;
    if inventory.hosts.is_empty() {
        return Err(Error::usage(
            "no host has both `belay.enable = true` and `belay.deploy.enable = true`",
        ));
    }
    Ok(in_wave_order(inventory.hosts))
}

/// Reads the evaluation's JSON; `source` is where it came from.
pub fn parse(json: &str, source: &Source) -> Result<Inventory> {
    #[derive(Deserialize)]
    struct Entry {
        enable: bool,
        deploy: Option<serde_json::Value>,
        protocols: Option<Vec<u32>>,
        system: Option<String>,
        #[serde(rename = "bootCheckTimeout")]
        boot_check_timeout: Option<u64>,
        #[serde(rename = "optionalChecks", default)]
        optional_checks: bool,
        #[serde(rename = "switchesItself", default)]
        switches_itself: bool,
    }
    let entries: BTreeMap<String, Entry> = serde_json::from_str(json).map_err(|source| {
        Error::failed("cannot read the evaluated host configurations").with_source(source)
    })?;
    let mut inventory = Inventory::default();
    for (name, entry) in entries {
        if entry.switches_itself {
            inventory.switch_themselves.push(name);
            continue;
        }
        if !entry.enable {
            inventory.disabled.push(name);
            continue;
        }
        let (Some(deploy), Some(protocols), Some(system)) =
            (entry.deploy, entry.protocols, entry.system)
        else {
            return Err(Error::failed(format!(
                "the evaluation of `{name}` lacks `deploy`, `protocols` or `system`"
            )));
        };
        let mut deploy: Deploy = serde_json::from_value(deploy).map_err(|error| {
            let what = format!("`belay.deploy` of {name}");
            unreadable(&what, &error, source, &own_arguments())
        })?;
        if deploy.addresses.is_empty() {
            deploy.addresses.push(name.clone());
        }
        for address in &deploy.addresses {
            crate::ssh::validate_address(address)?;
        }
        if let Some(user) = &deploy.user {
            crate::ssh::validate_user(user)?;
        }
        inventory.hosts.push(Host {
            name,
            deploy,
            protocols,
            system,
            boot_check_timeout: entry
                .boot_check_timeout
                .unwrap_or(DEFAULT_BOOT_CHECK_TIMEOUT),
            optional_checks: entry.optional_checks,
        });
    }
    Ok(inventory)
}

/// The selected hosts in name order; every selector must match at least one host.
pub fn select(inventory: &Inventory, selection: &Selection) -> Result<Vec<Host>> {
    let eligible = || {
        let names: Vec<&str> = inventory
            .hosts
            .iter()
            .map(|host| host.name.as_str())
            .collect();
        names.join(", ")
    };
    if inventory.hosts.is_empty() && (selection.all || selection.selectors.is_empty()) {
        return Err(Error::usage(
            "no host to deploy: none sets `belay.enable = true` and leaves `belay.deploy.enable` on",
        ));
    }
    if selection.all {
        return Ok(inventory.hosts.clone());
    }
    if selection.selectors.is_empty() {
        return Err(Error::usage(format!(
            "name the hosts (a name, a glob with `*`, or `@tag`) or pass --all; hosts: {}",
            eligible()
        )));
    }
    let matches = |selector: &Selector, host: &Host| match selector {
        Selector::Tag(tag) => host.deploy.tags.contains(tag),
        named => named.matches_name(&host.name),
    };
    for selector in &selection.selectors {
        if inventory.hosts.iter().any(|host| matches(selector, host)) {
            continue;
        }
        if let Selector::Name(name) = selector
            && inventory.switch_themselves.contains(name)
        {
            return Err(Error::usage(format!(
                "`{name}` is never deployed (`belay.deploy.enable = false`): run `belay switch` on it"
            )));
        }
        let (text, hint, suggestion) = match selector {
            Selector::Name(name) if inventory.disabled.contains(name) => (
                name.clone(),
                " (it does not set `belay.enable = true`)",
                None,
            ),
            Selector::Name(name) => {
                let candidates: Vec<&str> = inventory
                    .hosts
                    .iter()
                    .map(|host| host.name.as_str())
                    .collect();
                let suggest = crate::ui::suggest(name, &candidates)
                    .map(|close| format!("did you mean `{close}`?"));
                (name.clone(), "", suggest)
            }
            Selector::Glob(name) => (name.clone(), "", None),
            Selector::Tag(tag) => {
                let mut tags: Vec<&str> = inventory
                    .hosts
                    .iter()
                    .flat_map(|host| host.deploy.tags.iter().map(String::as_str))
                    .collect();
                tags.sort_unstable();
                tags.dedup();
                let suggest =
                    crate::ui::suggest(tag, &tags).map(|close| format!("did you mean `@{close}`?"));
                (format!("@{tag}"), "", suggest)
            }
        };
        let mut error = Error::usage(format!(
            "`{text}` matches no host with `belay.enable`{hint}; hosts: {}",
            eligible()
        ));
        if let Some(suggest) = suggestion {
            error = error.with_hint(suggest);
        }
        return Err(error);
    }
    Ok(inventory
        .hosts
        .iter()
        .filter(|host| {
            selection
                .selectors
                .iter()
                .any(|selector| matches(selector, host))
        })
        .cloned()
        .collect())
}

/// Whether `name` matches `pattern`, supporting `*` and `?` wildcards.
fn glob_matches(pattern: &str, name: &str) -> bool {
    wildmatch::WildMatch::new(pattern).matches(name)
}

/// Refuses hosts whose engine does not speak this build's protocol.
pub fn check_protocols(source: &Source, hosts: &[Host]) -> Result<()> {
    let mismatched: Vec<String> = hosts
        .iter()
        .filter(|host| !host.protocols.contains(&PROTOCOL))
        .map(|host| {
            let spoken: Vec<String> = host.protocols.iter().map(u32::to_string).collect();
            format!("`{}` speaks {}", host.name, spoken.join(", "))
        })
        .collect();
    if mismatched.is_empty() {
        return Ok(());
    }
    Err(Error::refused(format!(
        "belay protocol mismatch: this belay speaks {PROTOCOL}, but {}{}",
        mismatched.join("; "),
        locked_belay(source, &own_arguments())
    )))
}

/// Evaluates `source` and returns the hosts `selection` asks for.
pub fn selected(source: &Source, selection: &Selection) -> Result<Vec<Host>> {
    let names = selection.names_only();
    select(&evaluate(source, names.as_deref())?, selection)
}

/// The hosts of every wave in turn ([`waves`]).
pub fn in_wave_order(hosts: Vec<Host>) -> Vec<Host> {
    waves(hosts)
        .into_iter()
        .flat_map(|wave| wave.hosts)
        .collect()
}

/// Groups hosts by wave, lowest first; hosts keep their order within a wave.
pub fn waves(hosts: Vec<Host>) -> Vec<Wave> {
    let mut hosts = hosts;
    hosts.sort_by_key(|host| host.deploy.wave);
    let mut waves: Vec<Wave> = Vec::new();
    for host in hosts {
        match waves.last_mut() {
            Some(wave) if wave.number == host.deploy.wave => wave.hosts.push(host),
            _ => waves.push(Wave {
                number: host.deploy.wave,
                hosts: vec![host],
            }),
        }
    }
    waves
}

#[cfg(test)]
mod tests;
