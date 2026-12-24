//! The deploy command's error: exit code, message, optional hint, optional CLI source span and
//! documentation URL, and underlying cause.
//!
//! Renders as a `miette` graphical diagnostic on styled TTY stderr (with error code, underlined
//! CLI span, doc URL, cause chain, and help footer), and as plain `belay: ...` text when piped or
//! unstyled.

use std::fmt;

use belay_protocol::exit;
use miette::{
    Diagnostic, GraphicalReportHandler, GraphicalTheme, LabeledSpan, NamedSource, Severity,
};

use crate::ui::{self, Palette};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Optional source snippet for underlining the offending argument in `miette` diagnostics.
#[derive(Debug, Clone)]
pub struct SourceSpanInfo {
    pub line: String,
    pub offset: usize,
    pub len: usize,
    pub label: String,
}

#[derive(Debug, thiserror::Error)]
#[error("{}", format_error(self))]
pub struct Error {
    /// The process exit code this error ends the run with (`belay_protocol::exit`).
    pub exit: i32,
    pub message: String,
    pub hint: Option<String>,
    pub doc_url: Option<&'static str>,
    pub span: Option<Box<SourceSpanInfo>>,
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
            doc_url: None,
            span: None,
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

    pub fn with_url(mut self, url: &'static str) -> Self {
        self.doc_url = Some(url);
        self
    }

    pub fn with_span(
        mut self,
        line: impl Into<String>,
        offset: usize,
        len: usize,
        label: impl Into<String>,
    ) -> Self {
        self.span = Some(Box::new(SourceSpanInfo {
            line: line.into(),
            offset,
            len: len.max(1),
            label: label.into(),
        }));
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
        let width = ui::terminal_width().clamp(40, 120);
        let handler =
            GraphicalReportHandler::new_themed(GraphicalTheme::unicode()).with_width(width);
        let report = StyledReport::from_error(self);
        let mut rendered = String::new();
        if handler.render_report(&mut rendered, &report).is_ok() {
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

/// Wrapper so `miette` prints `message` at the top, underlines any CLI span, shows doc URLs, and
/// chains `source` cleanly under `Caused by:` without duplicating the source inline.
#[derive(Debug)]
struct StyledReport<'a> {
    error: &'a Error,
    named_source: Option<NamedSource<String>>,
}

impl<'a> StyledReport<'a> {
    fn from_error(error: &'a Error) -> Self {
        let named_source = error
            .span
            .as_ref()
            .map(|span| NamedSource::new("command line", span.line.clone()));
        StyledReport {
            error,
            named_source,
        }
    }
}

impl fmt::Display for StyledReport<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.error.message)
    }
}

impl std::error::Error for StyledReport<'_> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.error
            .source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

impl Diagnostic for StyledReport<'_> {
    fn code<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        Some(Box::new(self.error.code_name()))
    }

    fn severity(&self) -> Option<Severity> {
        Some(match self.error.exit {
            exit::INTERRUPTED => Severity::Advice,
            exit::REFUSED => Severity::Warning,
            _ => Severity::Error,
        })
    }

    fn url<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        self.error
            .doc_url
            .map(|url| Box::new(url) as Box<dyn fmt::Display + 'a>)
    }

    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        self.named_source
            .as_ref()
            .map(|src| src as &dyn miette::SourceCode)
    }

    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        let span = self.error.span.as_ref()?;
        Some(Box::new(std::iter::once(LabeledSpan::at(
            span.offset..span.offset + span.len,
            span.label.clone(),
        ))))
    }

    fn help<'a>(&'a self) -> Option<Box<dyn fmt::Display + 'a>> {
        self.error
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
    fn styled_render_uses_miette_codes_spans_urls_causes_and_help() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "missing file");
        let err = Error::refused("cannot open flake")
            .with_hint("pass `--flake /path` or set `BELAY_FLAKE`")
            .with_url("https://github.com/saanuregh/belay#installing-the-command")
            .with_span("belay deploy --parralel 2", 13, 10, "unknown option")
            .with_source(io_err);
        let rendered = err.render(Palette::styled());
        assert!(rendered.contains("belay::refused"), "{rendered}");
        assert!(rendered.contains("cannot open flake"), "{rendered}");
        assert!(rendered.contains("missing file"), "{rendered}");
        assert!(rendered.contains("BELAY_FLAKE"), "{rendered}");
        assert!(rendered.contains("--parralel"), "{rendered}");
        assert!(rendered.contains("unknown option"), "{rendered}");
    }
}
