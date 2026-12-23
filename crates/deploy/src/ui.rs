//! Unified terminal design system: semantic colors, ANSI-aware tables, single-line live status on
//! TTY stderr, human durations/ages, and typo suggestions.
//!
//! Styling follows `--color`, `NO_COLOR`, `CLICOLOR_FORCE`, `TERM=dumb`, and per-stream TTY
//! detection. When styling is off (piped output, scripts, tests, `--color=never`), every function
//! emits plain text with zero escape sequences.

use std::io::{IsTerminal, Write};
use std::time::{Duration, SystemTime};

/// When to emit ANSI styling (`--color`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorMode {
    #[default]
    Auto,
    Always,
    Never,
}

impl ColorMode {
    pub fn parse(text: &str) -> Option<ColorMode> {
        match text {
            "auto" => Some(ColorMode::Auto),
            "always" => Some(ColorMode::Always),
            "never" => Some(ColorMode::Never),
            _ => None,
        }
    }
}

/// Whether styling is enabled for a given output stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Palette {
    pub styled: bool,
}

impl Palette {
    #[cfg(test)]
    pub const fn plain() -> Palette {
        Palette { styled: false }
    }

    #[cfg(test)]
    pub const fn styled() -> Palette {
        Palette { styled: true }
    }

    pub fn stdout(mode: ColorMode) -> Palette {
        Palette {
            styled: should_style(mode, std::io::stdout().is_terminal()),
        }
    }

    pub fn stderr(mode: ColorMode) -> Palette {
        Palette {
            styled: should_style(mode, std::io::stderr().is_terminal()),
        }
    }

    fn paint(self, code: &str, text: &str) -> String {
        if self.styled && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub fn bold(self, text: &str) -> String {
        self.paint("1", text)
    }

    pub fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }

    pub fn ok(self, text: &str) -> String {
        self.paint("32", text)
    }

    pub fn ok_bold(self, text: &str) -> String {
        self.paint("1;32", text)
    }

    pub fn warn(self, text: &str) -> String {
        self.paint("33", text)
    }

    pub fn warn_bold(self, text: &str) -> String {
        self.paint("1;33", text)
    }

    pub fn err(self, text: &str) -> String {
        self.paint("31", text)
    }

    pub fn err_bold(self, text: &str) -> String {
        self.paint("1;31", text)
    }

    pub fn info(self, text: &str) -> String {
        self.paint("36", text)
    }

    pub fn accent(self, text: &str) -> String {
        self.paint("1;36", text)
    }

    pub fn check_mark(self) -> String {
        if self.styled {
            self.ok_bold("✓")
        } else {
            "ok".to_string()
        }
    }

    pub fn cross_mark(self) -> String {
        if self.styled {
            self.err_bold("✗")
        } else {
            "fail".to_string()
        }
    }

    pub fn warn_mark(self) -> String {
        if self.styled {
            self.warn_bold("▲")
        } else {
            "warn".to_string()
        }
    }

    pub fn active_mark(self) -> String {
        if self.styled {
            self.info("●")
        } else {
            "...".to_string()
        }
    }

    pub fn step_heading(self, title: &str) -> String {
        if self.styled {
            format!("{} {}", self.accent("▸"), self.bold(title))
        } else {
            format!("belay: {title}")
        }
    }

    pub fn wave_banner(self, wave: i64, hosts: &[&str]) -> String {
        let count = hosts.len();
        let noun = if count == 1 { "host" } else { "hosts" };
        let list = hosts.join(", ");
        if self.styled {
            format!(
                "\n{} {} {}",
                self.dim("──"),
                self.accent(&format!("Wave {wave}")),
                self.dim(&format!("· {count} {noun} ({list}) ──"))
            )
        } else {
            format!("belay: wave {wave} ({count} {noun}: {list})")
        }
    }

    pub fn command_hint(self, label: &str, command: &str) -> String {
        if self.styled {
            format!("{} {}", self.dim(label), self.accent(command))
        } else {
            format!("{label} {command}")
        }
    }
}

fn should_style(mode: ColorMode, is_tty: bool) -> bool {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let force_color = std::env::var_os("CLICOLOR_FORCE").is_some_and(|v| !v.is_empty() && v != "0");
    let dumb = std::env::var_os("TERM").is_some_and(|v| v == "dumb");
    resolve_color(mode, is_tty, no_color, force_color, dumb)
}

fn resolve_color(
    mode: ColorMode,
    is_tty: bool,
    no_color: bool,
    force_color: bool,
    dumb: bool,
) -> bool {
    match mode {
        ColorMode::Always => true,
        ColorMode::Never => false,
        ColorMode::Auto => {
            if force_color {
                true
            } else if no_color || dumb {
                false
            } else {
                is_tty
            }
        }
    }
}

/// Number of visible characters in `text`, skipping ANSI CSI escape sequences (`\x1b[...m`).
pub fn visible_len(text: &str) -> usize {
    let mut len = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else {
            len += 1;
        }
    }
    len
}

/// Renders left-aligned columns two spaces apart. Plain mode matches the original plain table
/// layout byte-for-byte; styled mode adds a bold dimmed header and a subtle horizontal divider.
pub fn table(palette: Palette, header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|title| visible_len(title)).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(visible_len(cell));
        }
    }
    let mut text = String::new();
    let header_cells: Vec<String> = header
        .iter()
        .map(|title| {
            if palette.styled {
                palette.bold(title)
            } else {
                (*title).to_string()
            }
        })
        .collect();
    push_row(&mut text, &header_cells, &widths);
    if palette.styled {
        let total: usize = widths.iter().sum::<usize>() + widths.len().saturating_sub(1) * 2;
        text.push_str(&palette.dim(&"─".repeat(total)));
        text.push('\n');
    }
    for row in rows {
        push_row(&mut text, row, &widths);
    }
    text
}

fn push_row(out: &mut String, row: &[String], widths: &[usize]) {
    let last = row.len().min(widths.len()).saturating_sub(1);
    for (index, (cell, width)) in row.iter().zip(widths).enumerate() {
        out.push_str(cell);
        if index < last {
            let pad = width.saturating_sub(visible_len(cell)) + 2;
            out.extend(std::iter::repeat_n(' ', pad));
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('\n');
}

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Transient single-line status indicator on TTY stderr; automatically clears on drop or before
/// permanent output, and is a no-op when stderr is not a terminal.
pub struct LiveLine {
    active: bool,
    palette: Palette,
    frame: usize,
    shown: bool,
}

impl LiveLine {
    pub fn new(color: ColorMode) -> LiveLine {
        let is_tty = std::io::stderr().is_terminal();
        let dumb = std::env::var_os("TERM").is_some_and(|v| v == "dumb");
        let active = is_tty && !dumb;
        LiveLine {
            active,
            palette: Palette::stderr(color),
            frame: 0,
            shown: false,
        }
    }

    pub fn update(&mut self, text: &str) {
        if !self.active {
            return;
        }
        let spinner = SPINNER[self.frame % SPINNER.len()];
        self.frame = self.frame.wrapping_add(1);
        let max_cols = terminal_width().saturating_sub(4).max(20);
        let clipped = truncate_plain(text, max_cols);
        let line = if self.palette.styled {
            format!("\r\x1b[2K{} {}", self.palette.info(spinner), clipped)
        } else {
            format!("\r\x1b[2K{spinner} {clipped}")
        };
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(line.as_bytes());
        let _ = stderr.flush();
        self.shown = true;
    }

    pub fn clear(&mut self) {
        if self.active && self.shown {
            let mut stderr = std::io::stderr().lock();
            let _ = stderr.write_all(b"\r\x1b[2K");
            let _ = stderr.flush();
            self.shown = false;
        }
    }
}

impl Drop for LiveLine {
    fn drop(&mut self) {
        self.clear();
    }
}

fn truncate_plain(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i + 1 >= max_chars && text.chars().count() > max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Terminal width in columns from stderr, defaulting to 80.
pub fn terminal_width() -> usize {
    // SAFETY: TIOCGWINSZ fills `winsize` for a valid fd.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
            usize::from(ws.ws_col)
        } else {
            80
        }
    }
}

/// Formats an elapsed duration cleanly: `450ms`, `3.2s`, `42s`, `2m 14s`, `1h 05m`.
pub fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs == 0 {
        let ms = duration.as_millis();
        if ms < 100 {
            return format!("{ms}ms");
        }
        return format!("{:.1}s", duration.as_secs_f64());
    }
    if secs < 10 {
        return format!("{:.1}s", duration.as_secs_f64());
    }
    if secs < 60 {
        return format!("{secs}s");
    }
    if secs < 3_600 {
        return format!("{}m {:02}s", secs / 60, secs % 60);
    }
    format!("{}h {:02}m", secs / 3_600, (secs % 3_600) / 60)
}

/// Human-friendly relative age of `then` compared to `now`: `just now`, `5m ago`, `3h ago`, `4d ago`.
pub fn relative_age(then: SystemTime, now: SystemTime) -> String {
    let Ok(elapsed) = now.duration_since(then) else {
        return "in the future".to_string();
    };
    let secs = elapsed.as_secs();
    if secs < 45 {
        "just now".to_string()
    } else if secs < 3_600 {
        format!("{}m ago", secs.div_ceil(60).max(1))
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3_600)
    } else if secs < 86_400 * 30 {
        format!("{}d ago", secs / 86_400)
    } else if secs < 86_400 * 365 {
        format!("{}mo ago", secs / (86_400 * 30))
    } else {
        format!("{}y ago", secs / (86_400 * 365))
    }
}

/// Suggests the closest candidate to `input` using optimal string alignment distance, if close
/// enough to be a likely typo.
pub fn suggest<'a>(input: &str, candidates: &[&'a str]) -> Option<&'a str> {
    if input.is_empty() {
        return None;
    }
    let max_distance = match input.chars().count() {
        0..=3 => 1,
        4..=7 => 2,
        _ => 3,
    };
    let input_lower = input.to_ascii_lowercase();
    let mut best: Option<(&'a str, usize)> = None;
    for &candidate in candidates {
        let distance = edit_distance(&input_lower, &candidate.to_ascii_lowercase());
        if distance <= max_distance {
            match best {
                Some((_, prev)) if distance >= prev => {}
                _ => best = Some((candidate, distance)),
            }
        }
    }
    best.map(|(candidate, _)| candidate)
}

/// Optimal string alignment (restricted Damerau-Levenshtein) distance.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (m, n) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for (i, row) in dp.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in dp[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(dp[i - 2][j - 2] + 1);
            }
            dp[i][j] = best;
        }
    }
    dp[m][n]
}

#[cfg(test)]
mod tests;
