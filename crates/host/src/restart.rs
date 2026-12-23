//! Why a running system differs from what a reboot into the target would start: compares the
//! booted toplevel with the target toplevel, plus the liveness of held-back units.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use belay_protocol::Reason;
use serde::Deserialize;

use crate::Error;
use crate::units::UnitSource;

/// The reasons a reboot into `target` owes: `reasons`, or, when nothing else differs, that
/// `target` was never activated (kept for the next boot only): it neither runs nor booted. A
/// target that booted is what a `test` returns to, which owes nothing.
pub fn owed(mut reasons: Vec<Reason>, target: &str, running: &str, booted: &str) -> Vec<Reason> {
    if reasons.is_empty() && target != running && target != booted {
        reasons.push(Reason::NotActivated);
    }
    reasons
}

/// Whether a unit runs now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitLiveness {
    /// Active with a live process. When liveness cannot be determined, callers answer this, so a
    /// held-back unit is listed rather than missed.
    Running,
    /// Inactive, or active without a process (a oneshot with `RemainAfterExit`).
    NotRunning,
}

/// The reasons, in a fixed order: boot inputs, init interface, inhibitors, held-back units,
/// firmware, module options, fstab, crypttab, triggers.
///
/// Boot inputs and firmware compare their resolved symlink targets; the other files compare
/// content. A missing input on both sides is no change; missing on one side is a change.
/// Inhibitors and triggers count only for a key present on both sides with a changed value, as
/// `switch-to-configuration` judges inhibitors. A held-back unit is a `.service` that exists in
/// both systems, whose main file or drop-ins differ, that the target marks as left running by the
/// switch ([`crate::units::UnitFile::held_back`]), and that `live` reports running; `live` is only
/// asked about such units.
pub fn restart_reasons(
    booted: &Path,
    target: &Path,
    live: &dyn Fn(&str) -> UnitLiveness,
) -> Result<Vec<Reason>, Error> {
    let both = |name: &str| (booted.join(name), target.join(name));
    let link_changed = |name: &str| {
        let (old, new) = both(name);
        Ok::<_, Error>(resolved(&old)? != resolved(&new)?)
    };
    let content_changed = |name: &str| {
        let (old, new) = both(name);
        Ok::<_, Error>(content(&old)? != content(&new)?)
    };
    let changed = |pairs: Vec<(bool, Reason)>| {
        pairs
            .into_iter()
            .filter_map(|(changed, reason)| changed.then_some(reason))
    };

    let mut reasons: Vec<Reason> = changed(vec![
        (link_changed("kernel")?, Reason::Kernel),
        (link_changed("initrd")?, Reason::Initrd),
        (link_changed("kernel-modules")?, Reason::KernelModules),
        (content_changed("kernel-params")?, Reason::KernelParams),
        (link_changed("dtbs")?, Reason::Dtbs),
        (
            content_changed("init-interface-version")?,
            Reason::InitInterface,
        ),
    ])
    .collect();
    reasons.extend(
        changed_keys(&inhibitors(booted)?, &inhibitors(target)?)
            .into_iter()
            .map(|name| Reason::Inhibitor { name }),
    );
    reasons.extend(
        held_back_units(booted, target, live)?
            .into_iter()
            .map(|name| Reason::Unit { name }),
    );
    let (old_options, new_options) = both("etc/modprobe.d");
    reasons.extend(changed(vec![
        (link_changed("firmware")?, Reason::Firmware),
        (
            tree(&old_options)? != tree(&new_options)?,
            Reason::ModuleOptions,
        ),
        (content_changed("etc/fstab")?, Reason::Fstab),
        (content_changed("etc/crypttab")?, Reason::Crypttab),
    ]));
    reasons.extend(
        changed_keys(&triggers(booted)?, &triggers(target)?)
            .into_iter()
            .map(|name| Reason::Trigger { name }),
    );
    Ok(reasons)
}

fn missing(error: &std::io::Error) -> bool {
    error.kind() == ErrorKind::NotFound
}

fn resolved(path: &Path) -> Result<Option<PathBuf>, Error> {
    match fs::canonicalize(path) {
        Ok(target) => Ok(Some(target)),
        Err(error) if missing(&error) => Ok(None),
        Err(error) => Err(Error::io("resolve", path)(error)),
    }
}

fn content(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if missing(&error) => Ok(None),
        Err(error) => Err(Error::io("read", path)(error)),
    }
}

/// Every file under `path` (following symlinks) by relative path, with its content.
fn tree(path: &Path) -> Result<Option<BTreeMap<PathBuf, Vec<u8>>>, Error> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if missing(&error) => return Ok(None),
        Err(error) => return Err(Error::io("inspect", path)(error)),
    };
    let mut files = BTreeMap::new();
    if metadata.is_dir() {
        collect(path, Path::new(""), &mut files)?;
    } else {
        files.insert(
            PathBuf::new(),
            fs::read(path).map_err(Error::io("read", path))?,
        );
    }
    Ok(Some(files))
}

fn collect(
    root: &Path,
    relative: &Path,
    files: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> Result<(), Error> {
    let dir = root.join(relative);
    for entry in fs::read_dir(&dir).map_err(Error::io("list", &dir))? {
        let entry = entry.map_err(Error::io("list", &dir))?;
        let relative = relative.join(entry.file_name());
        let path = root.join(&relative);
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() => collect(root, &relative, files)?,
            Ok(_) => {
                let bytes = fs::read(&path).map_err(Error::io("read", &path))?;
                files.insert(relative, bytes);
            }
            // A dangling symlink: record its target rather than failing status or start.
            Err(error) if missing(&error) => {
                let target = fs::read_link(&path)
                    .map(|link| format!("symlink:{}", link.display()).into_bytes())
                    .unwrap_or_default();
                files.insert(relative, target);
            }
            Err(error) => return Err(Error::io("inspect", &path)(error)),
        }
    }
    Ok(())
}

fn changed_keys<V: PartialEq>(old: &BTreeMap<String, V>, new: &BTreeMap<String, V>) -> Vec<String> {
    old.iter()
        .filter(|(key, value)| new.get(*key).is_some_and(|new| new != *value))
        .map(|(key, _)| key.clone())
        .collect()
}

fn inhibitors(toplevel: &Path) -> Result<BTreeMap<String, serde_json::Value>, Error> {
    let path = toplevel.join("switch-inhibitors");
    match content(&path)? {
        None => Ok(BTreeMap::new()),
        Some(bytes) => serde_json::from_slice(&bytes).map_err(Error::json(&path)),
    }
}

#[derive(Deserialize)]
struct Triggers {
    #[serde(default, rename = "restartTriggers")]
    restart_triggers: BTreeMap<String, String>,
}

// Read on their own, so a booted system without belay, or with another `belay.json` version,
// still compares.
fn triggers(toplevel: &Path) -> Result<BTreeMap<String, String>, Error> {
    let path = toplevel.join("belay.json");
    match content(&path)? {
        None => Ok(BTreeMap::new()),
        Some(bytes) => serde_json::from_slice::<Triggers>(&bytes)
            .map(|triggers| triggers.restart_triggers)
            .map_err(Error::json(&path)),
    }
}

fn held_back_units(
    booted: &Path,
    target: &Path,
    live: &dyn Fn(&str) -> UnitLiveness,
) -> Result<Vec<String>, Error> {
    let units = target.join("etc/systemd/system");
    let entries = match fs::read_dir(&units) {
        Ok(entries) => entries,
        Err(error) if missing(&error) => return Ok(Vec::new()),
        Err(error) => return Err(Error::io("list", &units)(error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let name = entry.map_err(Error::io("list", &units))?.file_name();
        if let Some(name) = name.to_str().filter(|name| name.ends_with(".service")) {
            names.push(name.to_string());
        }
    }
    names.sort();

    let mut held = Vec::new();
    for name in names {
        let path = units.join(&name);
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => continue,
            Err(error) if missing(&error) => continue,
            Err(error) => return Err(Error::io("inspect", &path)(error)),
        }
        let Some(old) = UnitSource::read(&booted.join("etc/systemd/system").join(&name))? else {
            continue;
        };
        let Some(new) = UnitSource::read(&path)? else {
            continue;
        };
        if old != new && new.parse().held_back() && live(&name) == UnitLiveness::Running {
            held.push(name);
        }
    }
    Ok(held)
}

#[cfg(test)]
mod tests;
