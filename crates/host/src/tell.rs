//! What the engine says while it still has work to do.

use std::io::Write;
use std::sync::mpsc::channel;
use std::time::Duration;

/// How long words may hold up the work.
const PATIENCE: Duration = Duration::from_secs(1);

/// Prints a line for the user, on which the work never depends. `eprintln!` panics after a lost connection,
/// and waits on a terminal that Ctrl-S or a stalled connection holds up. Such a terminal shows the line when
/// it goes on, if the engine still runs then.
pub fn tell(line: String) {
    patiently(move || {
        let _ = writeln!(std::io::stderr(), "{line}");
    });
}

/// Runs `say`, which prints for the user, and goes on when that takes longer than a moment.
pub fn patiently(say: impl FnOnce() + Send + 'static) {
    let (done, told) = channel();
    // Without a thread `done` is dropped, and nothing waits.
    let _ = std::thread::Builder::new().spawn(move || {
        say();
        let _ = done.send(());
    });
    let _ = told.recv_timeout(PATIENCE);
}
