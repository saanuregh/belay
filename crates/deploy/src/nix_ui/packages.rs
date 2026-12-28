//! Which packages differ between two systems, listed by `dix`.

use std::collections::BTreeMap;
use std::path::Path;

use dix::{DiffReport, DiffStatus, RenderOptions, Size, Store};
use itertools::Itertools;

use crate::build::Toplevel;
use crate::reach::Reached;
use crate::ui::notice;
use crate::ui::{self, Palette};

/// A `dix` closure diff: its list of packages, and what the diff amounts to.
#[derive(Debug, Clone)]
pub struct DiffSummary {
    /// On a terminal without the lines that `dix` ends it with, which [`DiffSummary::words`] stands for.
    pub list: String,
    pub hidden: usize,
    pub has_changes: bool,
    pub added: usize,
    pub removed: usize,
    pub upgraded: usize,
    pub downgraded: usize,
    pub changed: usize,
    /// Store paths that only one of the two systems has.
    pub paths: usize,
    pub size_old: Size,
    pub size_new: Size,
}

impl DiffSummary {
    fn size_delta(&self) -> String {
        format_size_delta(self.size_new.bytes() - self.size_old.bytes())
    }

    /// `2 upgraded, 1 added; 27.2 GiB (+118 MiB)`, for a terminal.
    pub fn words(&self) -> String {
        let counts = [
            (self.upgraded, "upgraded"),
            (self.downgraded, "downgraded"),
            // Those that are not hidden.
            (self.changed.saturating_sub(self.hidden), "changed"),
            (self.added, "added"),
            (self.removed, "removed"),
        ]
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .join(", ");
        let delta = self.size_delta();
        if !counts.is_empty() {
            return format!("{counts}; {} ({delta})", self.size_new);
        }
        match (self.hidden, self.paths) {
            (0, 0) => "no package changes".to_string(),
            (0, paths) => {
                let paths = ui::counted(paths, "store path");
                format!("no package changes; {paths} differ ({delta})")
            }
            _ => format!("no new versions; {} ({delta})", self.size_new),
        }
    }

    /// The counts and the size in short, for a log.
    fn badge(&self) -> String {
        let parts = [
            (self.added, '+'),
            (self.upgraded, '↑'),
            (self.downgraded, '↓'),
            (self.changed, '~'),
            (self.removed, '-'),
        ]
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, sign)| format!("{sign}{count}"))
        .join(" ");
        let delta = self.size_delta();
        match (parts.is_empty(), self.has_changes) {
            (true, false) => "no package changes".to_string(),
            (true, true) => format!("closure delta {delta}"),
            (false, _) => format!("{parts} ({delta})"),
        }
    }

    /// What to say about the changes that are not listed.
    fn hidden_note(&self, palette: Palette) -> Option<String> {
        (self.hidden > 0).then(|| {
            if palette.styled {
                let changes = ui::counted(self.hidden, "small change");
                palette.dim(&format!("  {changes} hidden; -v shows them"))
            } else {
                format!(
                    "({} minor size/count changes hidden; pass `-v` to show all)",
                    self.hidden
                )
            }
        })
    }
}

/// Pure formatting of a signed byte delta, e.g. `+8.4 MiB`, `-120 KiB`, `±0 B`.
pub fn format_size_delta(delta_bytes: i64) -> String {
    if delta_bytes == 0 {
        return "±0 B".to_string();
    }
    let sign = if delta_bytes > 0 { "+" } else { "-" };
    let abs = Size::from_bytes(delta_bytes.unsigned_abs());
    format!("{sign}{abs}")
}

/// What `dix` wrote without its last two lines, `PATHS: …` and `SIZE: …`; all of it when they are others.
fn without_totals(text: &str) -> &str {
    let mut rest = text;
    for total in ["SIZE:", "PATHS:"] {
        let lines = rest.trim_end_matches('\n');
        let start = lines.rfind('\n').map_or(0, |end| end + 1);
        if !console::strip_ansi_codes(&lines[start..]).starts_with(total) {
            return text;
        }
        rest = &rest[..start];
    }
    // The blank line above an empty list.
    if rest.trim().is_empty() { "" } else { rest }
}

/// Builds a [`DiffSummary`] from a computed `dix::DiffReport`.
pub fn summarize_report(report: &DiffReport, full: bool, palette: Palette) -> DiffSummary {
    let mut added = 0;
    let mut removed = 0;
    let mut upgraded = 0;
    let mut downgraded = 0;
    let mut changed = 0;
    for diff in &report.diffs {
        match diff.change.as_ref().map(|c| c.status) {
            Some(DiffStatus::Added) => added += 1,
            Some(DiffStatus::Removed) => removed += 1,
            Some(DiffStatus::Upgraded) => upgraded += 1,
            Some(DiffStatus::Downgraded) => downgraded += 1,
            Some(DiffStatus::Changed | DiffStatus::Mixed) | None => changed += 1,
        }
    }
    let mut raw = String::new();
    let options = RenderOptions {
        full,
        ..RenderOptions::default()
    };
    let hidden = dix::write_diff_report(&mut raw, report, options).unwrap_or(0);
    let list = if palette.styled {
        without_totals(&raw).to_string()
    } else {
        console::strip_ansi_codes(&raw).into_owned()
    };
    DiffSummary {
        list,
        hidden,
        has_changes: report.has_changes(),
        added,
        removed,
        upgraded,
        downgraded,
        changed,
        paths: report.path_stats.added.max(report.path_stats.removed),
        size_old: report.size_old,
        size_new: report.size_new,
    }
}

/// Diffs two local Nix store paths using an already-open `dix::Store`.
pub fn diff_paths_with_store(
    store: &Store,
    old: &Path,
    new: &Path,
    full: bool,
    palette: Palette,
) -> std::result::Result<DiffSummary, String> {
    let old_doc = store
        .query_snapshot_document(old)
        .map_err(|err| format!("{err}"))?;
    let new_doc = store
        .query_snapshot_document(new)
        .map_err(|err| format!("{err}"))?;
    let report = dix::diff_store_snapshots(&old_doc.snapshot, &new_doc.snapshot);
    Ok(summarize_report(&report, full, palette))
}

/// Prints a local package diff between `old` and `new`. A diff that fails warns on stderr and
/// never stops a switch or rollback.
pub fn print_local_diff(old: &Path, new: &str, full: bool, palette: Palette) {
    let store = Store::open();
    match diff_paths_with_store(&store, old, Path::new(new), full, palette) {
        Ok(summary) => {
            ui::print_out(&summary.list);
            if palette.styled {
                ui::println_out(&format!("  {}", summary.words()));
            }
            if let Some(note) = summary.hidden_note(palette) {
                ui::println_out(&note);
            }
        }
        Err(err) => notice!(
            Warning,
            None,
            "warning: cannot show the package diff: {err}"
        ),
    }
}

/// Prints per-host package diffs for a multi-host plan or `deploy --ask` preview whenever both the
/// host's running closure and its evaluated target closure exist in the local Nix store.
pub fn print_plan_diffs(
    reached: &[Reached],
    toplevels: &BTreeMap<String, Toplevel>,
    full: bool,
    explicit_diff: bool,
    palette: Palette,
) {
    let mut store: Option<Store> = None;
    for host in reached {
        let Some(toplevel) = toplevels.get(&host.host.name) else {
            continue;
        };
        let Some(running) = host.engine.as_ref().map(|r| r.running.as_str()) else {
            continue;
        };
        if running == toplevel.out {
            continue;
        }
        let old_path = Path::new(running);
        let new_path = Path::new(&toplevel.out);
        if !old_path.exists() || !new_path.exists() {
            if explicit_diff {
                ui::println_out(&palette.dim(&format!(
                    "\n▸ {}: closures not in local store yet (run `belay build {}` first for package diff)",
                    host.host.name, host.host.name
                )));
            }
            continue;
        }
        let handle = store.get_or_insert_with(Store::open);
        match diff_paths_with_store(handle, old_path, new_path, full, palette) {
            Ok(summary) => {
                let amounts_to = if palette.styled {
                    summary.words()
                } else {
                    summary.badge()
                };
                ui::println_out(&format!(
                    "\n{} {}  {amounts_to}",
                    palette.info("▸"),
                    palette.bold(&host.host.name),
                ));
                ui::print_out(&summary.list);
                if let Some(note) = summary.hidden_note(palette) {
                    ui::println_out(&note);
                }
            }
            Err(err) if explicit_diff => {
                notice!(
                    Warning,
                    Some(&host.host.name),
                    "warning: cannot compute package diff: {err}"
                );
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use dix::diff_store_snapshots;

    use super::*;

    #[test]
    fn size_delta_formats_zero_positive_and_negative() {
        assert_eq!(format_size_delta(0), "±0 B");
        assert!(format_size_delta(2 * 1024 * 1024).starts_with('+'));
        assert!(format_size_delta(-512 * 1024).starts_with('-'));
    }

    fn summary() -> DiffSummary {
        DiffSummary {
            list: String::new(),
            hidden: 0,
            has_changes: false,
            added: 0,
            removed: 0,
            upgraded: 0,
            downgraded: 0,
            changed: 0,
            paths: 0,
            size_old: Size::from_bytes(2_097_152),
            size_new: Size::from_bytes(2_097_152),
        }
    }

    #[test]
    fn a_diff_in_words() {
        assert_eq!(summary().words(), "no package changes");
        assert_eq!(summary().badge(), "no package changes");
        let rebuilt = DiffSummary {
            paths: 15,
            size_new: Size::from_bytes(1_048_576),
            ..summary()
        };
        assert_eq!(
            rebuilt.words(),
            "no package changes; 15 store paths differ (-1.00 MiB)"
        );
        let upgrade = DiffSummary {
            has_changes: true,
            hidden: 2,
            added: 2,
            removed: 1,
            upgraded: 5,
            downgraded: 1,
            changed: 3,
            size_new: Size::from_bytes(3_145_728),
            ..summary()
        };
        assert_eq!(
            upgrade.words(),
            "5 upgraded, 1 downgraded, 1 changed, 2 added, 1 removed; 3.00 MiB (+1.00 MiB)"
        );
        assert_eq!(upgrade.badge(), "+2 ↑5 ↓1 ~3 -1 (+1.00 MiB)");
        let small = DiffSummary {
            has_changes: true,
            hidden: 2,
            changed: 2,
            ..summary()
        };
        assert_eq!(small.words(), "no new versions; 2.00 MiB (±0 B)");
    }

    #[test]
    fn a_terminal_gets_words_for_the_totals_and_a_log_the_totals() {
        // An empty diff still has both, so another `dix` that writes them differently fails here.
        let empty = dix::StoreSnapshot {
            closure: Vec::new(),
            selected: Vec::new(),
        };
        let report = diff_store_snapshots(&empty, &empty);
        let log = summarize_report(&report, false, Palette::plain()).list;
        assert!(log.contains("PATHS: 0 -> 0"), "{log}");
        assert!(log.contains("SIZE: "), "{log}");
        assert_eq!(summarize_report(&report, false, Palette::styled()).list, "");
        assert_eq!(
            without_totals("\nCHANGED (1)\n[U.] a  1 -> 2\n\nPATHS: 1 -> 1\nSIZE: 1 -> 1\n"),
            "\nCHANGED (1)\n[U.] a  1 -> 2\n\n"
        );
        let other = "\nCHANGED (1)\n[U.] a  1 -> 2\nTOTAL: 1\n";
        assert_eq!(without_totals(other), other);
    }
}
