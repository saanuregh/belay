//! Dynamic `usage-rs` value completers for `belay` (`__complete_word__`):
//!
//! - `belay rollback --to <TAB>`: reads local NixOS generations directly from
//!   `/nix/var/nix/profiles` (< 1 ms, no Nix evaluation).
//! - `belay deploy|plan|status|doctor|check|build|restart|exec <TAB>` and `confirm|rollback <TAB>`:
//!   reads a best-effort local host/tag cache refreshed whenever `belay` evaluates an inventory.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use usage_rs::complete::{Candidate, CompleteCtx};

use crate::inventory::Inventory;
use crate::local::generations::{self, Generation};
use crate::ui;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedInventory {
    hosts: Vec<CachedHost>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedHost {
    name: String,
    wave: i64,
    tags: Vec<String>,
}

fn cache_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("belay").join("hosts.json"));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".cache")
            .join("belay")
            .join("hosts.json"),
    )
}

/// Persists evaluated hosts and tags for instant tab completion on subsequent commands.
/// Best-effort: failures (read-only home, sandboxed runs) are silently ignored.
pub fn cache_inventory(inventory: &Inventory) {
    let Some(path) = cache_path() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let payload = CachedInventory {
        hosts: inventory
            .hosts
            .iter()
            .map(|h| CachedHost {
                name: h.name.clone(),
                wave: h.deploy.wave,
                tags: h.deploy.tags.clone(),
            })
            .collect(),
    };
    let Ok(json) = serde_json::to_vec(&payload) else {
        return;
    };
    let Ok(mut tmp) = tempfile::NamedTempFile::new_in(parent) else {
        return;
    };
    if tmp.write_all(&json).is_ok() {
        let _ = tmp.persist(&path);
    }
}

fn read_cached_hosts() -> Vec<CachedHost> {
    let Some(path) = cache_path() else {
        return Vec::new();
    };
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    serde_json::from_slice::<CachedInventory>(&bytes)
        .map(|cached| cached.hosts)
        .unwrap_or_default()
}

/// Dynamic completer for `belay rollback --to <GEN>`: lists local NixOS generations newest-first.
pub fn complete_generations<T>(_partial: &T, _ctx: &CompleteCtx<'_>) -> Vec<Candidate<'static>> {
    let Ok((all, current)) = generations::read() else {
        return Vec::new();
    };
    generation_candidates(&all, current, SystemTime::now())
}

/// Dynamic completer for selector arguments (`host`, `web-*`, `@tag`).
pub fn complete_selectors<T>(_partial: &T, _ctx: &CompleteCtx<'_>) -> Vec<Candidate<'static>> {
    candidates_from_hosts(&read_cached_hosts(), true)
}

/// Dynamic completer for single-host arguments (`confirm HOST`, `rollback HOST`).
pub fn complete_hosts<T>(_partial: &T, _ctx: &CompleteCtx<'_>) -> Vec<Candidate<'static>> {
    candidates_from_hosts(&read_cached_hosts(), false)
}

fn generation_candidates(
    all: &[Generation],
    current: Option<u64>,
    now: SystemTime,
) -> Vec<Candidate<'static>> {
    all.iter()
        .rev()
        .map(|entry| {
            let mut desc = ui::relative_age(entry.made, now);
            if let Some(ver) = &entry.nixos_version {
                desc.push_str(&format!(" · NixOS {ver}"));
            }
            if Some(entry.number) == current {
                desc.push_str(" (current)");
            }
            if !entry.has_engine {
                desc.push_str(" [no belay]");
            }
            Candidate::described(entry.number.to_string(), desc)
        })
        .collect()
}

fn candidates_from_hosts(hosts: &[CachedHost], include_tags: bool) -> Vec<Candidate<'static>> {
    let mut out = Vec::new();
    let mut by_tag: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for host in hosts {
        let mut desc = format!("wave {}", host.wave);
        if !host.tags.is_empty() {
            let tags: Vec<String> = host.tags.iter().map(|t| format!("@{t}")).collect();
            desc.push_str(&format!(" · {}", tags.join(" ")));
        }
        out.push(Candidate::described(host.name.clone(), desc));
        if include_tags {
            for tag in &host.tags {
                by_tag
                    .entry(tag.as_str())
                    .or_default()
                    .push(host.name.as_str());
            }
        }
    }
    if include_tags {
        for (tag, members) in by_tag {
            let noun = if members.len() == 1 { "host" } else { "hosts" };
            out.push(Candidate::described(
                format!("@{tag}"),
                format!("{} {noun} ({})", members.len(), members.join(", ")),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn host_and_tag_candidates_include_waves_and_counts() {
        let hosts = vec![
            CachedHost {
                name: "gw".into(),
                wave: 0,
                tags: vec!["edge".into()],
            },
            CachedHost {
                name: "web-1".into(),
                wave: 1,
                tags: vec!["web".into()],
            },
            CachedHost {
                name: "web-2".into(),
                wave: 1,
                tags: vec!["web".into(), "edge".into()],
            },
        ];
        let with_tags = candidates_from_hosts(&hosts, true);
        assert_eq!(with_tags.len(), 5);
        assert_eq!(with_tags[0].value, "gw");
        assert_eq!(with_tags[0].description.as_deref(), Some("wave 0 · @edge"));
        assert!(with_tags.iter().any(|c| {
            c.value == "@web" && c.description.as_deref() == Some("2 hosts (web-1, web-2)")
        }));
        assert!(with_tags.iter().any(|c| {
            c.value == "@edge" && c.description.as_deref() == Some("2 hosts (gw, web-2)")
        }));

        let hosts_only = candidates_from_hosts(&hosts, false);
        assert_eq!(hosts_only.len(), 3);
        assert!(hosts_only.iter().all(|c| !c.value.starts_with('@')));
    }

    #[test]
    fn generation_candidates_are_newest_first_with_metadata() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let gens = vec![
            Generation {
                number: 41,
                system: "/nix/store/aaa-nixos".into(),
                made: now - Duration::from_secs(86_400),
                nixos_version: Some("26.05".into()),
                kernel: None,
                has_engine: false,
            },
            Generation {
                number: 42,
                system: "/nix/store/bbb-nixos".into(),
                made: now - Duration::from_secs(600),
                nixos_version: Some("26.11".into()),
                kernel: None,
                has_engine: true,
            },
        ];
        let candidates = generation_candidates(&gens, Some(42), now);
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].value, "42");
        assert!(
            candidates[0]
                .description
                .as_deref()
                .unwrap()
                .contains("(current)")
        );
        assert_eq!(candidates[1].value, "41");
        assert!(
            candidates[1]
                .description
                .as_deref()
                .unwrap()
                .contains("[no belay]")
        );
    }
}
