//! Boot protection: which method protects a restart into new boot inputs on this host, and the
//! records that outlive a reboot in `/var/lib/belay`. This is the pure part over facts the binary
//! gathers on the host; `files` reads the loaders' own files. The binary's `loader` module runs the
//! loaders.

pub mod files;
pub mod space;

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use belay_protocol::{BootCheckState, BootReport, NOT_PROTECTED_YET, Protection, Reason};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LoaderKind {
    SystemdBoot,
    Grub,
    Limine,
    Extlinux,
    #[default]
    #[serde(other)]
    Other,
}

/// What the host's boot setup allows, gathered on the host at run time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoaderFacts {
    pub loader: LoaderKind,
    /// systemd-boot `bootCounting` is enabled.
    pub counting_enabled: bool,
    /// EFI variables can be written (`LoaderEntryOneShot`).
    pub efi_vars_writable: bool,
    /// GRUB's `/boot` is a plain partition, so `grub-reboot` can write its environment block.
    pub grub_plain_partition: bool,
    /// GRUB has `users`, so a one-time entry would stop at a password prompt.
    pub grub_users_set: bool,
    pub kexec_supported: bool,
    /// Initrd secrets are appended only when the loader is installed, so kexec cannot load them.
    pub initrd_secrets: bool,
    /// A runtime watchdog or a `panic=` kernel parameter brings a hung kernel back.
    pub watchdog_or_panic: bool,
    /// How many of the newest generations systemd-boot's menu lists, when not all.
    pub menu_limit: Option<usize>,
    /// The booted system has the engine, so a boot trial has a boot check to come back to.
    pub booted_engine: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub protection: Protection,
    /// The new system is staged at confirm and becomes the default only after its boot check
    /// passes (`oneshot`, `grub-reboot`, `kexec`).
    pub defers: bool,
    pub warnings: Vec<String>,
}

/// Whether the rollback to `old`, which is not the booted system, restores the profile but does not run
/// the `boot` of `old`, which would make its untested kernel the default. The trial itself never touches
/// the loader, so that is needed only after a tool made `new` the default before it switched. When the
/// loader starts `old` already, `boot` changes nothing. `default` is what the loader starts, when that can
/// be read, and `staged` whether `old` waits for the boot that tries it.
pub fn rollback_leaves_loader(
    default: Option<&str>,
    old: &str,
    new: &str,
    staged: bool,
    untested: impl FnOnce() -> bool,
) -> bool {
    match default {
        Some(default) if default == new => false,
        Some(default) if default != old => staged || untested(),
        _ => staged,
    }
}

/// Why the first deploy that adds belay is not protected yet, though a later restart can be.
const NO_ENGINE: &str = "the booted system has no belay engine; the next one will be";

/// Resolves the configured protection against the host. A method the host cannot use resolves to
/// `none` with a warning saying why, and so does one that must wait for the engine to have booted.
pub fn resolve_protection(wanted: Protection, facts: &LoaderFacts) -> Resolved {
    let usable = usable_protection(wanted, facts);
    if facts.booted_engine {
        return usable;
    }
    usable.not_yet(NO_ENGINE)
}

impl Resolved {
    /// For a restart into `system`, which another tool made the boot default with other boot inputs. Its boot
    /// check does not go back.
    pub fn unstaged(self, system: &str) -> Resolved {
        self.not_yet(&format!(
            "belay did not stage {system}, whose kernel, initrd or other boot inputs differ from the booted \
             system's"
        ))
    }

    /// No protection for this restart, where the host has one for later ones.
    fn not_yet(self, why: &str) -> Resolved {
        if self.protection == Protection::None {
            return self;
        }
        Resolved {
            protection: Protection::None,
            defers: false,
            warnings: vec![format!("{NOT_PROTECTED_YET}{why}")],
        }
    }
}

/// What the host can use once its booted system has the engine. `auto` tries `counting`, `oneshot`
/// (systemd-boot or Limine), then `grub-reboot`, and never `kexec`.
fn usable_protection(wanted: Protection, facts: &LoaderFacts) -> Resolved {
    // With room for one system in the menu there is none to go back to.
    let counts = facts.loader == LoaderKind::SystemdBoot && facts.counting_enabled;
    let counting = counts && facts.menu_limit != Some(1);
    let oneshot = matches!(facts.loader, LoaderKind::SystemdBoot | LoaderKind::Limine)
        && facts.efi_vars_writable;
    let grub_reboot =
        facts.loader == LoaderKind::Grub && facts.grub_plain_partition && !facts.grub_users_set;
    let mut warnings = Vec::new();
    let protection = match wanted {
        Protection::None => Protection::None,
        Protection::Auto if counting => Protection::Counting,
        Protection::Auto if oneshot => Protection::Oneshot,
        Protection::Auto if grub_reboot => Protection::GrubReboot,
        Protection::Auto => {
            warnings.push(format!(
                "no boot protection: {}",
                why_auto_found_none(facts)
            ));
            Protection::None
        }
        Protection::Counting if counting => Protection::Counting,
        Protection::Oneshot if oneshot => Protection::Oneshot,
        Protection::GrubReboot if grub_reboot => Protection::GrubReboot,
        Protection::Kexec if facts.kexec_supported && !facts.initrd_secrets => {
            if !facts.watchdog_or_panic {
                warnings.push(
                    "kexec without a runtime watchdog or panic= parameter: a hung kernel keeps the host down"
                        .into(),
                );
            }
            Protection::Kexec
        }
        Protection::Kexec if facts.initrd_secrets => {
            warnings.push("kexec cannot load initrd secrets; no boot protection".into());
            Protection::None
        }
        Protection::Counting if counts => {
            warnings.push(format!("no boot protection: {MENU_OF_ONE}"));
            Protection::None
        }
        wanted @ (Protection::Counting
        | Protection::Oneshot
        | Protection::GrubReboot
        | Protection::Kexec
        | Protection::Unknown) => {
            warnings.push(format!(
                "{} is not usable on this host; no boot protection",
                name(wanted)
            ));
            Protection::None
        }
    };
    Resolved {
        protection,
        defers: matches!(
            protection,
            Protection::Oneshot | Protection::GrubReboot | Protection::Kexec
        ),
        warnings,
    }
}

/// Why boot counting protects nothing with a `configurationLimit` of 1.
const MENU_OF_ONE: &str = "boot.loader.systemd-boot.configurationLimit = 1 leaves no room in the boot menu for a system to go back to; set it to 2 or more";

fn why_auto_found_none(facts: &LoaderFacts) -> &'static str {
    match facts.loader {
        LoaderKind::SystemdBoot if facts.counting_enabled => MENU_OF_ONE,
        LoaderKind::SystemdBoot => {
            "systemd-boot has neither boot counting nor writable EFI variables"
        }
        LoaderKind::Grub if facts.grub_users_set => {
            "GRUB has users, so a one-time entry would stop at a password prompt"
        }
        LoaderKind::Grub => "GRUB's /boot is not a plain partition",
        LoaderKind::Limine => "Limine takes one-time entries only through writable EFI variables",
        LoaderKind::Extlinux => "extlinux has no one-time entry",
        LoaderKind::Other => "the boot loader is not one belay knows",
    }
}

pub fn name(protection: Protection) -> &'static str {
    match protection {
        Protection::Auto => "auto",
        Protection::Counting => "counting",
        Protection::Oneshot => "oneshot",
        Protection::GrubReboot => "grub-reboot",
        Protection::Kexec => "kexec",
        Protection::None => "none",
        Protection::Unknown => "an unknown protection",
    }
}

/// Whether a reboot into the target changes what boots: every reason except a held-back unit,
/// which only restarts, and a system that was only never activated.
pub fn boot_inputs_changed(reasons: &[Reason]) -> bool {
    reasons
        .iter()
        .any(|reason| !matches!(reason, Reason::Unit { .. } | Reason::NotActivated))
}

/// The exit status of a boot check that already gave this boot's verdict, which it gives again
/// without acting: 0 passed or skipped, 1 failed. `None` while there is no verdict.
pub fn settled_exit(state: BootCheckState) -> Option<i32> {
    match state {
        BootCheckState::Passed | BootCheckState::Skipped => Some(0),
        BootCheckState::Failed => Some(1),
        BootCheckState::None | BootCheckState::Pending | BootCheckState::Unknown => None,
    }
}

/// The properties of `belay-boot-check.service` that [`boot_check_unit_pending`] reads.
pub const BOOT_CHECK_UNIT_PROPERTIES: [&str; 3] =
    ["LoadState", "ActiveState", "ConditionTimestampMonotonic"];

/// Whether the boot check is still to give its verdict, before it wrote any record: its unit
/// runs, or waits to start, its condition not checked yet (`ConditionResult` reads `no` both
/// before the check and after a failed one, so the check's time tells them apart). A unit whose
/// condition failed (the booted system has no engine), that ended, or that does not exist gives
/// none.
pub fn boot_check_unit_pending(properties: &BTreeMap<String, String>) -> bool {
    let get = |name: &str| properties.get(name).map_or("", String::as_str);
    if get("LoadState") != "loaded" {
        return false;
    }
    match get("ActiveState") {
        "activating" | "reloading" => true,
        "inactive" => get("ConditionTimestampMonotonic") == "0",
        _ => false,
    }
}

/// Where the records below live; they outlive a reboot.
pub const STATE_DIR: &str = "/var/lib/belay";
/// A system that waits for its boot trial. The rollback script refuses to reboot while it exists.
pub const STAGED_FILE: &str = "/var/lib/belay/staged.json";
/// The last boot trial that failed its boot check or never got that far.
pub const FAILED_FILE: &str = "/var/lib/belay/failed.json";
/// How the next boot of the system that was kept last is protected ([`Plan`]).
pub const PLAN_FILE: &str = "/var/lib/belay/boot.json";
/// This boot's boot check verdict.
pub const BOOT_CHECK_FILE: &str = "/run/belay/boot-check.json";

/// `staged.json`: a system that waits for the boot that tries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Staged {
    /// The system to try.
    pub system: String,
    /// What the system profile points at once it is committed: the parent of a specialisation.
    pub target: String,
    /// What the loader starts by default meanwhile: the old system, which a failed boot trial goes
    /// back to, or the new one under `counting`. Empty when belay could not make it a tested system,
    /// so that nothing trusts it: not a restart, and not a rollback that wants to reboot.
    pub default: String,
    /// The system that booted when it was staged. Under `counting`, the tested system that the menu
    /// keeps, which a failed boot trial goes back to when the loader's files do not say what starts
    /// next.
    pub previous: String,
    pub protection: Protection,
    /// The loader the one-time entry was armed in; the rollback script clears it there.
    #[serde(default)]
    pub loader: LoaderKind,
    /// A one-time entry or boot counter is set for the next boot.
    pub armed: bool,
    pub staged_at: u64,
}

impl Staged {
    /// Whether `system` waits for its boot trial behind a tested default. Without one it must be
    /// staged anew.
    pub fn holds(&self, system: &str) -> bool {
        self.system == system && !self.default.is_empty()
    }

    /// The system that a failed boot trial goes back to; empty when there is no tested one.
    pub fn goes_back_to(&self) -> &str {
        if self.default == self.system {
            &self.previous
        } else {
            &self.default
        }
    }
}

/// `failed.json`: a system whose boot trial failed, and what the host fell back to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedBoot {
    pub system: String,
    /// What the system profile pointed at for it.
    pub target: String,
    /// The system the host went back to; the failed one itself when it could not go back.
    pub previous: String,
    /// The boot that recorded the failure.
    pub boot_id: String,
    pub message: String,
}

impl FailedBoot {
    /// Whether the host fell back to `system`.
    pub fn led_to(&self, system: &str) -> bool {
        self.previous == system && self.system != system
    }

    pub fn warning(&self) -> String {
        let now = if self.previous == self.system {
            "the host could not go back and stayed on it".to_string()
        } else {
            format!("the host fell back to {}", self.previous)
        };
        format!(
            "{} failed its boot trial (recorded in boot {}): {}; {now}",
            self.system, self.boot_id, self.message
        )
    }
}

/// `boot.json`: how the last commit or stage protected the restart into `system`. With `counting` it is
/// written before the installer runs, and while its `staged` names `system`, the next boot of that is a
/// trial.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub system: String,
    pub boot: BootReport,
}

impl Plan {
    /// The system that `counting` has on trial as of this plan, which knows it before the staged record does.
    pub fn on_trial(&self) -> Option<&str> {
        let counting = self.boot.protection == Protection::Counting;
        self.boot
            .staged
            .as_deref()
            .filter(|&staged| counting && staged == self.system)
    }

    /// The boot trial of `booted` when its install ended before it wrote the staged record, which comes
    /// after `counting` made it the default. `target` is what the system profile points at for it.
    pub fn cut_short(&self, booted: &str, target: String) -> Option<Staged> {
        (self.on_trial() == Some(booted)).then(|| Staged {
            system: booted.to_string(),
            target,
            default: booted.to_string(),
            // Not known. Only a loader whose files do not say what starts next would need it.
            previous: booted.to_string(),
            protection: Protection::Counting,
            loader: LoaderKind::SystemdBoot,
            armed: false,
            staged_at: 0,
        })
    }
}

/// Reads a JSON record; `None` when it does not exist.
pub fn read_record<T: DeserializeOwned>(path: &str) -> Result<Option<T>, Error> {
    let path = Path::new(path);
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(Error::json(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::io("read", path)(error)),
    }
}

/// Writes a JSON record atomically and durably: a power cut right after a stage must still find
/// it.
pub fn write_record<T: Serialize>(path: &str, record: &T) -> Result<(), Error> {
    let path = Path::new(path);
    let dir = path.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(dir).map_err(Error::io("create", dir))?;
    let temporary = path.with_extension("json.tmp");
    let text = serde_json::to_string(record).map_err(Error::json(path))?;
    let mut file = fs::File::create(&temporary).map_err(Error::io("create", &temporary))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(Error::io("write", &temporary))?;
    fs::rename(&temporary, path).map_err(Error::io("replace", path))?;
    sync_dir(dir)
}

fn sync_dir(dir: &Path) -> Result<(), Error> {
    fs::File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(Error::io("sync", dir))
}

/// Removes a record; one that does not exist is already removed.
pub fn remove_record(path: &str) -> Result<(), Error> {
    let path = Path::new(path);
    match fs::remove_file(path) {
        Ok(()) => sync_dir(path.parent().unwrap_or(Path::new("/"))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Error::io("remove", path)(error)),
    }
}

#[cfg(test)]
mod tests;
