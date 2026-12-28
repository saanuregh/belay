//! Unified terminal design system powered by `console`, `comfy-table`, `demand`, `clx`, and
//! `calm_io`: marks, Unicode/ANSI-aware tables that fit the terminal, one prompt theme,
//! live progress, human durations/ages, and typo suggestions.
//!
//! Colour paints marks, and text stays in the terminal's own colour: belay cannot know the background.
//!
//! Styling follows `--color`, `NO_COLOR`, `CLICOLOR_FORCE`, `TERM=dumb`, and per-stream TTY
//! detection. When styling is off (piped output, scripts, tests, `--color=never`), every function
//! emits plain text with zero escape sequences.

pub mod notice;
pub mod progress;
pub mod screen;

pub(crate) use notice::notice;

use std::io::IsTerminal;
use std::time::{Duration, SystemTime};

use comfy_table::{Cell, ColumnConstraint, ContentArrangement, Table, presets};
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

    /// Also for live rows, which exist only where styling does.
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
        self.ok_bold("✓")
    }

    pub fn cross_mark(self) -> String {
        self.err_bold("✗")
    }

    pub fn warn_mark(self) -> String {
        self.warn_bold("▲")
    }

    pub fn idle_mark(self) -> String {
        self.dim("–")
    }

    pub fn active_mark(self) -> String {
        self.info("●")
    }

    /// `text` after its mark; a mark is for a terminal only.
    pub fn marked(self, mark: &str, text: &str) -> String {
        if self.styled {
            format!("{mark} {text}")
        } else {
            text.to_string()
        }
    }

    pub fn step_heading(self, title: &str) -> String {
        format!("{} {}", self.accent("▸"), self.bold(title))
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

/// What a command did on one host: the mark and the bold name on a terminal, else only the name.
pub fn host_line(palette: Palette, mark: &str, host: &str, text: &str) -> String {
    palette.marked(mark, &format!("{}: {text}", palette.bold(host)))
}

/// What is up with one host: a head line, then a row for each fact, with the labels in one column and the
/// texts wrapped beside them.
pub fn block(
    palette: Palette,
    mark: &str,
    host: &str,
    text: &str,
    rows: &[(String, String)],
) -> String {
    let labels = rows.iter().map(|(label, _)| visible_len(label));
    let column = labels.max().unwrap_or(0).max(8);
    let width = terminal_width();
    let mut out = palette.marked(mark, &format!("{} {text}", palette.bold(host)));
    for (label, text) in rows {
        let pad = " ".repeat(column - visible_len(label));
        let text = wrap_indent(text, column + 7, width);
        out.push_str(&format!("\n    {label}{pad}   {text}"));
    }
    out
}

/// `1 host`, `3 hosts`.
pub fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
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

/// The pickers' theme: every character in the terminal's own text colour, so that it reads on a dark and
/// on a light one, with the title and the row under the cursor in bold.
pub fn prompt_theme() -> demand::Theme {
    let mut theme = demand::Theme::new();
    for bold in [
        &mut theme.title,
        &mut theme.cursor,
        &mut theme.selected_option,
        &mut theme.selected_prefix_fg,
    ] {
        bold.set_bold(true);
    }
    theme.cursor_str = ">".to_string();
    theme.selected_prefix = " [x]".to_string();
    theme.unselected_prefix = " [ ]".to_string();
    theme.input_placeholder.clear();
    theme
}

/// Renders left-aligned columns. Plain mode pads with two spaces; styled mode adds a bold header with a
/// rule and fits the terminal: the last column wraps, and the columns named in `optional` go, the first
/// one first, while the last has too little room. A note then says which.
pub fn table(palette: Palette, header: &[&str], rows: &[Vec<String>], optional: &[&str]) -> String {
    if !palette.styled {
        return plain_table(header, rows);
    }
    let width = Term::stdout()
        .size_checked()
        .map(|(_, columns)| usize::from(columns));
    fitted_table(palette, header, rows, optional, width)
}

/// The least room for the last column.
const LAST_COLUMN: usize = 16;

fn fitted_table(
    palette: Palette,
    header: &[&str],
    rows: &[Vec<String>],
    optional: &[&str],
    width: Option<usize>,
) -> String {
    let widest = |column: usize| {
        rows.iter()
            .filter_map(|row| row.get(column))
            .map(|cell| visible_len(cell))
            .chain([visible_len(header[column])])
            .max()
            .unwrap_or(0)
    };
    let mut shown: Vec<usize> = (0..header.len()).collect();
    let mut hidden = Vec::new();
    if let Some(width) = width {
        for name in optional {
            let last = shown.last().copied().unwrap_or(0);
            let before: usize = shown
                .iter()
                .filter(|column| **column != last)
                .map(|column| widest(*column) + 2)
                .sum();
            if before + widest(last).min(LAST_COLUMN) <= width {
                break;
            }
            shown.retain(|column| header[*column] != *name);
            hidden.push(*name);
        }
    }
    let pick = |cells: &dyn Fn(usize) -> String| shown.iter().map(|&i| cells(i)).collect();
    let titles: Vec<String> = pick(&|column| header[column].to_string());
    let rows: Vec<Vec<String>> = rows
        .iter()
        .map(|row| pick(&|column| row.get(column).cloned().unwrap_or_default()))
        .collect();
    let mut out = styled_table(palette, &titles, &rows, width);
    if !hidden.is_empty() {
        let note = format!("(not shown at this width: {})\n", hidden.join(", "));
        out.push_str(&palette.dim(&note));
    }
    out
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

fn styled_table(
    palette: Palette,
    header: &[String],
    rows: &[Vec<String>],
    width: Option<usize>,
) -> String {
    let mut table = Table::new();
    table.load_style(presets::NOTHING).enforce_styling();
    if let Some(width) = width {
        table
            .set_content_arrangement(ContentArrangement::Dynamic)
            .set_width(u16::try_from(width).unwrap_or(u16::MAX));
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
            col.set_constraint(ColumnConstraint::ContentWidth);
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
    format_seconds(secs)
}

/// Whole seconds as `41s`, `2m 41s` or `1h 05m`.
pub fn format_seconds(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3_600, (seconds % 3_600) / 60),
    }
}

/// A time limit, without zero seconds or minutes: `5m`, `1m 30s`, `1h`. A countdown takes
/// [`format_seconds`], whose width stays the same.
pub fn format_limit(seconds: u64) -> String {
    let text = format_seconds(seconds);
    let short = text.strip_suffix(" 00s").or(text.strip_suffix(" 00m"));
    short.unwrap_or(&text).to_string()
}

/// The time of day here, as `14:02:11`.
pub fn clock(time: SystemTime) -> String {
    jiff::Timestamp::try_from(time).map_or_else(
        |_| "an unknown time".to_string(),
        |time| {
            time.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%H:%M:%S")
                .to_string()
        },
    )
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
    // Only at spaces, so that a command or path stays in one piece.
    let options = textwrap::Options::new(target)
        .word_separator(textwrap::WordSeparator::AsciiSpace)
        .word_splitter(textwrap::WordSplitter::NoHyphenation)
        .break_words(false)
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
