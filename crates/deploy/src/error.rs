//! The deploy command's error: the exit code it maps to, what was being done, an optional
//! actionable hint, and the original error as the source.
//!
//! Renders as a `miette` graphical diagnostic on styled TTY stderr (with error code, cause chain,
//! and help footer), and as plain `belay: ...` text when piped or unstyled.

use std::fmt;

use belay_protocol::exit;
use miette::{Diagnostic, GraphicalReportHandler, GraphicalTheme, Severity};

use crate::ui::{self, Palette};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub struct Error {
    /// The process exit code this error ends the run with (`belay_protocol::exit`).
    pub exit: i32,
    pub message: String,
    pub hint: Option<String>,
    pub source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl Error {
    pub fn new(exit: i32, message: impl Into<String>) -> Self {
        Error {
            exit,
            message: message.into(),
            hint: None,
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

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    /// Renders this error for stderr: a rich `miette` report on styled TTYs, or crisp plain lines
    /// when piped / unstyled.
    pub fn render(&self, palette: Palette) -> String {
        if !palette.styled {
            let mut out = format!("belay: {self}\n");
            if let Some(hint) = &self.hint {
                out.push_str(&format!("  hint: {hint}\n"));
            }
            if self.exit == exit::USAGE {
                out.push_str("run `belay --help` for usage\n");
            }
            return out;
        }
        let width = ui::terminal_width().max(100);
        let handler =
            GraphicalReportHandler::new_themed(GraphicalTheme::unicode()).with_width(width);
        let mut rendered = String::new();
        if handler
            .render_report(&mut rendered, &StyledReport(self))
            .is_ok()
        {
            if !rendered.ends_with('\n') {
                rendered.push('\n');
            }
            rendered
        } else {
            format!("belay: {self}\n")
        }
    }

    fn code_name(&self) -> &'static str {
        match self.exit {
            exit::USAGE => "belay::usage",
            exit::REFUSED => "belay::refused",
            exit::FAILED => "belay::failed",
            exit::NEEDS_HUMAN => "belay::needs_human",
            exit::INTERRUPTED => "belay::interrupted",
            _ => "belay::error",
        }
    }

    fn help_text(&self) -> Option<String> {
        match (&self.hint, self.exit == exit::USAGE) {
            (Some(hint), true) => Some(format!("{hint}\nrun `belay --help` for usage")),
            (Some(hint), false) => Some(hint.clone()),
            (None, true) => Some("run `belay --help` for usage".to_string()),
            (None, false) => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(source) = &self.source {
            write!(f, ": {source}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

/// Wrapper so `miette` prints `message` at the top and chains `source` cleanly under `Caused by:`
/// without duplicating the source inline.
#[derive(Debug)]
struct StyledReport<'a>(&'a Error);

impl fmt::Display for StyledReport<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.message)
    }
}

impl std::error::Error for StyledReport<'_> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0
            .source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

impl Diagnostic for StyledReport<'_> {
    fn code<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        Some(Box::new(self.0.code_name()))
    }

    fn severity(&self) -> Option<Severity> {
        Some(match self.0.exit {
            exit::INTERRUPTED => Severity::Advice,
            exit::REFUSED => Severity::Warning,
            _ => Severity::Error,
        })
    }

    fn help<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        self.0
            .help_text()
            .map(|text| Box::new(text) as Box<dyn fmt::Display + 'a>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_render_keeps_script_friendly_format() {
        let err =
            Error::usage("unknown option `--parralel`").with_hint("did you mean `--parallel`?");
        assert_eq!(
            err.render(Palette::plain()),
            "belay: unknown option `--parralel`\n  hint: did you mean `--parallel`?\nrun `belay \
             --help` for usage\n"
        );
    }

    #[test]
    fn styled_render_uses_miette_codes_causes_and_help() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "missing file");
        let err = Error::refused("cannot open flake")
            .with_hint("pass `--flake /path` or set `BELAY_FLAKE`")
            .with_source(io_err);
        let rendered = err.render(Palette::styled());
        assert!(rendered.contains("belay::refused"), "{rendered}");
        assert!(rendered.contains("cannot open flake"), "{rendered}");
        assert!(rendered.contains("missing file"), "{rendered}");
        assert!(rendered.contains("BELAY_FLAKE"), "{rendered}");
    }
}
