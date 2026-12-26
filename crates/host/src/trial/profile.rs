//! The system profile: what its generations hold, and which system a tool points it at.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use belay_host::Error;

pub const PROFILE: &str = "/nix/var/nix/profiles/system";
const SYSTEM_PROFILES: &str = "/nix/var/nix/profiles/system-profiles";

/// The system a profile entry holds: the entry itself, or the system inside a wrapper that links
/// to its files, which deploy-rs makes. Every NixOS system has `nixos-version` at its top.
pub fn held_system(entry: &Path) -> Option<String> {
    let version = fs::canonicalize(entry.join("nixos-version")).ok()?;
    version
        .parent()
        .map(|system| system.to_string_lossy().into_owned())
}

/// The links of a profile's generations, oldest first.
fn generations(profile: &Path) -> Result<Vec<PathBuf>, Error> {
    let profiles = profile.parent().unwrap_or(Path::new("/"));
    let name = profile.file_name().unwrap_or_default().to_string_lossy();
    let mut links = Vec::new();
    for entry in fs::read_dir(profiles).map_err(Error::io("list", profiles))? {
        let entry = entry.map_err(Error::io("list", profiles))?;
        let number = entry.file_name().to_str().and_then(|entry| {
            let number = entry.strip_prefix(&*name)?.strip_prefix('-')?;
            number.strip_suffix("-link")?.parse::<u64>().ok()
        });
        links.extend(number.map(|number| (number, entry.path())));
    }
    links.sort();
    Ok(links.into_iter().map(|(_, link)| link).collect())
}

/// The system the system profile holds.
pub fn profile_system() -> Option<String> {
    held_system(Path::new(PROFILE))
}

/// The system profile and the profiles in `system-profiles`.
fn profiles() -> impl Iterator<Item = PathBuf> {
    let others = fs::read_dir(SYSTEM_PROFILES)
        .into_iter()
        .flatten()
        .flatten();
    std::iter::once(PathBuf::from(PROFILE)).chain(
        others
            .map(|entry| entry.path())
            .filter(|path| !path.to_string_lossy().ends_with("-link")),
    )
}

/// Whether the system profile, or a profile in `system-profiles`, holds `target`.
pub fn profile_points_at(target: &str) -> bool {
    profiles().any(|profile| held_system(&profile).as_deref() == Some(target))
}

/// The systems in the newest `limit` generations of each profile: NixOS lists as many of every one in
/// the boot menu.
pub fn newest_systems(limit: usize) -> Result<BTreeSet<String>, Error> {
    let mut systems = BTreeSet::new();
    for profile in profiles() {
        let links = generations(&profile)?;
        systems.extend(
            links
                .iter()
                .rev()
                .take(limit)
                .filter_map(|link| held_system(link)),
        );
    }
    Ok(systems)
}

/// The system whose specialisation `toplevel` is, and its name: nixos-rebuild and other tools
/// point the system profile at the parent before they run a specialisation's program.
pub fn parent_of(toplevel: &Path) -> Option<(PathBuf, String)> {
    let profile = PathBuf::from(profile_system()?);
    if profile == toplevel {
        return None;
    }
    let name = specialisation_name(&profile, toplevel)?;
    Some((profile, name))
}

/// What a generation of the system profile holds for `system`: `system` itself, or else its parent,
/// because tools point the profile at the parent of a specialisation. The newest such parent, and
/// `rejected` only when no other has it. Also `system` when no generation holds either.
pub fn generation_target(system: &str, rejected: &str) -> Result<String, Error> {
    let held: Vec<String> = generations(Path::new(PROFILE))?
        .iter()
        .rev()
        .filter_map(|link| held_system(link))
        .collect();
    Ok(holder_of(system, &held, rejected).unwrap_or_else(|| system.to_string()))
}

/// [`generation_target`] among the systems that the generations hold, newest first; `None` when none
/// of them qualifies.
fn holder_of(system: &str, held: &[String], rejected: &str) -> Option<String> {
    if held.iter().any(|held| held == system) {
        return Some(system.to_string());
    }
    let parents: Vec<&String> = held
        .iter()
        .filter(|held| specialisation_name(Path::new(held), Path::new(system)).is_some())
        .collect();
    parents
        .iter()
        .find(|parent| **parent != rejected)
        .or(parents.first())
        .map(|parent| parent.to_string())
}

/// The name of the specialisation of `parent` that `toplevel` is.
fn specialisation_name(parent: &Path, toplevel: &Path) -> Option<String> {
    fs::read_dir(parent.join("specialisation"))
        .ok()?
        .flatten()
        .find(|entry| fs::canonicalize(entry.path()).is_ok_and(|path| path == toplevel))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_specialisation_is_held_by_the_newest_parent_that_is_not_rejected() {
        let scratch = std::env::temp_dir().join(format!("belay-holder-{}", std::process::id()));
        let system = |name: &str| scratch.join(name).to_string_lossy().into_owned();
        for (parent, specialisation) in [
            ("older", "night"),
            ("newer", "night"),
            ("rejected", "night"),
            ("rejected", "alone"),
        ] {
            let links = scratch.join(parent).join("specialisation");
            fs::create_dir_all(&links).unwrap();
            fs::create_dir_all(scratch.join(specialisation)).unwrap();
            symlink(scratch.join(specialisation), links.join(specialisation)).unwrap();
        }
        let holder = |wanted: &str, held: &[&str]| {
            let held: Vec<String> = held.iter().map(|name| system(name)).collect();
            holder_of(&system(wanted), &held, &system("rejected"))
        };
        let all = ["rejected", "newer", "older"];
        assert_eq!(holder("night", &all), Some(system("newer")));
        // The specialisation was started from the system on trial itself.
        assert_eq!(holder("alone", &all), Some(system("rejected")));
        // A generation of its own comes first, however old.
        let own = ["rejected", "newer", "night"];
        assert_eq!(holder("night", &own), Some(system("night")));
        assert_eq!(holder("night", &["other"]), None);
        fs::remove_dir_all(&scratch).unwrap();
    }
}
