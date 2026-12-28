//! A head line with a row for each fact below it.

use super::{Palette, terminal_width, visible_len, wrap_indent};

/// What stands beside a label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// Wrapped at the terminal's width; its own lines stay lines.
    Words(String),
    /// In bold and in one piece, so that it can be copied, then a note.
    Command { line: String, note: String },
}

impl Value {
    pub fn command(line: impl Into<String>) -> Value {
        Value::Command {
            line: line.into(),
            note: String::new(),
        }
    }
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
    let rows: Vec<(String, Value)> = rows
        .iter()
        .map(|(label, text)| (label.clone(), Value::Words(text.clone())))
        .collect();
    facts(palette, mark, host, &format!(" {text}"), &rows)
}

/// A head in bold with `rest` after it, then the rows of a [`block`].
pub fn facts(
    palette: Palette,
    mark: &str,
    head: &str,
    rest: &str,
    rows: &[(String, Value)],
) -> String {
    let labels = rows.iter().map(|(label, _)| visible_len(label));
    let column = labels.max().unwrap_or(0).max(8);
    let width = terminal_width();
    let mut out = palette.marked(mark, &format!("{}{rest}", palette.bold(head)));
    for (label, value) in rows {
        let pad = " ".repeat(column - visible_len(label));
        let text = match value {
            Value::Words(text) => wrap_indent(text, column + 7, width),
            Value::Command { line, note } if note.is_empty() => palette.bold(line),
            Value::Command { line, note } => format!("{} ({note})", palette.bold(line)),
        };
        out.push_str(&format!("\n    {label}{pad}   {text}"));
    }
    out
}
