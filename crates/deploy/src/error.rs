//! The deploy command's error: exit code, message, cause, and optionally a hint, the argument at fault
//! and where to read more.

use belay_protocol::exit;
use serde_json::json;

use crate::ui::{self, Palette};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The command line with the argument at fault in it, by bytes.
#[derive(Debug, Clone)]
pub struct Argument {
    pub line: String,
    pub offset: usize,
    pub len: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("{}", format_error(self))]
pub struct Error {
    /// The process exit code this error ends the run with (`belay_protocol::exit`).
    pub exit: i32,
    pub message: String,
    pub hint: Option<String>,
    /// Where to read more: a command or a URL.
    pub see: Option<String>,
    pub argument: Option<Box<Argument>>,
    /// The operator said no. That is an answer and not a failure, so it is told without a mark.
    declined: bool,
    #[source]
    pub source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

fn format_error(err: &Error) -> String {
    match &err.source {
        Some(source) => format!("{}: {source}", err.message),
        None => err.message.clone(),
    }
}

impl Error {
    pub fn new(exit: i32, message: impl Into<String>) -> Self {
        Error {
            exit,
            message: message.into(),
            hint: None,
            see: None,
            argument: None,
            declined: false,
            source: None,
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(exit::USAGE, message)
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(exit::FAILED, message)
    }

    pub fn refused(message: impl Into<String>) -> Self {
        Self::new(exit::REFUSED, message)
    }

    /// The operator answered no.
    pub fn declined(message: impl Into<String>) -> Self {
        Error {
            declined: true,
            ..Self::refused(message)
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_see(mut self, see: impl Into<String>) -> Self {
        self.see = Some(see.into());
        self
    }

    pub fn with_argument(mut self, line: String, offset: usize, len: usize) -> Self {
        self.argument = Some(Box::new(Argument { line, offset, len }));
        self
    }

    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    /// The error for stderr. Its lines are not wrapped, so that a command or path in them can be copied.
    pub fn render(&self, palette: Palette) -> String {
        if palette.styled && self.declined {
            return format!("{}\n", self.message);
        }
        let mut out = if palette.styled {
            self.marked(palette)
        } else {
            format!("belay: {self}\n")
        };
        if let Some(hint) = &self.hint {
            out.push_str(&format!("  hint: {hint}\n"));
        }
        if let Some(see) = &self.see {
            out.push_str(&format!("  see: {}\n", palette.bold(see)));
        }
        out
    }

    /// The message with its mark, the cause and the argument at fault, for a terminal.
    fn marked(&self, palette: Palette) -> String {
        let mark = match self.exit {
            exit::REFUSED | exit::INTERRUPTED => palette.warn_mark(),
            _ => palette.cross_mark(),
        };
        let mut out = format!("{mark} {}\n", self.message);
        if let Some(source) = &self.source {
            out.push_str(&format!("  cause: {source}\n"));
        }
        if let Some(argument) = &self.argument {
            let before = ui::visible_len(&argument.line[..argument.offset]);
            let width =
                ui::visible_len(&argument.line[argument.offset..argument.offset + argument.len]);
            out.push_str(&format!(
                "  {}\n  {}{}\n",
                argument.line,
                " ".repeat(before),
                palette.err_bold(&"^".repeat(width))
            ));
        }
        out
    }

    /// The last `--json` line of a run that this error ended with exit status `exit`.
    pub fn json(&self, exit: i32) -> String {
        json!({"type": "error", "message": self.to_string(), "hint": self.hint, "exit": exit})
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typo() -> Error {
        Error::usage("unknown option `--parralel`")
            .with_argument("belay deploy --parralel 2".to_string(), 13, 10)
            .with_hint("did you mean `--parallel`?")
            .with_see("belay deploy --help")
    }

    fn on_a_terminal(error: &Error) -> String {
        console::strip_ansi_codes(&error.render(Palette::styled())).into_owned()
    }

    #[test]
    fn a_log_gets_plain_lines() {
        assert_eq!(
            typo().render(Palette::plain()),
            "belay: unknown option `--parralel`\n  hint: did you mean `--parallel`?\n  see: belay \
             deploy --help\n"
        );
    }

    #[test]
    fn a_terminal_gets_the_argument_marked() {
        assert_eq!(
            on_a_terminal(&typo()),
            "✗ unknown option `--parralel`\n  belay deploy --parralel 2\n               ^^^^^^^^^^\n  \
             hint: did you mean `--parallel`?\n  see: belay deploy --help\n"
        );
        let cause = std::io::Error::new(std::io::ErrorKind::NotFound, "missing file");
        assert_eq!(
            on_a_terminal(&Error::refused("cannot open the flake").with_source(cause)),
            "▲ cannot open the flake\n  cause: missing file\n"
        );
    }

    #[test]
    fn a_no_is_told_without_a_mark() {
        let no = Error::declined("not deployed; nothing changed");
        assert_eq!(no.exit, exit::REFUSED);
        assert_eq!(on_a_terminal(&no), "not deployed; nothing changed\n");
    }
}
