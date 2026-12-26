//! The toplevel's `belay.json`, written by `nix/engine.nix` from the `belay.*` options.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use belay_protocol::{ConfirmMode, Protection};
use serde::{Deserialize, Serialize};

use crate::Error;
use crate::boot::LoaderKind;

/// The `belay.json` format this engine reads.
pub const CONFIG_VERSION: u32 = 1;

/// One system's engine settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BelayConfig {
    pub version: u32,
    pub activation_timeout: u64,
    pub timeout: u64,
    pub stable_seconds: u64,
    pub failed_units: FailedUnits,
    pub rollback_failure: RollbackFailure,
    pub checks: Vec<CheckConfig>,
    pub hooks: Hooks,
    pub boot_protection: Protection,
    pub restart_triggers: BTreeMap<String, String>,
    pub boot_check_timeout: u64,
    pub shim_confirm: ConfirmMode,
    /// Missing in a `belay.json` written before the field existed: an unknown loader.
    #[serde(default)]
    pub boot_loader: BootLoader,
}

/// The boot loader the system installs, as its NixOS options say.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootLoader {
    pub kind: LoaderKind,
    /// systemd-boot `bootCounting.enable`.
    pub counting: bool,
    /// `boot.loader.efi.canTouchEfiVariables`, and EFI support for Limine.
    pub efi_variables: bool,
    /// `boot.loader.efi.efiSysMountPoint`, when written by the engine module.
    #[serde(default)]
    pub efi_sys_mount_point: Option<String>,
    /// systemd-boot `configurationLimit`: how many of the newest generations the menu lists, all
    /// when none. In a `belay.json` written before the field existed, only the newest is certain.
    #[serde(default = "newest_only")]
    pub configuration_limit: Option<usize>,
}

fn newest_only() -> Option<usize> {
    Some(1)
}

/// A check is always a unit; script checks are generated `belay-check-<name>.service` units.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CheckConfig {
    pub name: String,
    pub unit: String,
    /// Whether it decides a trial and a boot. Missing in a `belay.json` written before the field
    /// existed, when every check did.
    #[serde(default = "yes")]
    pub required: bool,
}

fn yes() -> bool {
    true
}

/// Hook units per point, in the order they run.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hooks {
    pub before_trial: Vec<String>,
    pub after_confirm: Vec<String>,
    pub after_rollback: Vec<String>,
}

/// What a unit that entered the failed state during a trial does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailedUnits {
    Fail,
    Warn,
}

/// What happens when the rollback cannot activate the old system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RollbackFailure {
    Reboot,
    Stay,
}

impl BelayConfig {
    /// The checks that decide a trial and a boot.
    pub fn required_checks(&self) -> Vec<CheckConfig> {
        self.checks.iter().filter(|c| c.required).cloned().collect()
    }

    /// The units of the other checks.
    pub fn optional_units(&self) -> Vec<&str> {
        let optional = self.checks.iter().filter(|c| !c.required);
        optional.map(|c| c.unit.as_str()).collect()
    }

    /// Reads `<toplevel>/belay.json`.
    pub fn read(toplevel: &Path) -> Result<BelayConfig, Error> {
        let path = toplevel.join("belay.json");
        let text = fs::read_to_string(&path).map_err(Error::io("read", &path))?;
        Self::parse(&text, &path)
    }

    /// Parses `belay.json`; `path` only names the file in errors. Unknown fields are ignored;
    /// another `version`, or a value this engine does not know, is an error.
    pub fn parse(text: &str, path: &Path) -> Result<BelayConfig, Error> {
        let config: BelayConfig = serde_json::from_str(text).map_err(Error::json(path))?;
        if config.version != CONFIG_VERSION {
            return Err(Error::Invalid {
                path: path.to_path_buf(),
                message: format!(
                    "version {} is not the supported version {CONFIG_VERSION}",
                    config.version
                ),
            });
        }
        if config.boot_protection == Protection::Unknown
            || config.shim_confirm == ConfirmMode::Unknown
        {
            return Err(Error::Invalid {
                path: path.to_path_buf(),
                message: "unknown bootProtection or shimConfirm value".into(),
            });
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The shape `nix/engine.nix` writes (`builtins.toJSON` sorts keys).
    const WRITTEN: &str = r#"{"activationTimeout":120,"bootCheckTimeout":300,"bootProtection":"grub-reboot","checks":[{"name":"router","unit":"router-health.service"},{"name":"http","required":false,"unit":"belay-check-http.service"}],"failedUnits":"warn","hooks":{"afterConfirm":[],"afterRollback":["belay-hook-afterRollback-notify.service"],"beforeTrial":["belay-hook-beforeTrial-snap.service"]},"restartTriggers":{"firmware":"2026-12"},"rollbackFailure":"stay","shimConfirm":"self","stableSeconds":15,"timeout":180,"version":1}"#;

    fn parse(text: &str) -> Result<BelayConfig, Error> {
        BelayConfig::parse(text, Path::new("/x/belay.json"))
    }

    #[test]
    fn reads_what_the_module_writes() {
        let config = parse(WRITTEN).expect("parses");
        assert_eq!(
            config,
            BelayConfig {
                version: 1,
                activation_timeout: 120,
                timeout: 180,
                stable_seconds: 15,
                failed_units: FailedUnits::Warn,
                rollback_failure: RollbackFailure::Stay,
                checks: vec![
                    CheckConfig {
                        name: "router".into(),
                        unit: "router-health.service".into(),
                        required: true,
                    },
                    CheckConfig {
                        name: "http".into(),
                        unit: "belay-check-http.service".into(),
                        required: false,
                    },
                ],
                hooks: Hooks {
                    before_trial: vec!["belay-hook-beforeTrial-snap.service".into()],
                    after_confirm: vec![],
                    after_rollback: vec!["belay-hook-afterRollback-notify.service".into()],
                },
                boot_protection: Protection::GrubReboot,
                restart_triggers: [("firmware".to_string(), "2026-12".to_string())].into(),
                boot_check_timeout: 300,
                shim_confirm: ConfirmMode::SelfConfirm,
                boot_loader: BootLoader::default(),
            }
        );
    }

    #[test]
    fn reads_the_boot_loader() {
        let text = WRITTEN.replace(
            r#""version":1"#,
            r#""version":1,"bootLoader":{"counting":false,"efiSysMountPoint":"/efi","efiVariables":true,"kind":"limine"}"#,
        );
        assert_eq!(
            parse(&text).expect("parses").boot_loader,
            BootLoader {
                kind: LoaderKind::Limine,
                counting: false,
                efi_variables: true,
                efi_sys_mount_point: Some("/efi".into()),
                configuration_limit: Some(1),
            }
        );
        let unlimited = text.replace(r#""counting""#, r#""configurationLimit":null,"counting""#);
        let loader = parse(&unlimited).expect("parses").boot_loader;
        assert_eq!(loader.configuration_limit, None);
    }

    #[test]
    fn another_version_is_an_error_naming_the_file() {
        let error = parse(&WRITTEN.replace(r#""version":1"#, r#""version":2"#)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "/x/belay.json: version 2 is not the supported version 1"
        );
    }

    #[test]
    fn unknown_values_are_errors() {
        assert!(parse(&WRITTEN.replace("grub-reboot", "limine")).is_err());
        assert!(parse(&WRITTEN.replace(r#""warn""#, r#""ignore""#)).is_err());
        let error = parse("{").unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("cannot parse /x/belay.json: ")
        );
    }
}
