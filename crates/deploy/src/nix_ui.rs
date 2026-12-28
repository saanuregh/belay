//! In-process Nix UX powered by `rom` (live build dependency graphs) and `dix` (structured
//! closure package diffs and size deltas). Both crates are compiled directly into `belay`, so
//! users need no external `rom` or `dix` binaries installed.

mod tails;

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dix::{DiffReport, DiffStatus, RenderOptions, Size, Store};
use rom::cache::BuildReportCache;
use rom::display::format_log;
use rom::terminal::LiveTerminal;
use rom::{
    DisplayFormat, EngineConfig, FilesystemResolver, LogPrefixStyle, Output, RenderConfig,
    StreamEngine, Theme,
};

use tails::Tails;
pub use tails::store_name;

use crate::build::Toplevel;
use crate::child::{self, Limits};
use crate::error::{Error, Result};
use crate::interrupt;
use crate::reach::Reached;
use crate::ui::notice;
use crate::ui::progress::PauseGuard;
use crate::ui::{self, ColorMode, Palette};

/// How often the live build graph refreshes even without new Nix events, so build timers tick.
const TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Whether stderr can host `rom`'s live build graph.
pub fn use_live_monitor(color: ColorMode) -> bool {
    if color == ColorMode::Never || !rom::terminal::is_live() {
        return false;
    }
    !matches!(std::env::var("TERM").ok().as_deref(), Some("dumb" | ""))
}

/// Runs a `nix build` command (already given `--log-format internal-json --verbose`), rendering
/// what it does live on stderr through `rom` while capturing stdout: the builds and downloads that run now,
/// or with `everything` the whole dependency graph and what every builder prints.
pub fn run_monitored_nix(
    mut command: Command,
    color: ColorMode,
    everything: bool,
) -> Result<child::Output> {
    let _pause = PauseGuard::acquire();
    let limits = Limits::default();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| Error::failed("cannot run `nix build`").with_source(source))?;

    let mut child_stdout = child.stdout.take();
    let mut child_stderr = child.stderr.take();
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);

    let (waited, stdout_res) = std::thread::scope(|scope| {
        let waited = scope.spawn(move || child::wait(&mut child, limits));
        let out_handle = scope.spawn(move || -> io::Result<Vec<u8>> {
            let mut buf = Vec::new();
            if let Some(mut out) = child_stdout.take() {
                out.read_to_end(&mut buf)?;
            }
            Ok(buf)
        });

        let err_handle = scope.spawn(move || {
            let Some(mut err) = child_stderr.take() else {
                return;
            };
            let mut chunk = [0u8; 4096];
            loop {
                match err.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(chunk[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });

        drive_rom_loop(rx, Palette::stderr(color).styled, everything);

        let out = child::joined(out_handle);
        let _ = err_handle.join();
        (child::joined(waited), out)
    });

    let (status, _) = waited
        .map_err(|source| Error::failed("waiting for `nix build` failed").with_source(source))?;
    interrupt::check()?;
    let stdout_bytes = stdout_res
        .map_err(|source| Error::failed("reading `nix build` output failed").with_source(source))?;

    Ok(child::Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::new(),
    })
}

/// A tree cut to a few rows hides what runs, so the calm view is `rom`'s flat one.
fn render_config(ansi: bool, everything: bool) -> RenderConfig {
    let theme = Theme::default();
    RenderConfig {
        ansi,
        format: if everything {
            DisplayFormat::Tree
        } else {
            DisplayFormat::Plain
        },
        theme: Theme {
            planned: theme.muted,
            ..theme
        },
        ..RenderConfig::default()
    }
}

fn drive_rom_loop(rx: mpsc::Receiver<Vec<u8>>, ansi: bool, everything: bool) {
    let mut tails = Tails::default();
    let mut engine = StreamEngine::new(EngineConfig {
        // The calm view finds a failed builder's lines by its whole name.
        log_prefix_style: if everything {
            LogPrefixStyle::Short
        } else {
            LogPrefixStyle::Full
        },
        ..EngineConfig::default()
    });
    engine
        .engine_mut()
        .set_resolver(FilesystemResolver::with_store("/nix/store"));
    if let Some(usage) = rom::usage::CpuUsage::detect() {
        engine.engine_mut().set_usage(usage);
    }
    let history = BuildReportCache::default_cache_path()
        .ok()
        .map(BuildReportCache::new);
    if let Some(cache) = &history {
        engine.engine_mut().load_history(cache);
    }
    let render_cfg = render_config(ansi, everything);
    let mut term = LiveTerminal::new(io::stderr());
    let interval = term.frame_interval();
    let mut last_render = Instant::now();
    let mut dirty = false;

    loop {
        match rx.recv_timeout(interval) {
            Ok(chunk) => {
                let now = rom::state::current_time();
                match engine.push_at(&chunk, now) {
                    Ok(processed) => {
                        dirty |= processed.changed || !processed.output.is_empty();
                        emit_outputs(
                            &mut term,
                            processed.output,
                            &render_cfg,
                            everything,
                            &mut tails,
                        );
                    }
                    Err(_) => {
                        let _ = term.write_passthrough(&chunk);
                        dirty = true;
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let now = rom::state::current_time();
        dirty |= engine.engine_mut().poll_lookups(now);
        dirty |= engine.engine_mut().sample_usage(now);
        let elapsed = last_render.elapsed();
        if (dirty && elapsed >= interval) || elapsed >= TICK_INTERVAL {
            let _ = term.render(engine.engine().state(), &render_cfg, now, false);
            last_render = Instant::now();
            dirty = false;
        }
    }

    let now = rom::state::current_time();
    if let Ok(processed) = engine.finish_at(now) {
        emit_outputs(
            &mut term,
            processed.output,
            &render_cfg,
            everything,
            &mut tails,
        );
    }
    if term.is_retired() {
        let _ = term.append_final(engine.engine().state(), &render_cfg, now);
    } else {
        let _ = term.render(engine.engine().state(), &render_cfg, now, true);
        let _ = term.finish();
    }
    if let Some(cache) = &history {
        let _ = engine.engine().save_history(cache);
    }
}

fn emit_outputs(
    term: &mut LiveTerminal<io::Stderr>,
    outputs: Vec<Output>,
    render_cfg: &RenderConfig,
    everything: bool,
    tails: &mut Tails,
) {
    for item in outputs {
        match item {
            Output::Passthrough(bytes) => {
                let _ = term.write_passthrough(&bytes);
            }
            // What a builder prints comes with its name; Nix's own errors and warnings have none.
            Output::Log(line) if !everything && !line.prefix.is_empty() => {
                tails.keep(line.prefix.trim_end_matches("> "), &line.plain);
            }
            Output::Log(line) => {
                let missing = tails.missing_from(&line.plain).unwrap_or_default();
                let mut text = format_log(&line, render_cfg);
                text.push('\n');
                text.push_str(&missing);
                let _ = term.write_passthrough(text.as_bytes());
            }
        }
    }
}

/// Structured summary and rendered text of a `dix` closure diff.
#[derive(Debug, Clone)]
pub struct DiffSummary {
    pub rendered: String,
    pub hidden: usize,
    pub has_changes: bool,
    pub added: usize,
    pub removed: usize,
    pub upgraded: usize,
    pub downgraded: usize,
    pub changed: usize,
    pub size_old: Size,
    pub size_new: Size,
}

impl DiffSummary {
    /// Compact one-line summary of package counts and closure size delta.
    pub fn badge(&self, palette: Palette) -> String {
        let mut parts = Vec::new();
        if self.added > 0 {
            parts.push(palette.ok(&format!("+{}", self.added)));
        }
        if self.upgraded > 0 {
            parts.push(palette.info(&format!("↑{}", self.upgraded)));
        }
        if self.downgraded > 0 {
            parts.push(palette.warn(&format!("↓{}", self.downgraded)));
        }
        if self.changed > 0 {
            parts.push(palette.dim(&format!("~{}", self.changed)));
        }
        if self.removed > 0 {
            parts.push(palette.err(&format!("-{}", self.removed)));
        }
        let delta = self.size_new.bytes() - self.size_old.bytes();
        let size_text = format_size_delta(delta);
        if parts.is_empty() && !self.has_changes {
            return palette.dim("no package changes");
        }
        if parts.is_empty() {
            return palette.dim(&format!("closure delta {size_text}"));
        }
        format!(
            "{} {}",
            parts.join(" "),
            palette.dim(&format!("({size_text})"))
        )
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
    let rendered = if palette.styled {
        raw
    } else {
        console::strip_ansi_codes(&raw).into_owned()
    };
    DiffSummary {
        rendered,
        hidden,
        has_changes: report.has_changes(),
        added,
        removed,
        upgraded,
        downgraded,
        changed,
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
            ui::print_out(&summary.rendered);
            if summary.hidden > 0 {
                let note = format!(
                    "({} minor size/count changes hidden; pass `-v` to show all)",
                    summary.hidden
                );
                ui::println_out(&palette.dim(&note));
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
                ui::println_out(&format!(
                    "\n{} {}  {}",
                    palette.info("▸"),
                    palette.bold(&host.host.name),
                    summary.badge(palette)
                ));
                ui::print_out(&summary.rendered);
                if summary.hidden > 0 {
                    ui::println_out(&palette.dim(&format!(
                        "({} minor size/count changes hidden; pass `-v` to show all)",
                        summary.hidden
                    )));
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
    use super::*;

    #[test]
    fn size_delta_formats_zero_positive_and_negative() {
        assert_eq!(format_size_delta(0), "±0 B");
        assert!(format_size_delta(2 * 1024 * 1024).starts_with('+'));
        assert!(format_size_delta(-512 * 1024).starts_with('-'));
    }

    #[test]
    fn diff_summary_badge_renders_counts_and_no_changes() {
        let empty = DiffSummary {
            rendered: String::new(),
            hidden: 0,
            has_changes: false,
            added: 0,
            removed: 0,
            upgraded: 0,
            downgraded: 0,
            changed: 0,
            size_old: Size::from_bytes(100),
            size_new: Size::from_bytes(100),
        };
        assert_eq!(empty.badge(Palette::plain()), "no package changes");

        let busy = DiffSummary {
            rendered: String::new(),
            hidden: 1,
            has_changes: true,
            added: 2,
            removed: 1,
            upgraded: 5,
            downgraded: 1,
            changed: 3,
            size_old: Size::from_bytes(1_000_000),
            size_new: Size::from_bytes(2_000_000),
        };
        let badge = busy.badge(Palette::plain());
        assert!(badge.contains("+2"), "{badge}");
        assert!(badge.contains("↑5"), "{badge}");
        assert!(badge.contains("↓1"), "{badge}");
        assert!(badge.contains("~3"), "{badge}");
        assert!(badge.contains("-1"), "{badge}");
        assert!(badge.contains("(+"), "{badge}");
    }
}
