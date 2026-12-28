//! The installed `belay-host`: this machine's state, and its `local …` calls as root, watched on a terminal.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use belay_protocol::{Report, ResultKind, exit};

use crate::cli::Global;
use crate::engine::harmless;
use crate::error::{Error, Result};
use crate::ui::progress::{self, Step};
use crate::{child, interrupt, ui};

use super::activation::{Activation, Entry, From};
use super::live::{Live, Wait};

/// How often the trial's state is read for the live row.
const LOOK: Duration = Duration::from_secs(1);

/// How a call as root ended.
#[derive(Debug, Default)]
pub struct Ran {
    pub code: i32,
    pub report: Option<Report>,
    /// What the activation said; `None` where the lines themselves were printed.
    pub activation: Option<Activation>,
    /// Without the time that sudo's prompt took; `None` where that is not known.
    pub took: Option<Duration>,
}

/// Whether a live row stands for the lines of the trial.
pub fn shows_live(global: &Global) -> bool {
    progress::allowed() && global.verbose == 0
}

/// `program` as root on this machine, through sudo when belay does not run as root, and which of the two
/// to name in messages.
pub fn root_command(global: &Global, program: &Path) -> (Command, &'static str) {
    if nix::unistd::geteuid().is_root() {
        return (Command::new(program), "belay-host");
    }
    let mut sudo = Command::new("sudo");
    if global.non_interactive {
        sudo.arg("--non-interactive");
    }
    sudo.arg("--").arg(program);
    (sudo, "sudo")
}

/// Runs `belay-host local …` as root. sudo asks for its password on the terminal, and its own words go
/// there too. The trial's journal goes to stderr, or with `live` into its row. `again` is the command to
/// type once more when sudo refuses.
pub fn as_root(
    global: &Global,
    helper: &Path,
    arguments: &[&str],
    live: Option<Live>,
    again: &str,
) -> Result<Ran> {
    let (mut command, label) = root_command(global, helper);
    command.arg("local").args(arguments).stdout(Stdio::piped());
    // The last trial that ran before this call.
    let before = live.as_ref().and_then(|_| status(helper).ok()?.trial);
    // The last moment at which Ctrl-C needs no undo: sudo may not ask for a password.
    interrupt::check()?;
    let cannot = |source| {
        Error::refused(format!("cannot run `{label}`; nothing changed")).with_source(source)
    };
    let lost = |source| {
        let message = "cannot follow the switch, which goes on by itself";
        Error::new(exit::PENDING, message)
            .with_source(source)
            .with_see("belay status")
    };
    let ran = match live {
        Some(live) => {
            let child = command.arg("--entries").spawn().map_err(cannot)?;
            let live = Arc::new(Mutex::new(live));
            let before = before.as_ref().map(|trial| trial.id.as_str());
            watch(child, helper, before, &live).map_err(lost)?
        }
        None => {
            let child = command.spawn().map_err(cannot)?;
            let output = child.wait_with_output().map_err(lost)?;
            Ran {
                code: output.status.code().unwrap_or(exit::NEEDS_HUMAN),
                report: Report::last_in(&String::from_utf8_lossy(&output.stdout)).map(harmless),
                ..Ran::default()
            }
        }
    };
    let silent = ran.report.is_none() && ran.took.is_none();
    if silent && label == "sudo" && ran.code == exit::FAILED {
        // The helper never exits 1 without a report, so this is sudo's own refusal.
        interrupt::check()?;
        return Err(
            Error::refused("sudo did not run the switch; nothing changed")
                .with_hint(format!("to try again: {again}")),
        );
    }
    Ok(ran)
}

/// Draws the row from the first line on, because before that sudo may ask for a password. `before` is the
/// last trial that ran before this call.
fn watch(
    mut child: Child,
    helper: &Path,
    before: Option<&str>,
    live: &Arc<Mutex<Live>>,
) -> std::io::Result<Ran> {
    let mut stdout = child.stdout.take();
    let ended = AtomicBool::new(false);
    let mut report = None;
    let mut began: Option<(Instant, Step)> = None;
    let status = std::thread::scope(|scope| {
        let waited = scope.spawn(|| {
            let status = child.wait();
            ended.store(true, Ordering::Release);
            status
        });
        let mut read = Ok(());
        if let Some(stdout) = &mut stdout {
            read = child::drain_lines(stdout, &ended, |line| {
                if began.is_none() {
                    began = Some((Instant::now(), draw(live)));
                    if matches!(locked(live).wait, Wait::Trial { .. }) {
                        scope.spawn(|| follow(helper, before, live, &ended));
                    }
                }
                if let Some(entry) = Entry::parse(line) {
                    let activation = &mut locked(live).activation;
                    activation.back_first |=
                        entry.from == From::Rollback && !interrupt::interrupted();
                    activation.take(&entry);
                } else if let Some(now) = Report::last_in(line).map(harmless) {
                    if now.result == ResultKind::NeedsReboot {
                        // Not the last one: the helper keeps the system for the next boot now.
                        locked(live).wait = Wait::NextBoot;
                    } else {
                        report = Some(now);
                    }
                }
            });
        }
        // The helper ends when nobody reads what it says.
        drop(stdout.take());
        let status = child::joined(waited);
        read.and(status)
    })?;
    let took = began.map(|(started, step)| {
        let took = started.elapsed();
        drop(step);
        took
    });
    let activation = std::mem::take(&mut locked(live).activation);
    Ok(Ran {
        code: status.code().unwrap_or(exit::NEEDS_HUMAN),
        report,
        activation: Some(activation),
        took,
    })
}

fn locked(live: &Mutex<Live>) -> std::sync::MutexGuard<'_, Live> {
    live.lock().unwrap_or_else(PoisonError::into_inner)
}

fn draw(live: &Arc<Mutex<Live>>) -> Step {
    let live = Arc::clone(live);
    Step::drawing(move |seconds| {
        locked(&live).row(seconds, interrupt::interrupted(), ui::terminal_width())
    })
}

/// Reads the state of the trial that started after the one `before`, until the helper `ended`. A state
/// that cannot be read leaves the row to what the activation says.
fn follow(helper: &Path, before: Option<&str>, live: &Mutex<Live>, ended: &AtomicBool) {
    let mut looked: Option<Instant> = None;
    while !ended.load(Ordering::Acquire) {
        if looked.is_none_or(|at| at.elapsed() >= LOOK) {
            looked = Some(Instant::now());
            let trial = status(helper).ok().and_then(|report| report.trial);
            if let Some(trial) = trial.filter(|trial| Some(trial.id.as_str()) != before) {
                locked(live).trial = Some(trial);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The installed `belay-host` beside this program. Root runs it, so it must be one that only Nix
/// can write.
pub fn installed() -> Result<PathBuf> {
    let own = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|source| Error::failed("cannot find belay's own path").with_source(source))?;
    let helper = own.with_file_name("belay-host");
    if !own.starts_with("/nix/store") || !helper.exists() {
        return Err(Error::refused(format!(
            "switching this machine needs a belay from the Nix store; this one is {}",
            own.display()
        )));
    }
    Ok(helper)
}

/// This machine's state, from the installed engine.
pub fn status(helper: &Path) -> Result<Report> {
    let output = Command::new(helper)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .output()
        .map_err(|source| {
            Error::failed(format!("cannot run {}", helper.display())).with_source(source)
        })?;
    let report = Report::last_in(&String::from_utf8_lossy(&output.stdout)).map(harmless);
    report.ok_or_else(|| {
        Error::failed(format!(
            "cannot read this machine's state: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str =
        r#"{"protocol":1,"engine":"1","result":"ok","boot_id":"b","running":"/r","booted":"/r"}"#;

    /// Watches a shell script in the place of the helper.
    fn watched(script: &str) -> (Ran, Wait) {
        let child = Command::new("sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let live = Arc::new(Mutex::new(Live::new(
            Wait::Trial { undoes: true },
            "/r".to_string(),
        )));
        let ran = watch(child, Path::new("/no/helper"), None, &live).unwrap();
        let wait = locked(&live).wait;
        (ran, wait)
    }

    #[test]
    fn a_line_that_journalctl_did_not_end_costs_no_report() {
        let (ran, _) = watched(&format!(
            r#"echo; printf '{{"MESSAGE":"hal'; printf '\n%s\n' '{REPORT}'; exit 1"#
        ));
        assert_eq!(ran.code, 1);
        assert!(ran.report.is_some());
        assert!(ran.took.is_some(), "sudo let it run");
    }

    #[test]
    fn a_way_back_that_nobody_here_asked_for_is_known() {
        let line = |unit| format!(r#"{{"MESSAGE":"a","_PID":"9","_SYSTEMD_UNIT":"{unit}"}}"#);
        let back_first = |unit| {
            let (ran, _) = watched(&format!("echo '{}'; exit 1", line(unit)));
            ran.activation.unwrap().back_first
        };
        assert!(back_first("belay-rollback-T.service"));
        assert!(!back_first("belay-trial-T.service"));
    }

    #[test]
    fn what_never_said_a_word_never_ran() {
        let (ran, _) = watched("exit 1");
        assert!(ran.report.is_none() && ran.took.is_none(), "{ran:?}");
    }

    #[test]
    fn a_system_for_the_next_boot_is_not_on_trial_any_more() {
        let reboot = REPORT.replace(r#""ok""#, r#""needs-reboot""#);
        let (ran, wait) = watched(&format!("echo '{reboot}'; exit 4"));
        assert_eq!(wait, Wait::NextBoot);
        assert!(ran.report.is_none(), "only the last one tells the ending");
        let (ran, _) = watched(&format!("echo '{reboot}'; echo '{REPORT}'; exit 0"));
        assert_eq!(ran.report.unwrap().result, ResultKind::Ok);
    }
}
