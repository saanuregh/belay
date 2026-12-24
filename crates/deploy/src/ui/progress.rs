//! Hierarchical multi-job live progress on TTY stderr backed by `clx`, with OSC 9;4 terminal
//! progress bar integration and reference-counted pause guards for prompts and hook output.
//!
//! Completely inert (zero threads, zero escape sequences) when stderr is not a terminal, when
//! `--json` or `--color=never` is active, when `TERM=dumb`, or when `CLX_NO_PROGRESS=1`.

use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use clx::progress::{
    self, ProgressJob, ProgressJobBuilder, ProgressJobDoneBehavior, ProgressOutput, ProgressStatus,
};

use crate::ui::ColorMode;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PAUSE_COUNT: AtomicUsize = AtomicUsize::new(0);
static PAUSE_LOCK: Mutex<()> = Mutex::new(());

/// Whether `clx` live progress is currently active for this process.
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Starts a progress session when stderr is an interactive styled terminal. Dropping the returned
/// guard flushes, stops, and clears `clx` (including any OSC 9;4 terminal progress bar).
pub struct SessionGuard {
    armed: bool,
}

impl SessionGuard {
    pub fn start(color: ColorMode, json: bool) -> SessionGuard {
        let is_tty = std::io::stderr().is_terminal();
        let dumb = std::env::var_os("TERM").is_some_and(|v| v == "dumb");
        let disabled =
            std::env::var_os("CLX_NO_PROGRESS").is_some_and(|v| !v.is_empty() && v != "0");
        let armed = is_tty && !json && color != ColorMode::Never && !dumb && !disabled;
        if armed {
            progress::clear_jobs();
            progress::set_output(ProgressOutput::UI);
            clx::osc::configure(true);
            ACTIVE.store(true, Ordering::Release);
        }
        SessionGuard { armed }
    }

    pub fn finish(&mut self) {
        if self.armed {
            ACTIVE.store(false, Ordering::Release);
            progress::flush();
            progress::stop();
            progress::clear_jobs();
            self.armed = false;
        }
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Reference-counted suspension guard so interactive prompts, hooks, and stderr log lines never
/// interleave with live `clx` progress frames.
pub struct PauseGuard {
    held: bool,
}

impl PauseGuard {
    pub fn acquire() -> PauseGuard {
        if !is_active() {
            return PauseGuard { held: false };
        }
        let _lock = PAUSE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if PAUSE_COUNT.fetch_add(1, Ordering::AcqRel) == 0 {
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
        let _lock = PAUSE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if PAUSE_COUNT.fetch_sub(1, Ordering::AcqRel) == 1 && is_active() {
            progress::resume();
        }
    }
}

/// Prints a permanent line to stderr safely without colliding with active `clx` progress frames.
pub fn log_stderr(line: &str) {
    let _pause = PauseGuard::acquire();
    let _ = calm_io::stderrln!("{line}");
}

/// Parent progress job representing one deploy wave; child `HostJob`s render indented underneath
/// and advance the wave's completion count and OSC 9;4 taskbar progress bar.
pub struct WaveJob {
    job: Option<Arc<ProgressJob>>,
    total: usize,
    done: AtomicUsize,
}

impl WaveJob {
    pub fn start(wave: i64, total_hosts: usize) -> WaveJob {
        let job = is_active().then(|| {
            let noun = if total_hosts == 1 { "host" } else { "hosts" };
            ProgressJobBuilder::new()
                .body("{{ spinner() }} {{ title | cyan | bold }}  {{ message | dim }}")
                .prop("title", &format!("Wave {wave}"))
                .prop("message", &format!("0/{total_hosts} {noun}"))
                .progress_total(total_hosts.max(1))
                .progress_current(0)
                .on_done(ProgressJobDoneBehavior::Keep)
                .start()
        });
        WaveJob {
            job,
            total: total_hosts,
            done: AtomicUsize::new(0),
        }
    }

    pub fn add_host(&self, host: &str, initial_message: &str) -> HostJob {
        let child = self.job.as_ref().map(|parent| {
            parent.add(
                ProgressJobBuilder::new()
                    .body("{{ spinner() }} {{ host | bold }}  {{ message }}")
                    .prop("host", host)
                    .prop("message", initial_message)
                    .on_done(ProgressJobDoneBehavior::Keep)
                    .build(),
            )
        });
        HostJob {
            job: child,
            standalone: false,
        }
    }

    pub fn host_settled(&self) {
        let finished = self.done.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(job) = &self.job {
            let noun = if self.total == 1 { "host" } else { "hosts" };
            job.progress_current(finished.min(self.total));
            job.prop("message", &format!("{finished}/{} {noun}", self.total));
        }
    }

    pub fn finish(&self, failed: bool) {
        if let Some(job) = &self.job {
            job.progress_current(self.total.max(1));
            job.set_status(if failed {
                ProgressStatus::Failed
            } else {
                ProgressStatus::Done
            });
        }
    }
}

/// Live progress row for one host — either a child of a `WaveJob` or a standalone job for
/// `belay restart` / `belay confirm` / `belay settle`.
#[derive(Clone, Default)]
pub struct HostJob {
    job: Option<Arc<ProgressJob>>,
    standalone: bool,
}

impl HostJob {
    pub fn noop() -> HostJob {
        HostJob {
            job: None,
            standalone: false,
        }
    }

    pub fn standalone(host: &str, message: &str) -> HostJob {
        let job = is_active().then(|| {
            ProgressJobBuilder::new()
                .body("{{ spinner() }} {{ host | bold }}  {{ message }}")
                .prop("host", host)
                .prop("message", message)
                .on_done(ProgressJobDoneBehavior::Hide)
                .start()
        });
        HostJob {
            job,
            standalone: true,
        }
    }

    pub fn is_live(&self) -> bool {
        self.job.is_some()
    }

    pub fn message(&self, text: &str) {
        if let Some(job) = &self.job {
            job.prop("message", text);
        }
    }

    pub fn done(&self, text: &str) {
        if let Some(job) = &self.job {
            job.prop("message", text);
            job.set_status(ProgressStatus::Done);
        }
    }

    pub fn warn(&self, text: &str) {
        if let Some(job) = &self.job {
            job.prop("message", text);
            job.set_status(ProgressStatus::Warn);
        }
    }

    pub fn fail(&self, text: &str) {
        if let Some(job) = &self.job {
            job.prop("message", text);
            job.set_status(ProgressStatus::Failed);
        }
    }

    pub fn hide(&self) {
        if let Some(job) = &self.job {
            job.set_status(ProgressStatus::Hide);
            if self.standalone {
                job.remove();
            }
        }
    }
}
