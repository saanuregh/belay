//! A screen that draws itself again and again in place (`belay status --watch`).

use std::io::Write;

use console::Term;

use super::{print_out, progress};
use crate::interrupt;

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
        // Ctrl-Z would leave the shell on this screen.
        interrupt::ignore_ctrl_z(true);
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

/// Leaves the screen without a drop, for a process that ends in the middle.
pub fn leave() {
    if progress::silent() {
        show(LEAVE);
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        show(&format!("{LEAVE}{}", self.leave));
        progress::silence(false);
        interrupt::ignore_ctrl_z(false);
    }
}

/// A frame ends without a newline, so it stays in the buffer unless it is flushed.
fn show(text: &str) {
    print_out(text);
    let _ = std::io::stdout().flush();
}

/// `text` over the frame before it, without clearing the screen first, which would flash. Each line is
/// cleared before it is written, because the cursor stays on the last character of a full one. Lines
/// that do not fit are left out, because a line more would scroll.
fn frame(text: &str, height: usize) -> String {
    let lines: Vec<&str> = text.lines().take(height.max(1)).collect();
    let (last, others) = lines.split_last().unwrap_or((&"", &[]));
    let others: String = others
        .iter()
        .map(|line| format!("\x1b[2K{line}\r\n"))
        .collect();
    // The last one also clears what is below it.
    format!("\x1b[H{others}\x1b[J{last}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_covers_the_one_before_and_never_scrolls() {
        assert_eq!(frame("a\nb\n", 5), "\x1b[H\x1b[2Ka\r\n\x1b[Jb");
        assert_eq!(frame("a\nb\nc\n", 2), "\x1b[H\x1b[2Ka\r\n\x1b[Jb");
    }
}
