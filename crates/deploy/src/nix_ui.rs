//! In-process Nix UX powered by `rom` (live build dependency graphs) and `dix` (structured
//! closure package diffs and size deltas). Both crates are compiled directly into `belay`, so
//! users need no external `rom` or `dix` binaries installed.

mod packages;
mod tails;

use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rom::cache::BuildReportCache;
use rom::display::format_log;
use rom::state::State;
use rom::terminal::LiveTerminal;
use rom::{
    DisplayFormat, EngineConfig, FilesystemResolver, LogLine, LogPrefixStyle, Output, RenderConfig,
    StreamEngine, Theme,
};

pub use packages::{print_local_diff, print_plan_diffs};
use tails::Tails;
pub use tails::store_name;

use crate::child::{self, Limits};
use crate::error::{Error, Result};
use crate::interrupt;
use crate::ui::notice::{Notice, notice_line};
use crate::ui::progress::{self, PauseGuard, Step};
use crate::ui::{ColorMode, Palette, errln, plain_text};

/// How often the live build graph refreshes even without new Nix events, so build timers tick.
const TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Whether stderr can host `rom`'s live build graph.
pub fn use_live_monitor(color: ColorMode) -> bool {
    if color == ColorMode::Never || !rom::terminal::is_live() {
        return false;
    }
    !matches!(std::env::var("TERM").ok().as_deref(), Some("dumb" | ""))
}

/// What a build shows while it runs.
#[derive(Debug, Clone, Copy)]
pub enum View<'a> {
    /// The builds and downloads that run now.
    Running,
    /// The same for the configuration of this name, with a row for its evaluation before them. Nothing of
    /// it stays on the screen, because the caller says how the build ended.
    System(&'a str),
    /// The whole dependency graph, and what every builder prints.
    Everything,
}

/// What a build did.
#[derive(Debug, Clone, Copy, Default)]
pub struct Work {
    built: usize,
    downloaded: usize,
}

impl Work {
    /// ` · 31 built, 212 downloaded`; empty when everything was there.
    pub fn words(self) -> String {
        let parts: Vec<String> = [(self.built, "built"), (self.downloaded, "downloaded")]
            .iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, what)| format!("{count} {what}"))
            .collect();
        if parts.is_empty() {
            return String::new();
        }
        format!(" · {}", parts.join(", "))
    }
}

/// Runs a `nix build` command (already given `--log-format internal-json --verbose`), rendering
/// what it does live on stderr through `rom` while capturing stdout.
pub fn run_monitored_nix(
    mut command: Command,
    color: ColorMode,
    view: View,
) -> Result<(child::Output, Work)> {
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

    let (waited, stdout_res, work) = std::thread::scope(|scope| {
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

        let work = drive_rom_loop(rx, Palette::stderr(color), view);

        let out = child::joined(out_handle);
        let _ = err_handle.join();
        (child::joined(waited), out, work)
    });

    let (status, _) = waited
        .map_err(|source| Error::failed("waiting for `nix build` failed").with_source(source))?;
    interrupt::check()?;
    let stdout_bytes = stdout_res
        .map_err(|source| Error::failed("reading `nix build` output failed").with_source(source))?;

    let output = child::Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::new(),
    };
    Ok((output, work))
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

/// Where the lines of a build go: above `rom`'s graph, or, before there is one, above the row of the
/// evaluation.
struct Lines {
    term: LiveTerminal<io::Stderr>,
    evaluating: Option<Step>,
}

impl Lines {
    fn print(&mut self, bytes: &[u8]) {
        if self.evaluating.is_some() {
            let text = String::from_utf8_lossy(bytes);
            errln!("{}", text.trim_end_matches('\n'));
        } else {
            let _ = self.term.write_passthrough(bytes);
        }
    }
}

fn work(state: &State) -> Work {
    Work {
        // Once the build is through, each derivation that it looked at is built.
        built: state.total_builds(),
        downloaded: state.summary().completed_downloads.len(),
    }
}

/// Whether there is something to draw a graph of.
fn has_begun(state: &State) -> bool {
    let downloads = state.summary();
    state.total_builds() > 0
        || !downloads.running_downloads.is_empty()
        || !downloads.completed_downloads.is_empty()
}

fn engine_config(everything: bool) -> EngineConfig {
    let config = EngineConfig::default();
    if everything {
        return EngineConfig {
            log_prefix_style: LogPrefixStyle::Short,
            ..config
        };
    }
    EngineConfig {
        // The calm view finds a failed builder's lines by its whole name.
        log_prefix_style: LogPrefixStyle::Full,
        // `rom` does not export the type of the levels, so its value is read.
        verbosity: serde_json::from_str(NOTICES).unwrap_or(config.verbosity),
        ..config
    }
}

fn drive_rom_loop(rx: mpsc::Receiver<Vec<u8>>, palette: Palette, view: View) -> Work {
    let everything = matches!(view, View::Everything);
    let mut tails = Tails::default();
    let mut engine = StreamEngine::new(engine_config(everything));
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
    let render_cfg = render_config(palette.styled, everything);
    let mut lines = Lines {
        term: LiveTerminal::new(io::stderr()),
        evaluating: match view {
            View::System(host) if progress::allowed() => {
                Some(Step::start(format!("evaluating {host}")))
            }
            _ => None,
        },
    };
    let interval = lines.term.frame_interval();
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
                            &mut lines,
                            processed.output,
                            &render_cfg,
                            view,
                            &mut tails,
                            palette,
                        );
                    }
                    Err(_) => {
                        lines.print(&chunk);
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
        if lines.evaluating.is_some() {
            if !has_begun(engine.engine().state()) {
                continue;
            }
            // Its row goes before the graph comes.
            lines.evaluating = None;
        }
        let elapsed = last_render.elapsed();
        if (dirty && elapsed >= interval) || elapsed >= TICK_INTERVAL {
            let _ = lines
                .term
                .render(engine.engine().state(), &render_cfg, now, false);
            last_render = Instant::now();
            dirty = false;
        }
    }

    let now = rom::state::current_time();
    if let Ok(processed) = engine.finish_at(now) {
        emit_outputs(
            &mut lines,
            processed.output,
            &render_cfg,
            view,
            &mut tails,
            palette,
        );
    }
    let mut term = lines.term;
    drop(lines.evaluating);
    if matches!(view, View::System(_)) {
        let _ = term.retire();
    } else if term.is_retired() {
        let _ = term.append_final(engine.engine().state(), &render_cfg, now);
    } else {
        let _ = term.render(engine.engine().state(), &render_cfg, now, true);
        let _ = term.finish();
    }
    if let Some(cache) = &history {
        let _ = engine.engine().save_history(cache);
    }
    work(engine.engine().state())
}

fn emit_outputs(
    lines: &mut Lines,
    outputs: Vec<Output>,
    render_cfg: &RenderConfig,
    view: View,
    tails: &mut Tails,
    palette: Palette,
) {
    let everything = matches!(view, View::Everything);
    for item in outputs {
        match item {
            Output::Passthrough(bytes) => lines.print(&bytes),
            // What a builder prints comes with its name; Nix's own errors and warnings have none.
            Output::Log(line) if !everything && !line.prefix.is_empty() => {
                tails.keep(line.prefix.trim_end_matches("> "), &line.plain);
            }
            Output::Log(line) => {
                let warning = matches!(view, View::System(_))
                    .then(|| warning(&line))
                    .flatten();
                if let Some(warning) = warning {
                    let line = notice_line(palette, Notice::Warning, None, &warning);
                    lines.print(format!("{line}\n").as_bytes());
                    continue;
                }
                let missing = tails.missing_from(&line.plain).unwrap_or_default();
                let mut text = format_log(&line, render_cfg);
                text.push('\n');
                text.push_str(&missing);
                lines.print(text.as_bytes());
            }
        }
    }
}

/// The text of a warning of Nix, or of the configuration that it evaluates.
fn warning(line: &LogLine) -> Option<String> {
    // Nix colours the word, and `plain` lacks it.
    let text = plain_text(&line.styled);
    ["warning: ", "evaluation warning: "]
        .iter()
        .any(|word| text.starts_with(word))
        .then_some(text)
}

/// The level of the messages that are shown. Nix names all that it will build and fetch at the level above.
const NOTICES: &str = "2";

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The lines that a message of Nix makes.
    fn lines(message: &serde_json::Value, everything: bool) -> Vec<LogLine> {
        let mut engine = StreamEngine::new(engine_config(everything));
        let processed = engine
            .push_at(format!("@nix {message}\n").as_bytes(), 0.0)
            .unwrap();
        let line = |output| match output {
            Output::Log(line) => Some(line),
            Output::Passthrough(_) => None,
        };
        processed.output.into_iter().filter_map(line).collect()
    }

    #[test]
    fn a_calm_build_does_not_list_what_it_will_build() {
        let said = |level, text, everything| {
            let message = json!({"action": "msg", "level": level, "msg": text});
            !lines(&message, everything).is_empty()
        };
        let list = "these 300 derivations will be built:";
        assert!(!said(3, list, false));
        assert!(said(3, list, true));
        assert!(said(1, "warning: Git tree is dirty", false));
        assert!(said(0, "error: no such option", false));
    }

    #[test]
    fn a_warning_of_the_configuration_is_one_too() {
        let of = |message| warning(&lines(&message, false)[0]);
        assert_eq!(
            of(json!({"action": "msg", "level": 1,
                "msg": "\u{1b}[35;1mwarning:\u{1b}[0m Git tree is dirty"})),
            Some("warning: Git tree is dirty".to_string())
        );
        assert_eq!(
            of(
                json!({"action": "msg", "level": 1, "column": 0, "file": "«none»:0", "line": 0,
                "msg": "\u{1b}[35;1mevaluation warning:\u{1b}[0m a has been renamed",
                "raw_msg": "a has been renamed"})
            ),
            Some("evaluation warning: a has been renamed".to_string())
        );
        assert_eq!(
            of(json!({"action": "msg", "level": 0, "msg": "error: warning: x"})),
            None
        );
    }
}
