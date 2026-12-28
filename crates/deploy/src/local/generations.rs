//! The generations of this machine's system profile, and which one `belay rollback` goes to.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use belay_protocol::Report;
use serde_json::json;

use crate::drive::words;
use crate::error::{Error, Result};
use crate::ui::{self, Palette};

const PROFILES: &str = "/nix/var/nix/profiles";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation {
    pub number: u64,
    /// The system it holds.
    pub system: String,
    pub made: SystemTime,
    pub nixos_version: Option<String>,
    pub kernel: Option<String>,
    pub has_engine: bool,
}

impl Generation {
    /// `generation 361 · NixOS 26.11 · 2h ago`.
    pub fn brief(&self) -> String {
        let version = self
            .nixos_version
            .as_deref()
            .map(|version| format!(" · NixOS {version}"))
            .unwrap_or_default();
        let age = ui::relative_age(self.made, SystemTime::now());
        format!("generation {}{version} · {age}", self.number)
    }

    pub fn describe(&self) -> String {
        let age = ui::relative_age(self.made, SystemTime::now());
        let version = self
            .nixos_version
            .as_deref()
            .map(|v| format!(" · NixOS {v}"))
            .unwrap_or_default();
        format!(
            "generation {} from {} ({age}){version}: {}",
            self.number,
            local_time(self.made),
            self.system
        )
    }
}

/// The system profile's generations, to name systems by. Without any, a system is its store path.
#[derive(Debug, Default)]
pub struct Profile {
    all: Vec<Generation>,
    current: Option<u64>,
}

impl Profile {
    /// As it is now; empty when it cannot be read.
    pub fn now() -> Profile {
        read().map_or_else(
            |_| Profile::default(),
            |(all, current)| Profile { all, current },
        )
    }

    #[cfg(test)]
    pub fn with(all: Vec<Generation>, current: u64) -> Profile {
        Profile {
            all,
            current: Some(current),
        }
    }

    /// The newest generation that holds `system`.
    fn of(&self, system: &str) -> Option<&Generation> {
        self.all
            .iter()
            .rev()
            .find(|generation| generation.system == system)
    }

    pub fn number(&self, system: &str) -> Option<u64> {
        self.of(system).map(|generation| generation.number)
    }

    /// `generation 349 (NixOS 26.11)`.
    pub fn name(&self, system: &str) -> String {
        format!("{}{}", self.short(system), self.version(system))
    }

    /// `generation 349`, or the system's path when no generation holds it.
    pub fn short(&self, system: &str) -> String {
        self.number(system).map_or_else(
            || system.to_string(),
            |number| format!("generation {number}"),
        )
    }

    /// ` (NixOS 26.11)`, to stand after [`Profile::short`]; empty when it is not known.
    pub fn version(&self, system: &str) -> String {
        self.of(system)
            .and_then(|generation| generation.nixos_version.as_ref())
            .map_or_else(String::new, |version| format!(" (NixOS {version})"))
    }

    /// The generation `belay rollback` would go to from `running`.
    pub fn before(&self, running: &str, staged: Option<&str>) -> Option<u64> {
        choose(&self.all, self.current, running, staged, None)
            .ok()
            .map(|generation| generation.number)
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
        let nixos_version = std::fs::read_to_string(&version)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());
        let kernel = read_kernel_version(system);
        let has_engine = system.join("bin/belay-host").exists();
        all.push(Generation {
            number,
            system: system.to_string_lossy().into_owned(),
            made: entry
                .metadata()
                .and_then(|link| link.modified())
                .map_err(failed)?,
            nixos_version,
            kernel,
            has_engine,
        });
    }
    all.sort_by_key(|generation| generation.number);
    let current = std::fs::read_link(Path::new(PROFILES).join("system"))
        .ok()
        .and_then(|link| number(link.file_name()?.to_str()?));
    Ok((all, current))
}

fn read_kernel_version(system: &Path) -> Option<String> {
    let modules = system.join("kernel-modules/lib/modules");
    std::fs::read_dir(modules)
        .ok()?
        .flatten()
        .find_map(|entry| entry.file_name().into_string().ok())
}

/// What is running, booted, and booting next on this machine, for `belay generations`.
pub struct HostContext {
    pub running: Option<String>,
    pub booted: Option<String>,
    pub next_boot: Option<String>,
}

impl HostContext {
    pub fn from_report(report: Option<&Report>) -> HostContext {
        let canonical = |path: &str| {
            std::fs::canonicalize(path)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        };
        let running = report
            .map(|r| r.running.clone())
            .or_else(|| canonical("/run/current-system"));
        let booted = report
            .map(|r| r.booted.clone())
            .or_else(|| canonical("/run/booted-system"));
        let next_boot = report.and_then(words::next_boot).map(str::to_string);
        HostContext {
            running,
            booted,
            next_boot,
        }
    }
}

/// Renders the local generations table, newest first.
pub fn render_table(
    all: &[Generation],
    current: Option<u64>,
    context: &HostContext,
    now: SystemTime,
    palette: Palette,
) -> String {
    if all.is_empty() {
        return "no system generations found\n".to_string();
    }
    let rows: Vec<Vec<String>> = all
        .iter()
        .rev()
        .map(|entry| {
            let is_profile = Some(entry.number) == current;
            let is_running = context.running.as_deref() == Some(entry.system.as_str());
            let is_booted = context.booted.as_deref() == Some(entry.system.as_str());
            let is_next = context.next_boot.as_deref() == Some(entry.system.as_str());
            let mut tags = Vec::new();
            if is_running {
                tags.push("running");
            }
            if is_booted {
                tags.push("booted");
            }
            if is_profile && !is_running {
                tags.push("profile");
            }
            if is_next && !is_running {
                tags.push("next boot");
            }
            if !entry.has_engine {
                tags.push("no belay");
            }
            let num = if is_running || is_profile {
                palette.bold(&entry.number.to_string())
            } else {
                entry.number.to_string()
            };
            let date = format!(
                "{} ({})",
                local_time(entry.made),
                ui::relative_age(entry.made, now)
            );
            let hash_cell = ui::hyperlink(
                palette,
                &format!("file://{}", entry.system),
                words::short(&entry.system),
            );
            vec![
                num,
                date,
                entry.nixos_version.clone().unwrap_or_else(|| "-".into()),
                entry.kernel.clone().unwrap_or_else(|| "-".into()),
                hash_cell,
                tags.join(", "),
            ]
        })
        .collect();
    ui::table(
        palette,
        &["gen", "built", "nixos", "kernel", "system", "state"],
        &rows,
        &["system", "kernel", "nixos"],
    )
}

pub fn render_json(all: &[Generation], current: Option<u64>, context: &HostContext) -> String {
    let items: Vec<serde_json::Value> = all
        .iter()
        .rev()
        .map(|entry| {
            let created = entry
                .made
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            json!({
                "number": entry.number,
                "system": entry.system,
                "created_unix": created,
                "nixos_version": entry.nixos_version,
                "kernel": entry.kernel,
                "has_engine": entry.has_engine,
                "profile": Some(entry.number) == current,
                "running": context.running.as_deref() == Some(entry.system.as_str()),
                "booted": context.booted.as_deref() == Some(entry.system.as_str()),
                "next_boot": context.next_boot.as_deref() == Some(entry.system.as_str()),
            })
        })
        .collect();
    json!({"type": "generations", "generations": items}).to_string()
}

/// Opens a fuzzy-searchable `demand::Select` menu listing every generation newest-first and
/// returns the chosen generation number.
pub fn pick_interactive(
    all: &[Generation],
    current: Option<u64>,
    context: &HostContext,
) -> Result<u64> {
    if all.is_empty() {
        return Err(Error::refused("no system generations found"));
    }
    let now = SystemTime::now();
    let theme = ui::prompt_theme();
    let mut select = demand::Select::new("Roll back to generation")
        .description("Type to filter, ↑/↓ to choose, Enter to confirm, Esc to cancel")
        .filterable(true)
        .theme(&theme);
    for entry in all.iter().rev() {
        let mut tags = Vec::new();
        if context.running.as_deref() == Some(entry.system.as_str()) {
            tags.push("running");
        }
        if context.booted.as_deref() == Some(entry.system.as_str()) {
            tags.push("booted");
        }
        if Some(entry.number) == current && !tags.contains(&"running") {
            tags.push("profile");
        }
        if !entry.has_engine {
            tags.push("no belay");
        }
        let age = ui::relative_age(entry.made, now);
        let badge = if tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", tags.join(", "))
        };
        let label = format!(
            "#{}  {} ({age}){badge}",
            entry.number,
            local_time(entry.made)
        );
        let desc = format!(
            "NixOS {} · kernel {} · {}",
            entry.nixos_version.as_deref().unwrap_or("-"),
            entry.kernel.as_deref().unwrap_or("-"),
            words::short(&entry.system)
        );
        select = select.option(
            demand::DemandOption::new(entry.number)
                .label(&label)
                .description(&desc),
        );
    }
    let _pause = ui::progress::PauseGuard::acquire();
    let result = select.run();
    crate::terminal::finish_demand();
    crate::interrupt::check()?;
    result.map_err(|err| match err.kind() {
        std::io::ErrorKind::Interrupted => Error::declined("nothing chosen; nothing changed"),
        _ => Error::refused("could not read the choice from the terminal").with_source(err),
    })
}

/// Where a rollback goes: the generation `to`; else, when the running system is in no generation
/// (`nixos-rebuild test`), or another system than the profile's is `staged` (the boot menu had no room
/// for the old one, or `kexec` tries it), the profile's own; else the newest one before the profile's that holds
/// another system. Two generations may hold the same system, and after a rollback the newest does.
pub fn choose<'a>(
    all: &'a [Generation],
    current: Option<u64>,
    running: &str,
    staged: Option<&str>,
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
                .with_hint("list generations with `belay generations`")
            });
    }
    let profile = all
        .iter()
        .find(|generation| Some(generation.number) == current)
        .ok_or_else(|| Error::refused("the system profile points at no generation"))?;
    let staged_behind_profile = staged.is_some_and(|staged| staged != profile.system);
    if staged_behind_profile || !all.iter().any(|generation| generation.system == running) {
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
    let Ok(ts) = jiff::Timestamp::try_from(time) else {
        return "an unknown time".into();
    };
    ts.to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use belay_protocol::exit;

    use super::*;

    fn generations(systems: &[(u64, &str)]) -> Vec<Generation> {
        systems
            .iter()
            .map(|(number, system)| Generation {
                number: *number,
                system: system.to_string(),
                made: UNIX_EPOCH,
                nixos_version: Some("26.11".into()),
                kernel: Some("6.12.1".into()),
                has_engine: true,
            })
            .collect()
    }

    fn chosen(systems: &[(u64, &str)], current: u64, running: &str) -> u64 {
        let all = generations(systems);
        choose(&all, Some(current), running, None, None)
            .unwrap()
            .number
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
    fn a_staged_system_goes_back_to_the_old_one_the_profile_holds_again() {
        // `c` runs, staged, and belay made `a` the newest generation to keep it in the boot menu.
        let all = generations(&[(1, "a"), (2, "c"), (3, "a")]);
        let target = choose(&all, Some(3), "c", Some("c"), None).unwrap();
        assert_eq!(target.number, 3);
        // Kept for the next boot only, so `a` still runs.
        let target = choose(&all, Some(3), "a", Some("c"), None).unwrap();
        assert_eq!(target.number, 3);
        // As usual the profile holds the staged system.
        let target = choose(&all, Some(2), "c", Some("c"), None).unwrap();
        assert_eq!(target.number, 1);
    }

    #[test]
    fn a_profile_that_was_moved_back_looks_further_back_only() {
        assert_eq!(chosen(&[(1, "a"), (2, "b"), (3, "c")], 2, "b"), 1);
    }

    #[test]
    fn a_named_generation() {
        let all = generations(&[(1, "a"), (2, "b"), (3, "c")]);
        assert_eq!(choose(&all, Some(3), "c", None, Some(1)).unwrap().number, 1);
        let error = choose(&all, Some(3), "c", None, Some(9)).unwrap_err();
        assert_eq!(error.exit, exit::USAGE);
        assert!(error.to_string().contains("1, 2, 3"), "{error}");
        assert!(error.hint.as_deref().unwrap().contains("belay generations"));
    }

    #[test]
    fn nothing_to_go_back_to() {
        let all = generations(&[(4, "a"), (5, "a")]);
        let error = choose(&all, Some(5), "a", None, None).unwrap_err();
        assert_eq!(error.exit, exit::REFUSED);
        assert!(choose(&all, None, "a", None, None).is_err());
    }

    #[test]
    fn a_system_is_named_by_its_newest_generation() {
        let profile = Profile::with(generations(&[(1, "a"), (2, "b"), (3, "a")]), 3);
        assert_eq!(profile.name("a"), "generation 3 (NixOS 26.11)");
        assert_eq!(profile.name("/tested"), "/tested");
        assert_eq!(profile.before("a", None), Some(2));
    }

    #[test]
    fn link_names() {
        assert_eq!(number("system-12-link"), Some(12));
        assert_eq!(number("system"), None);
        assert_eq!(number("system-profiles"), None);
    }

    #[test]
    fn renders_generations_table_newest_first_with_markers() {
        let all = generations(&[
            (1, "/nix/store/11111111aaaaaaaaaaaaaaaa-nixos"),
            (2, "/nix/store/22222222bbbbbbbbbbbbbbbb-nixos"),
        ]);
        let ctx = HostContext {
            running: Some("/nix/store/22222222bbbbbbbbbbbbbbbb-nixos".into()),
            booted: Some("/nix/store/11111111aaaaaaaaaaaaaaaa-nixos".into()),
            next_boot: Some("/nix/store/22222222bbbbbbbbbbbbbbbb-nixos".into()),
        };
        let now = UNIX_EPOCH + Duration::from_secs(3600);
        let plain = render_table(&all, Some(2), &ctx, now, Palette::plain());
        let lines: Vec<&str> = plain.lines().collect();
        assert!(lines[0].starts_with("gen"), "{plain}");
        assert!(
            lines[1].starts_with("2") && lines[1].contains("running"),
            "{plain}"
        );
        assert!(
            lines[2].starts_with("1") && lines[2].contains("booted"),
            "{plain}"
        );
        assert!(!plain.contains('\x1b'));

        let json: serde_json::Value =
            serde_json::from_str(&render_json(&all, Some(2), &ctx)).unwrap();
        assert_eq!(json["type"], "generations");
        assert_eq!(json["generations"][0]["number"], 2);
        assert_eq!(json["generations"][0]["running"], true);
    }
}
