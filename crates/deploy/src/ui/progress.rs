//! Live rows on stderr, backed by `clx`: one for a step that takes a while ([`Step`]), and a block with
//! every host of a run ([`RunBlock`]).
//!
//! Inert (no threads, no escape sequences) when stderr is no terminal, with `--json` or `--color=never`,
//! when `TERM=dumb`, or with `CLX_NO_PROGRESS=1`.

use std::collections::BTreeSet;
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clx::progress::{
    self, ProgressJob, ProgressJobBuilder, ProgressJobDoneBehavior, ProgressOutput, ProgressStatus,
};
use itertools::Itertools;

use crate::child::Stderr;
use crate::interrupt;
use crate::report::ending::Ending;
use crate::ui::{self, ColorMode, Palette, format_seconds};

/// Whether this run may draw live rows at all.
static ALLOWED: AtomicBool = AtomicBool::new(false);
static COLOURED: AtomicBool = AtomicBool::new(false);
static SILENT: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PAUSE_COUNT: AtomicUsize = AtomicUsize::new(0);
static PAUSE_LOCK: Mutex<()> = Mutex::new(());

/// A shorter wait shows nothing, and what is shown stays at least as long: a flash reads as a glitch.
const NOTICEABLE: Duration = Duration::from_millis(300);

/// Decides once per run whether live rows are drawn.
pub fn allow(color: ColorMode, json: bool) {
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0");
    let dumb = std::env::var_os("TERM").is_some_and(|v| v == "dumb");
    let allowed = std::io::stderr().is_terminal()
        && !json
        && color != ColorMode::Never
        && !dumb
        && !set("CLX_NO_PROGRESS");
    ALLOWED.store(allowed, Ordering::Release);
    COLOURED.store(Palette::stderr(color).styled, Ordering::Release);
}

pub fn allowed() -> bool {
    ALLOWED.load(Ordering::Acquire) && !SILENT.load(Ordering::Acquire)
}

/// While a screen draws itself, nothing else may write to the terminal: no live rows, and no lines.
pub fn silence(on: bool) {
    SILENT.store(on, Ordering::Release);
}

/// Whether a screen draws itself now.
pub fn silent() -> bool {
    SILENT.load(Ordering::Acquire)
}

/// Where a local `nix` writes while a [`Step`] shows: through belay, or to the terminal itself, where it
/// draws its own progress.
pub fn nix_stderr() -> Stderr<'static> {
    if allowed() {
        Stderr::Forward(None)
    } else {
        Stderr::Inherit
    }
}

/// How stderr is styled: for the marks of the rows, which are drawn without colour too (`NO_COLOR`), and
/// for the lines beside them.
pub fn marks() -> Palette {
    Palette {
        styled: COLOURED.load(Ordering::Acquire),
    }
}

/// Whether live rows are drawn now, with the cursor hidden.
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Starts drawing; false when something draws already or nothing may.
fn open() -> bool {
    if !allowed() || ACTIVE.swap(true, Ordering::AcqRel) {
        return false;
    }
    progress::clear_jobs();
    progress::set_output(ProgressOutput::UI);
    // The rows before these may have closed while a line paused them.
    let _lock = lock(&PAUSE_LOCK);
    if PAUSE_COUNT.load(Ordering::Acquire) == 0 {
        progress::resume();
    }
    true
}

/// Stops drawing. With `keep` the last frame stays on the screen.
fn close(keep: bool) {
    ACTIVE.store(false, Ordering::Release);
    if keep {
        progress::flush();
        progress::stop();
    } else {
        progress::stop_clear();
        if interrupt::interrupted() {
            // The terminal wrote `^C` where the cursor was, on the line below the rows.
            let _ = calm_io::stderr!("\n\x1b[2K\x1b[1A");
        }
    }
    progress::clear_jobs();
}

/// Ends what is drawn, with its last frame on the screen, for a run that ends in the middle.
pub fn leave() {
    if is_active() {
        close(true);
    }
}

/// Reference-counted suspension guard so interactive prompts, hooks, and stderr log lines never
/// interleave with live frames.
pub struct PauseGuard {
    held: bool,
}

impl PauseGuard {
    pub fn acquire() -> PauseGuard {
        if !is_active() {
            return PauseGuard { held: false };
        }
        let _lock = lock(&PAUSE_LOCK);
        if PAUSE_COUNT.fetch_add(1, Ordering::AcqRel) == 0 {
            progress::pause();
            // A frame that was being drawn may land after that. Wait for it, and erase it too.
            progress::flush();
            progress::pause();
        }
        PauseGuard { held: true }
    }
}

impl Drop for PauseGuard {
    fn drop(&mut self) {
        if !self.held {
            return;
        }
        let _lock = lock(&PAUSE_LOCK);
        if PAUSE_COUNT.fetch_sub(1, Ordering::AcqRel) == 1 && is_active() {
            progress::resume();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Prints a permanent line to stderr safely without colliding with live frames.
pub fn log_stderr(line: &str) {
    if SILENT.load(Ordering::Acquire) {
        return;
    }
    let _pause = PauseGuard::acquire();
    let _ = calm_io::stderrln!("{line}");
}

/// A row for a step that may take a while, with the time it has taken. It shows once the step is
/// noticeable, and goes when it is dropped.
pub struct Step {
    text: Arc<Mutex<String>>,
    drawer: Option<(Sender<()>, JoinHandle<()>)>,
}

impl Step {
    pub fn start(text: impl Into<String>) -> Step {
        let text = Arc::new(Mutex::new(text.into()));
        let shown = Arc::clone(&text);
        let mut step =
            Step::drawing(move |seconds| format!("{} · {}", lock(&shown), format_seconds(seconds)));
        step.text = text;
        step
    }

    /// A step whose whole row is `row`, given the seconds it has taken. What does not fit is cut.
    pub fn drawing(row: impl Fn(u64) -> String + Send + 'static) -> Step {
        let drawer = allowed().then(|| {
            let (done, ended) = channel::<()>();
            let started = Instant::now();
            let thread = std::thread::spawn(move || {
                let over = |wait| ended.recv_timeout(wait) != Err(RecvTimeoutError::Timeout);
                if over(NOTICEABLE) || !open() {
                    return;
                }
                let shown = Instant::now();
                let row = || row(started.elapsed().as_secs());
                let job = ProgressJobBuilder::new()
                    .body("{{ spinner() }} {{ text | flex }}")
                    .prop("text", &row())
                    .start();
                while !over(Duration::from_millis(500)) {
                    job.prop("text", &row());
                }
                std::thread::sleep(NOTICEABLE.saturating_sub(shown.elapsed()));
                close(false);
            });
            (done, thread)
        });
        Step {
            text: Arc::default(),
            drawer,
        }
    }

    pub fn say(&self, text: impl Into<String>) {
        *lock(&self.text) = text.into();
    }
}

impl Drop for Step {
    fn drop(&mut self) {
        if let Some((done, thread)) = self.drawer.take() {
            drop(done);
            let _ = thread.join();
        }
    }
}

/// A [`Step`] on several hosts at once: how many are through, and which are not.
pub struct HostsStep {
    step: Step,
    what: &'static str,
    /// What to call the hosts that are not through.
    left: &'static str,
    total: usize,
    waiting: Mutex<BTreeSet<String>>,
}

impl HostsStep {
    pub fn start(
        what: &'static str,
        left: &'static str,
        hosts: impl Iterator<Item = String>,
    ) -> HostsStep {
        let waiting: BTreeSet<String> = hosts.collect();
        HostsStep {
            step: Step::start(hosts_text(what, left, waiting.len(), &waiting)),
            what,
            left,
            total: waiting.len(),
            waiting: Mutex::new(waiting),
        }
    }

    pub fn done(&self, host: &str) {
        let mut waiting = lock(&self.waiting);
        waiting.remove(host);
        self.step
            .say(hosts_text(self.what, self.left, self.total, &waiting));
    }
}

fn hosts_text(what: &str, left: &str, total: usize, waiting: &BTreeSet<String>) -> String {
    let done = total - waiting.len();
    let count = format!("{what} · {done} of {total}");
    if done == 0 || waiting.is_empty() {
        return count;
    }
    format!("{count} · {left}: {}", waiting.iter().join(", "))
}

/// The live rows of a run: how it stands, then every host from the start, so that no row appears later.
pub struct RunBlock {
    head: Option<Arc<Head>>,
}

struct Head {
    job: Arc<ProgressJob>,
    started: Instant,
    total: usize,
    ended: Mutex<Vec<Ending>>,
}

impl Head {
    fn refresh(&self) {
        self.job.prop("text", &self.text());
    }

    fn text(&self) -> String {
        let ended = lock(&self.ended);
        let counts = ended
            .iter()
            .sorted()
            .dedup_with_count()
            .map(|(count, ending)| format!(" · {count} {}", ending.word()))
            .join("");
        let ctrl_c = if interrupt::interrupted() {
            "Ctrl-C again leaves at once"
        } else {
            "Ctrl-C rolls back what is on trial"
        };
        format!(
            "{}{counts} · {} · {ctrl_c}",
            ui::counted(self.total, "host"),
            format_seconds(self.started.elapsed().as_secs())
        )
    }
}

impl RunBlock {
    /// Without `draw` the rows stay away, because a login may ask something on the terminal.
    pub fn start(total: usize, started: Instant, draw: bool) -> RunBlock {
        let head = (draw && open()).then(|| {
            Arc::new(Head {
                job: ProgressJobBuilder::new()
                    .body("{{ spinner() }} {{ text | flex }}")
                    .prop("text", "")
                    .progress_total(total.max(1))
                    .progress_current(0)
                    .on_done(ProgressJobDoneBehavior::Keep)
                    .start(),
                started,
                total,
                ended: Mutex::default(),
            })
        });
        if let Some(head) = &head {
            head.refresh();
        }
        RunBlock { head }
    }

    /// Adds a host's row; names are padded to `width`.
    pub fn add(&self, host: &str, width: usize) -> HostJob {
        let job = self.head.as_ref().map(|head| {
            head.job.add(
                ProgressJobBuilder::new()
                    .body("{{ spinner() }} {{ host | bold }}  {{ message | flex }}")
                    .prop("host", &format!("{host:width$}"))
                    .prop("message", "waiting")
                    .status(ProgressStatus::RunningCustom("·".to_string()))
                    .on_done(ProgressJobDoneBehavior::Keep)
                    .build(),
            )
        });
        HostJob {
            job,
            head: self.head.clone(),
        }
    }

    /// Ends the block. With `keep` its last frame stays, because nothing else on the terminal tells how
    /// the run ended.
    pub fn finish(self, keep: bool) {
        let Some(head) = &self.head else { return };
        let worst = lock(&head.ended).iter().max().copied();
        let mark = worst.unwrap_or(Ending::Switched).mark(marks());
        head.refresh();
        head.job.set_status(ProgressStatus::DoneCustom(mark));
        close(keep);
    }
}

/// The live row of one host, in a [`RunBlock`] or alone.
#[derive(Clone, Default)]
pub struct HostJob {
    job: Option<Arc<ProgressJob>>,
    /// The block's head; none for a row alone.
    head: Option<Arc<Head>>,
}

impl HostJob {
    /// A row on its own, gone once [`HostJob::hide`] is called. Without `draw` there is none, because the
    /// login may ask something on the terminal.
    pub fn alone(host: &str, message: &str, draw: bool) -> HostJob {
        let job = (draw && open()).then(|| {
            ProgressJobBuilder::new()
                .body("{{ spinner() }} {{ host | bold }}  {{ message | flex }}")
                .prop("host", host)
                .prop("message", message)
                .start()
        });
        HostJob { job, head: None }
    }

    pub fn is_live(&self) -> bool {
        self.job.is_some()
    }

    /// Says what happens on the host now; its lines become one.
    pub fn message(&self, text: &str) {
        if let Some(job) = &self.job {
            job.set_status(ProgressStatus::Running);
            job.prop(
                "message",
                &text.trim_end_matches([' ', '·']).replace('\n', " "),
            );
        }
        if let Some(head) = &self.head {
            head.refresh();
        }
    }

    /// Says how the host ended, with the cause.
    pub fn end(&self, ending: Ending, cause: Option<&str>) {
        if let Some(job) = &self.job {
            let cause = cause.map_or_else(String::new, |cause| {
                format!(" · {}", cause.replace('\n', " "))
            });
            job.prop("message", &format!("{}{cause}", ending.word()));
            job.set_status(ProgressStatus::DoneCustom(ending.mark(marks())));
        }
        if let Some(head) = &self.head {
            let mut ended = lock(&head.ended);
            ended.push(ending);
            head.job.progress_current(ended.len());
            drop(ended);
            head.refresh();
        }
    }

    pub fn hide(self) {
        if self.job.is_some() && self.head.is_none() {
            close(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_on_several_hosts_names_who_is_not_through() {
        let row = |waiting: &[&str]| {
            let waiting = waiting.iter().map(|name| name.to_string()).collect();
            hosts_text("contacting hosts", "no answer yet", 3, &waiting)
        };
        assert_eq!(row(&["a", "b", "c"]), "contacting hosts · 0 of 3");
        assert_eq!(row(&["c"]), "contacting hosts · 2 of 3 · no answer yet: c");
        assert_eq!(row(&[]), "contacting hosts · 3 of 3");
    }
}
