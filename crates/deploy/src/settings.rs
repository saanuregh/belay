//! The operator's settings, baked into the command by `belay.lib.mkDeploy` as the JSON file that
//! `BELAY_SETTINGS` names. The stock binary has no such variable and uses the defaults.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use serde::Deserialize;

use crate::error::{Error, Result};

/// The environment variable `mkDeploy`'s wrapper sets.
pub const ENV: &str = "BELAY_SETTINGS";
/// The settings format this build reads (`schema` in `nix/mk-deploy.nix`).
pub const SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Settings {
    pub schema: u32,
    #[serde(default)]
    pub hooks: Hooks,
    #[serde(default)]
    pub sudo: Sudo,
    #[serde(default)]
    pub build: Build,
}

/// Hook programs (argv) per point, keyed by name; a `BTreeMap` iterates in the name order they run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hooks {
    #[serde(default)]
    pub before_run: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub before_build: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub before_activate: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub after_host: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub after_run: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sudo {
    #[serde(default)]
    pub password_command: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Build {
    #[serde(default)]
    pub signing_public_key_file: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            schema: SCHEMA,
            hooks: Hooks::default(),
            sudo: Sudo::default(),
            build: Build::default(),
        }
    }
}

/// Reads the settings `BELAY_SETTINGS` names, or the defaults without it.
pub fn load() -> Result<Settings> {
    load_from(std::env::var_os(ENV))
}

pub fn load_from(path: Option<OsString>) -> Result<Settings> {
    let Some(path) = path else {
        return Ok(Settings::default());
    };
    let path = Path::new(&path);
    let origin = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|source| {
        Error::refused(format!("cannot read the settings file {origin} ({ENV})"))
            .with_source(source)
    })?;
    parse(&text, &origin)
}

/// Parses a settings file's text; `origin` names it in errors.
pub fn parse(text: &str, origin: &str) -> Result<Settings> {
    let invalid = |source: serde_json::Error| {
        Error::refused(format!("the settings file {origin} is not valid")).with_source(source)
    };
    let value: serde_json::Value = serde_json::from_str(text).map_err(invalid)?;
    match value.get("schema").and_then(serde_json::Value::as_u64) {
        Some(schema) if schema == u64::from(SCHEMA) => {}
        Some(schema) => {
            return Err(Error::refused(format!(
                "the settings file {origin} has schema {schema}, but this belay reads schema \
                 {SCHEMA}; update belay to the version that made these settings"
            )));
        }
        None => {
            return Err(Error::refused(format!(
                "the settings file {origin} has no numeric `schema`"
            )));
        }
    }
    serde_json::from_value(value).map_err(invalid)
}

#[cfg(test)]
mod tests;
