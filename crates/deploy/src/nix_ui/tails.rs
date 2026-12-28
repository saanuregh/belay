//! The last lines of each builder, for the calm view, which does not show them as they come. Nix ends the
//! error of a failed build with them only when a daemon builds, so not for root.

use std::collections::{HashMap, VecDeque};

use crate::ui;

/// As many as Nix shows.
const LINES: usize = 25;

#[derive(Default)]
pub struct Tails(HashMap<String, VecDeque<String>>);

impl Tails {
    pub fn keep(&mut self, builder: &str, line: &str) {
        let lines = self.0.entry(builder.to_string()).or_default();
        if lines.len() == LINES {
            lines.pop_front();
        }
        lines.push_back(ui::plain_text(line));
    }

    /// What to print after `message`, when it tells of a failed build without the builder's lines.
    pub fn missing_from(&mut self, message: &str) -> Option<String> {
        // Nix colours the path.
        let message = ui::plain_text(message);
        if !message.contains("failed with") {
            return None;
        }
        let drv = message.split('\'').find(|word| word.ends_with(".drv"))?;
        let lines = self.0.remove(store_name(drv)?)?;
        if message.contains("log lines:") {
            return None;
        }
        let mut text = format!("       Last {} log lines:\n", lines.len());
        for line in lines {
            text.push_str(&format!("       > {line}\n"));
        }
        text.push_str(&format!(
            "       For full logs, run:\n         nix log {drv}\n"
        ));
        Some(text)
    }
}

/// `etc` of `/nix/store/<hash>-etc.drv`.
pub fn store_name(path: &str) -> Option<&str> {
    let (_, name) = path.strip_prefix("/nix/store/")?.split_once('-')?;
    Some(name.strip_suffix(".drv").unwrap_or(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAILED: &str = "error: Cannot build '\x1b[35;1m/nix/store/hash-a-1.drv\x1b[0m'.\n       Reason: builder \
                          failed with exit code 1.";

    #[test]
    fn a_failure_without_its_log_gets_the_last_lines_once() {
        let mut tails = Tails::default();
        for number in 0..30 {
            tails.keep("a-1", &format!("line {number}"));
        }
        assert_eq!(
            tails.missing_from("error: '/nix/store/hash-a-1.drv' is odd"),
            None
        );
        let text = tails.missing_from(FAILED).expect("the lines are missing");
        assert!(
            text.contains("Last 25 log lines:\n       > line 5\n"),
            "{text}"
        );
        assert!(text.contains("> line 29\n"), "{text}");
        assert!(text.contains("nix log /nix/store/hash-a-1.drv"), "{text}");
        assert_eq!(tails.missing_from(FAILED), None);
    }

    #[test]
    fn a_failure_with_its_log_gets_nothing_more() {
        let mut tails = Tails::default();
        tails.keep("a-1", "x");
        let told = format!("{FAILED}\n       Last 1 log lines:\n       > x");
        assert_eq!(tails.missing_from(&told), None);
    }
}
