//! The operator's settings: the flake output `belaySettings.<system>`, made by
//! `belay.lib.mkSettings` (`nix/mk-settings.nix`) and read on every run that needs them, so an
//! installed belay always acts on the flake's current settings.
//!
//! An absent setting is off. A name this build does not know is an error, so an older belay never
//! ignores a setting; for the same reason a setting never changes its type or meaning.

use std::collections::BTreeMap;
use std::process::Command;

use serde::Deserialize;

use crate::child;
use crate::error::{Error, Result};
use crate::inventory::{self, Outputs, Source, nix_string};
use crate::ssh;
use crate::ui::progress::{self, Step};

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    /// Deploy only what is committed (`snapshot.rs`).
    #[serde(default)]
    pub require_committed: bool,
    #[serde(default)]
    pub hooks: Hooks,
    #[serde(default)]
    pub sudo: Sudo,
    #[serde(default)]
    pub build: Build,
    /// Folders on PATH for the operator's programs (`runtimeInputs`).
    #[serde(default)]
    pub path: Vec<String>,
}

/// Hook programs per point, keyed by name; a `BTreeMap` iterates in the name order they run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Hooks {
    #[serde(default)]
    pub before_run: BTreeMap<String, Hook>,
    #[serde(default)]
    pub before_build: BTreeMap<String, Hook>,
    #[serde(default)]
    pub before_activate: BTreeMap<String, Hook>,
    #[serde(default)]
    pub after_host: BTreeMap<String, Hook>,
    #[serde(default)]
    pub after_run: BTreeMap<String, Hook>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Hook {
    /// Program and arguments.
    pub command: Vec<String>,
    /// Files and folders, from the flake's folder, that a `beforeBuild` hook may change in a
    /// committed-only deploy.
    #[serde(default)]
    pub may_change: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sudo {
    #[serde(default)]
    pub password_command: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Build {
    #[serde(default)]
    pub signing_public_key_file: Option<String>,
}

/// The settings a source declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    pub settings: Settings,
    /// The settings' derivation: building it fetches the programs they name.
    pub drv: String,
}

/// This machine's Nix system, which names its settings: `x86_64-linux` or `aarch64-linux`.
pub fn system() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

/// The `--apply` function over all of a source's outputs: nothing without `belaySettings`, the
/// systems it covers when `system` is not one of them, else the value and its derivation. A file
/// may hold a function of default arguments, as `nix eval --file` allows for its attributes.
pub fn expression(system: &str) -> String {
    let system = nix_string(system);
    format!(
        "root: let outputs = if builtins.isFunction root then root {{ }} else root; \
         all = outputs.belaySettings or null; in \
         if all == null then {{ }} \
         else if !(all ? {system}) then {{ systems = builtins.attrNames all; }} \
         else {{ value = all.{system}.value; drv = all.{system}.drvPath; }}"
    )
}

/// The `nix eval` argv that reads the settings of `source`.
pub fn eval_command(source: &Source, system: &str) -> Vec<String> {
    inventory::eval_with(source, Outputs::All, expression(system))
}

/// Evaluates the settings `source` declares for this machine; `None` when it declares none.
pub fn read(source: &Source) -> Result<Option<Declared>> {
    let system = system();
    let argv = eval_command(source, &system);
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    let step = (!source.may_ask()).then(|| Step::start("reading belaySettings"));
    let output = child::capture(command, "nix eval", None, progress::nix_stderr())?;
    drop(step);
    if !output.success() {
        return Err(Error::failed(format!(
            "evaluating belaySettings.{system} of {source} failed ({}); nix's messages are above",
            output.status()
        )));
    }
    parse(&output.stdout, source, &system, &own_arguments())
}

/// This command's own arguments, for the message that names the belay to run instead.
pub fn own_arguments() -> Vec<String> {
    std::env::args().skip(1).collect()
}

/// Reads the evaluation's JSON; `arguments` are this command's own.
pub fn parse(
    json: &str,
    source: &Source,
    system: &str,
    arguments: &[String],
) -> Result<Option<Declared>> {
    #[derive(Deserialize)]
    struct Evaluated {
        systems: Option<Vec<String>>,
        value: Option<serde_json::Value>,
        drv: Option<String>,
    }
    let evaluated: Evaluated = serde_json::from_str(json).map_err(|error| {
        Error::failed(format!("cannot read the evaluated settings of {source}")).with_source(error)
    })?;
    if let Some(systems) = evaluated.systems {
        return Err(Error::refused(format!(
            "{source} sets belaySettings for {}, but not for this machine ({system}); its hooks \
             and requirements would be skipped",
            systems.join(", ")
        )));
    }
    let (Some(value), Some(drv)) = (evaluated.value, evaluated.drv) else {
        return Ok(None);
    };
    let settings = serde_json::from_value(value).map_err(|error| {
        let what = format!("belaySettings.{system} of {source}");
        unreadable(&what, &error, source, arguments)
    })?;
    Ok(Some(Declared { settings, drv }))
}

/// The refusal when `source` holds a value, `what`, that this build does not know.
pub fn unreadable(
    what: &str,
    error: &serde_json::Error,
    source: &Source,
    arguments: &[String],
) -> Error {
    Error::refused(format!(
        "this belay ({}) cannot read {what}: {error}{}",
        env!("CARGO_PKG_VERSION"),
        locked_belay(source, arguments)
    ))
}

/// How to run the belay a flake locks, for a mismatch between it and the installed one.
pub fn locked_belay(source: &Source, arguments: &[String]) -> String {
    match source {
        Source::Flake(reference) | Source::Commit(reference) => format!(
            "\nRun the belay this flake locks (when its input is named `belay`):\n  nix run \
             --inputs-from {} belay -- {}\nthen update the installed one",
            ssh::quote(std::slice::from_ref(reference)),
            ssh::quote(arguments)
        ),
        Source::File { .. } => {
            "\nUse the belay release that made these settings, then update the installed one"
                .to_string()
        }
    }
}

#[cfg(test)]
mod tests;
