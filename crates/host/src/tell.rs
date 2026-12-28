//! What the engine says on stderr while it still has work to do.

use std::io::Write;
use std::sync::mpsc::channel;
use std::time::Duration;

/// How long a line may hold up the work.
const PATIENCE: Duration = Duration::from_secs(1);

/// Prints a line for the user, on which the work never depends. `eprintln!` panics after a lost connection,
/// and waits on a terminal that Ctrl-S or a stalled connection holds up. Such a terminal shows the line when
/// it goes on, if the engine still runs then.
pub fn tell(line: String) {
    let (done, told) = channel();
    // Without a thread `done` is dropped, and nothing waits.
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = writeln!(std::io::stderr(), "{line}");
        let _ = done.send(());
    });
    let _ = told.recv_timeout(PATIENCE);
}
