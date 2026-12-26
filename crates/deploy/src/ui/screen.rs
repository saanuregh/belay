//! A screen that draws itself again and again in place (`belay status --watch`).

use std::io::Write;

use console::Term;

use super::{print_out, progress};

/// Lines are cut at the edge here, because a wrapped one would take more rows than were counted.
const ENTER: &str = "\x1b[?1049h\x1b[?25l\x1b[?7l";
const LEAVE: &str = "\x1b[?7h\x1b[?25h\x1b[?1049l";

/// The terminal's second screen, so that what was on the first one is there again afterwards. Dropping
/// it leaves it, and prints what [`Screen::draw`] was last told to `leave`.
pub struct Screen {
    leave: String,
}

impl Screen {
    pub fn enter() -> Screen {
        progress::silence(true);
        show(ENTER);
        Screen {
            leave: String::new(),
        }
    }

    /// The lines there are to draw on.
    pub fn height() -> usize {
        Term::stdout()
            .size_checked()
            .map_or(24, |(rows, _)| usize::from(rows))
    }

    pub fn draw(&mut self, text: &str, leave: String) {
        self.leave = leave;
        show(&frame(text, Screen::height()));
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        show(&format!("{LEAVE}{}", self.leave));
        progress::silence(false);
    }
}

/// A frame ends without a newline, so it stays in the buffer unless it is flushed.
fn show(text: &str) {
    print_out(text);
    let _ = std::io::stdout().flush();
}

/// `text` over the frame before it, without clearing the screen first, which would flash. Lines that do
/// not fit are cut, because a line more would scroll.
fn frame(text: &str, height: usize) -> String {
    let lines: Vec<String> = text
        .lines()
        .take(height.max(1))
        .map(|line| format!("{line}\x1b[K"))
        .collect();
    format!("\x1b[H{}\x1b[J", lines.join("\r\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_covers_the_one_before_and_never_scrolls() {
        assert_eq!(frame("a\nb\n", 5), "\x1b[Ha\x1b[K\r\nb\x1b[K\x1b[J");
        assert_eq!(frame("a\nb\nc\n", 2), "\x1b[Ha\x1b[K\r\nb\x1b[K\x1b[J");
    }
}
