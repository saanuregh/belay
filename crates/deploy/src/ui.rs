//! Unified terminal design system powered by `console`, `comfy-table`, `demand`, `clx`, and
//! `calm_io`: semantic colors, Unicode/ANSI-aware tables, adaptive prompt themes, hierarchical
//! live progress, human durations/ages, and typo suggestions.
//!
//! Styling follows `--color`, `NO_COLOR`, `CLICOLOR_FORCE`, `TERM=dumb`, and per-stream TTY
//! detection. When styling is off (piped output, scripts, tests, `--color=never`), every function
//! emits plain text with zero escape sequences.

pub mod progress;

use std::io::IsTerminal;
use std::time::{Duration, SystemTime};

use comfy_table::{Cell, ContentArrangement, Table, presets};
use console::{Style, Term};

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

    fn apply(self, style: Style, text: &str) -> String {
        if self.styled && !text.is_empty() {
            style.force_styling(true).apply_to(text).to_string()
        } else {
            text.to_string()
        }
    }

    pub fn bold(self, text: &str) -> String {
        self.apply(Style::new().bold(), text)
    }

    pub fn dim(self, text: &str) -> String {
        self.apply(Style::new().dim(), text)
    }

    pub fn ok(self, text: &str) -> String {
        self.apply(Style::new().green(), text)
    }

    pub fn ok_bold(self, text: &str) -> String {
        self.apply(Style::new().green().bold(), text)
    }

    pub fn warn(self, text: &str) -> String {
        self.apply(Style::new().yellow(), text)
    }

    pub fn warn_bold(self, text: &str) -> String {
        self.apply(Style::new().yellow().bold(), text)
    }

    pub fn err(self, text: &str) -> String {
        self.apply(Style::new().red(), text)
    }

    pub fn err_bold(self, text: &str) -> String {
        self.apply(Style::new().red().bold(), text)
    }

    pub fn info(self, text: &str) -> String {
        self.apply(Style::new().cyan(), text)
    }

    pub fn accent(self, text: &str) -> String {
        self.apply(Style::new().cyan().bold(), text)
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

/// `eprintln!`, except that it never collides with the live progress and that a closed stderr
/// (`2>&1 | less`, quit) does not end belay in the middle of a trial.
macro_rules! errln {
    ($($arguments:tt)*) => {
        $crate::ui::progress::log_stderr(&format!($($arguments)*))
    };
}
pub(crate) use errln;

/// `text` from a host or a program without escape sequences and control characters, so that it
/// cannot move the cursor and overwrite what belay says about another host.
pub fn plain_text(text: &str) -> String {
    console::strip_ansi_codes(text)
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect()
}

/// Prints `text` to stdout without panicking if the downstream pipe (`head`, `less`, …) closed.
pub fn print_out(text: &str) {
    let _ = calm_io::stdout!("{text}");
}

/// Prints `text` + newline to stdout without panicking on a broken pipe.
pub fn println_out(text: &str) {
    let _ = calm_io::stdoutln!("{text}");
}

/// True Unicode + ANSI-escape display width via `console`.
pub fn visible_len(text: &str) -> usize {
    console::measure_text_width(text)
}

/// Terminal width in columns from stderr, defaulting to 80.
pub fn terminal_width() -> usize {
    Term::stderr()
        .size_checked()
        .map_or(80, |(_, cols)| usize::from(cols).max(40))
}

/// Adaptive `demand::Theme` matching `mise`: unstyled when colors are off, `base16` on light
/// terminals (`COLORFGBG`), and `charm` on dark terminals.
pub fn prompt_theme(palette: Palette) -> demand::Theme {
    let light = std::env::var("COLORFGBG")
        .ok()
        .as_deref()
        .is_some_and(colorfgbg_is_light);
    select_prompt_theme(palette.styled, light)
}

fn select_prompt_theme(styled: bool, light_background: bool) -> demand::Theme {
    if !styled {
        demand::Theme::new()
    } else if light_background {
        demand::Theme::base16()
    } else {
        demand::Theme::charm()
    }
}

fn colorfgbg_is_light(value: &str) -> bool {
    value
        .rsplit(';')
        .next()
        .and_then(|bg| bg.trim().parse::<u8>().ok())
        .is_some_and(|bg| bg == 7 || (10..=15).contains(&bg))
}

/// Renders left-aligned columns. Plain mode matches the exact 2-space-padded plain layout
/// byte-for-byte; styled mode uses `comfy-table` with dynamic terminal-width arrangement, a bold
/// header, and a dimmed horizontal divider rule.
pub fn table(palette: Palette, header: &[&str], rows: &[Vec<String>]) -> String {
    if !palette.styled {
        return plain_table(header, rows);
    }
    styled_table(palette, header, rows)
}

fn plain_table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|title| visible_len(title)).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(visible_len(cell));
        }
    }
    let mut text = String::new();
    let header_cells: Vec<String> = header.iter().map(|title| (*title).to_string()).collect();
    push_plain_row(&mut text, &header_cells, &widths);
    for row in rows {
        push_plain_row(&mut text, row, &widths);
    }
    text
}

fn push_plain_row(out: &mut String, row: &[String], widths: &[usize]) {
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

fn styled_table(palette: Palette, header: &[&str], rows: &[Vec<String>]) -> String {
    let mut table = Table::new();
    table.load_style(presets::NOTHING).enforce_styling();
    if let Some((_, cols)) = Term::stdout().size_checked() {
        table
            .set_content_arrangement(ContentArrangement::Dynamic)
            .set_width(cols.max(80));
    } else {
        table.set_content_arrangement(ContentArrangement::Disabled);
    }
    table.set_header(header.iter().map(|title| Cell::new(palette.bold(title))));
    for row in rows {
        table.add_row(row.iter().map(Cell::new));
    }
    let last_col = header.len().saturating_sub(1);
    for (index, col) in table.column_iter_mut().enumerate() {
        if index < last_col {
            col.set_padding((0, 2));
        } else {
            col.set_padding((0, 0));
        }
    }
    let rendered = table.to_string();
    let mut lines = rendered.lines();
    let mut out = String::new();
    if let Some(first) = lines.next() {
        let trimmed = first.trim_end();
        out.push_str(trimmed);
        out.push('\n');
        let rest: Vec<&str> = lines.map(str::trim_end).collect();
        let width = std::iter::once(trimmed)
            .chain(rest.iter().copied())
            .map(visible_len)
            .max()
            .unwrap_or(0);
        out.push_str(&palette.dim(&"─".repeat(width)));
        out.push('\n');
        for line in rest {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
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

/// Clickable OSC 8 hyperlink when `palette.styled` and stdout supports hyperlinks; plain `label`
/// otherwise.
pub fn hyperlink(palette: Palette, url: &str, label: &str) -> String {
    if palette.styled && supports_hyperlinks::on(supports_hyperlinks::Stream::Stdout) {
        format!("\x1b]8;;{url}\x1b\\{label}\x1b]8;;\x1b\\")
    } else {
        label.to_string()
    }
}

/// Wraps `text` to `width` columns with subsequent lines indented by `indent` spaces. The first
/// line is assumed to follow a prefix of `indent` visible columns so every line shares the same
/// right margin.
pub fn wrap_indent(text: &str, indent: usize, width: usize) -> String {
    let target = width.max(indent + 20);
    let pad = " ".repeat(indent);
    let options = textwrap::Options::new(target)
        .initial_indent(&pad)
        .subsequent_indent(&pad);
    let filled = textwrap::fill(text, &options);
    filled.strip_prefix(&pad).unwrap_or(&filled).to_string()
}

/// Human-friendly relative age of `then` compared to `now`: `just now`, `5m ago`, `3h ago`, `4d ago`.
pub fn relative_age(then: SystemTime, now: SystemTime) -> String {
    let (Ok(then_ts), Ok(now_ts)) = (
        jiff::Timestamp::try_from(then),
        jiff::Timestamp::try_from(now),
    ) else {
        return "an unknown time".to_string();
    };
    let secs = now_ts.as_second() - then_ts.as_second();
    if secs < 0 {
        return "in the future".to_string();
    }
    let secs = secs.cast_unsigned();
    if secs < 45 {
        "just now".to_string()
    } else if secs < 3_600 {
        format!("{}m ago", secs.div_ceil(60).max(1))
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3_600)
    } else {
        let tz = jiff::tz::TimeZone::UTC;
        let span = then_ts
            .to_zoned_datetime(tz.clone())
            .until((jiff::Unit::Year, &now_ts.to_zoned_datetime(tz)))
            .ok();
        if let Some(span) = span {
            if span.get_years() > 0 {
                return format!("{}y ago", span.get_years());
            }
            if span.get_months() > 0 {
                return format!("{}mo ago", span.get_months());
            }
        }
        format!("{}d ago", secs / 86_400)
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
        let distance = strsim::osa_distance(&input_lower, &candidate.to_ascii_lowercase());
        if distance <= max_distance {
            match best {
                Some((_, prev)) if distance >= prev => {}
                _ => best = Some((candidate, distance)),
            }
        }
    }
    best.map(|(candidate, _)| candidate)
}

#[cfg(test)]
mod tests;
