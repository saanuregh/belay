//! Lines about a run on stderr.

use super::Palette;

/// How a line about the run matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    Info,
    Warning,
    Error,
}

/// A line about the run, or about `host`: after a mark on a terminal, after `belay:` in a log. A `text`
/// that starts with the host's name names it only once, and a mark stands for a `warning:`.
pub fn notice_line(palette: Palette, notice: Notice, host: Option<&str>, text: &str) -> String {
    let named = host.map_or_else(String::new, |host| {
        let rest = text
            .strip_prefix(host)
            .filter(|rest| rest.starts_with([' ', ':']));
        if rest.is_some() {
            palette.bold(host)
        } else {
            format!("{}: ", palette.bold(host))
        }
    });
    let text = match host {
        Some(host) if !named.ends_with(": ") => &text[host.len()..],
        _ => text,
    };
    if !palette.styled {
        return format!("belay: {named}{text}");
    }
    let mark = match notice {
        Notice::Info => palette.active_mark(),
        Notice::Warning => palette.warn_mark(),
        Notice::Error => palette.cross_mark(),
    };
    let text = text.strip_prefix("warning: ").unwrap_or(text);
    format!("{mark} {named}{text}")
}

/// Prints a [`notice_line`] to stderr, as [`errln!`] does.
macro_rules! notice {
    ($notice:ident, $host:expr, $($arguments:tt)*) => {
        $crate::ui::progress::log_stderr(&$crate::ui::notice::notice_line(
            $crate::ui::progress::marks(),
            $crate::ui::notice::Notice::$notice,
            $host,
            &format!($($arguments)*),
        ))
    };
}
pub(crate) use notice;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_names_its_host_once_and_a_log_keeps_its_prefix() {
        let said = |palette, host, text| {
            let line = notice_line(palette, Notice::Warning, host, text);
            console::strip_ansi_codes(&line).into_owned()
        };
        for (host, text, plain, styled) in [
            (None, "warning: x", "belay: warning: x", "▲ x"),
            (Some("web-1"), "x", "belay: web-1: x", "▲ web-1: x"),
            (
                Some("web-1"),
                "web-1 is x",
                "belay: web-1 is x",
                "▲ web-1 is x",
            ),
            (Some("web-1"), "web-1: x", "belay: web-1: x", "▲ web-1: x"),
            (
                Some("web"),
                "web-1 is x",
                "belay: web: web-1 is x",
                "▲ web: web-1 is x",
            ),
            (
                Some("web-1"),
                "warning: x",
                "belay: web-1: warning: x",
                "▲ web-1: x",
            ),
        ] {
            assert_eq!(said(Palette::plain(), host, text), plain);
            assert_eq!(said(Palette::styled(), host, text), styled);
        }
    }
}
