//! The generations of this machine's system profile, and which one `belay rollback` goes to.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result};

const PROFILES: &str = "/nix/var/nix/profiles";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation {
    pub number: u64,
    /// The system it holds.
    pub system: String,
    pub made: SystemTime,
}

impl Generation {
    pub fn describe(&self) -> String {
        format!(
            "generation {} from {}: {}",
            self.number,
            local_time(self.made),
            self.system
        )
    }
}

/// The number in a profile link's name, `system-12-link`.
fn number(link: &str) -> Option<u64> {
    link.strip_prefix("system-")?
        .strip_suffix("-link")?
        .parse()
        .ok()
}

/// The system profile's generations in number order, and the one it points at.
pub fn read() -> Result<(Vec<Generation>, Option<u64>)> {
    let failed = |source: std::io::Error| {
        Error::failed(format!("cannot read the generations in {PROFILES}")).with_source(source)
    };
    let mut all = Vec::new();
    for entry in std::fs::read_dir(PROFILES).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let Some(number) = entry.file_name().to_str().and_then(number) else {
            continue;
        };
        // Every NixOS system has `nixos-version` at its top, also behind the wrapper of deploy-rs.
        let Ok(version) = std::fs::canonicalize(entry.path().join("nixos-version")) else {
            continue;
        };
        let Some(system) = version.parent() else {
            continue;
        };
        all.push(Generation {
            number,
            system: system.to_string_lossy().into_owned(),
            made: entry
                .metadata()
                .and_then(|link| link.modified())
                .map_err(failed)?,
        });
    }
    all.sort_by_key(|generation| generation.number);
    let current = std::fs::read_link(Path::new(PROFILES).join("system"))
        .ok()
        .and_then(|link| number(link.file_name()?.to_str()?));
    Ok((all, current))
}

/// Where a rollback goes: the generation `to`; else, when the running system is in no generation
/// (`nixos-rebuild test`), the profile's own; else the newest one before the profile's that holds
/// another system. Two generations may hold the same system, and after a rollback the newest does.
pub fn choose<'a>(
    all: &'a [Generation],
    current: Option<u64>,
    running: &str,
    to: Option<u64>,
) -> Result<&'a Generation> {
    if let Some(to) = to {
        return all
            .iter()
            .find(|generation| generation.number == to)
            .ok_or_else(|| {
                let numbers: Vec<String> = all.iter().map(|g| g.number.to_string()).collect();
                Error::usage(format!(
                    "there is no generation {to}; there are: {}",
                    numbers.join(", ")
                ))
            });
    }
    let profile = all
        .iter()
        .find(|generation| Some(generation.number) == current)
        .ok_or_else(|| Error::refused("the system profile points at no generation"))?;
    if !all.iter().any(|generation| generation.system == running) {
        return Ok(profile);
    }
    all.iter()
        .rev()
        .find(|generation| {
            generation.number < profile.number && generation.system != profile.system
        })
        .ok_or_else(|| {
            Error::refused(format!(
                "there is no earlier system to go back to; generation {} is the oldest",
                profile.number
            ))
        })
}

/// The commands that go back without belay: at once (`switch`) or at the next boot (`boot`).
pub fn plain_rollback(target: &Generation, action: &str) -> String {
    format!(
        "sudo nix-env --profile {PROFILES}/system --switch-generation {} && sudo \
         {PROFILES}/system/bin/switch-to-configuration {action}",
        target.number
    )
}

/// `2026-12-21 10:15` in this machine's time zone.
fn local_time(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let seconds = libc::time_t::try_from(seconds).unwrap_or(libc::time_t::MAX);
    // SAFETY: `tm` is plain data, and `localtime_r` only writes the one it is given.
    let parts = unsafe {
        let mut parts: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut parts).is_null() {
            return "an unknown time".into();
        }
        parts
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        parts.tm_year + 1900,
        parts.tm_mon + 1,
        parts.tm_mday,
        parts.tm_hour,
        parts.tm_min
    )
}

#[cfg(test)]
mod tests {
    use belay_protocol::exit;

    use super::*;

    fn generations(systems: &[(u64, &str)]) -> Vec<Generation> {
        systems
            .iter()
            .map(|(number, system)| Generation {
                number: *number,
                system: system.to_string(),
                made: UNIX_EPOCH,
            })
            .collect()
    }

    fn chosen(systems: &[(u64, &str)], current: u64, running: &str) -> u64 {
        let all = generations(systems);
        choose(&all, Some(current), running, None).unwrap().number
    }

    #[test]
    fn goes_to_the_previous_system() {
        assert_eq!(chosen(&[(1, "a"), (2, "b"), (3, "c")], 3, "c"), 2);
    }

    #[test]
    fn skips_generations_that_hold_the_same_system() {
        assert_eq!(chosen(&[(1, "a"), (2, "b"), (3, "b")], 3, "b"), 1);
    }

    #[test]
    fn a_second_rollback_returns() {
        // Going back from `b` made generation 3 with `a`.
        assert_eq!(chosen(&[(1, "a"), (2, "b"), (3, "a")], 3, "a"), 2);
    }

    #[test]
    fn a_system_kept_only_for_the_next_boot_is_taken_back() {
        // `--goal boot` set generation 3; 2 still runs.
        assert_eq!(chosen(&[(1, "a"), (2, "b"), (3, "c")], 3, "b"), 2);
    }

    #[test]
    fn a_tested_system_in_no_generation_goes_back_to_the_profile() {
        assert_eq!(chosen(&[(1, "a"), (2, "b")], 2, "tested"), 2);
    }

    #[test]
    fn a_profile_that_was_moved_back_looks_further_back_only() {
        assert_eq!(chosen(&[(1, "a"), (2, "b"), (3, "c")], 2, "b"), 1);
    }

    #[test]
    fn a_named_generation() {
        let all = generations(&[(1, "a"), (2, "b"), (3, "c")]);
        assert_eq!(choose(&all, Some(3), "c", Some(1)).unwrap().number, 1);
        let error = choose(&all, Some(3), "c", Some(9)).unwrap_err();
        assert_eq!(error.exit, exit::USAGE);
        assert!(error.to_string().contains("1, 2, 3"), "{error}");
    }

    #[test]
    fn nothing_to_go_back_to() {
        let all = generations(&[(4, "a"), (5, "a")]);
        let error = choose(&all, Some(5), "a", None).unwrap_err();
        assert_eq!(error.exit, exit::REFUSED);
        assert!(choose(&all, None, "a", None).is_err());
    }

    #[test]
    fn link_names() {
        assert_eq!(number("system-12-link"), Some(12));
        assert_eq!(number("system"), None);
        assert_eq!(number("system-profiles"), None);
    }
}
