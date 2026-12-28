//! `belay-host boot-check`, run as `belay-boot-check.service` on every boot: clears one-time
//! entries, judges the booted system's checks, commits a staged system that passed, and falls back
//! once to the old default when a staged system failed. Also `belay-host restart`, the protected
//! reboot into a staged or owed system.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use belay_host::Error;
use belay_host::boot::{
    self, BOOT_CHECK_FILE, FAILED_FILE, FailedBoot, LoaderKind, PLAN_FILE, Plan, STAGED_FILE,
    Staged,
};
use belay_host::checks::CheckSample;
use belay_host::config::BelayConfig;
use belay_host::decide::{Activation, Observations, next_window, stable_for};
use belay_protocol::{BootCheckReport, BootCheckState, Protection, Report, ResultKind, exit};

use crate::{Failure, loader, report, systemd, worker};

const ROUND: Duration = Duration::from_secs(2);
const BOOT_CHECK_UNIT: &str = "belay-boot-check.service";
/// Names the staged system the fallback reboot was for, so a second failure does not loop.
const FALLBACK_MARKER: &str = "/var/lib/belay/fallback-reboot";

/// Set when `restart` proved a kexec image is loaded, so `main` kexecs instead of rebooting.
static KEXEC: AtomicBool = AtomicBool::new(false);

fn record(state: BootCheckState, checks: &[CheckSample]) {
    let report = BootCheckReport {
        state,
        checks: checks.iter().map(CheckSample::report).collect(),
    };
    if let Err(error) = boot::write_record(BOOT_CHECK_FILE, &report) {
        eprintln!("belay-host: {error}");
    }
}

/// This boot's boot check, for reports: `pending` while its unit has yet to write a verdict,
/// `none` when it will not run.
pub fn report() -> BootCheckReport {
    if let Ok(Some(report)) = boot::read_record(BOOT_CHECK_FILE) {
        return report;
    }
    let pending = systemd::show(BOOT_CHECK_UNIT, &boot::BOOT_CHECK_UNIT_PROPERTIES)
        .is_ok_and(|properties| boot::boot_check_unit_pending(&properties));
    BootCheckReport {
        state: if pending {
            BootCheckState::Pending
        } else {
            BootCheckState::None
        },
        checks: Vec::new(),
    }
}

/// `belay-host boot-check`; exits 1 when the checks failed, so `boot-complete.target` is not
/// reached. It judges each boot once: started again in the same boot (a switch starts a failed
/// unit again), it repeats its verdict and changes nothing.
pub fn boot_check(toplevel: &Path) -> Result<i32, Error> {
    let earlier: Option<BootCheckReport> = boot::read_record(BOOT_CHECK_FILE)?;
    if let Some(code) = earlier.and_then(|report| boot::settled_exit(report.state)) {
        println!("this boot was judged already; its verdict stands");
        return Ok(code);
    }
    record(BootCheckState::Pending, &[]);
    let config = BelayConfig::read(toplevel)?;
    let kind = config.boot_loader.kind;
    let booted = loader::booted();
    let boot_id = systemd::boot_id()?;
    let mut staged: Option<Staged> = boot::read_record(STAGED_FILE)?;
    let cleared = match loader::clear(kind) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("belay-host: cannot clear the one-time boot entry: {error}");
            false
        }
    };
    if cleared
        && let Some(staged) = staged
            .as_mut()
            .filter(|s| s.armed && s.protection != Protection::Counting)
    {
        staged.armed = false;
        loader::write_staged(staged)?;
    }
    if kind == LoaderKind::SystemdBoot && note_given_up(staged.as_ref(), &booted, &boot_id)? {
        staged = None;
    }
    let pending: Vec<String> = systemd::pending()?
        .into_iter()
        .filter(|line| !line.contains("belay-boot-check.service"))
        .collect();
    if !pending.is_empty() {
        println!("a belay trial is pending; skipping the boot check");
        record(BootCheckState::Skipped, &[]);
        return Ok(exit::OK);
    }
    let (passed, checks) = judge(&config);
    let trial = staged
        .filter(|staged| staged.system == booted)
        .or_else(|| cut_short(&booted));
    if passed {
        boot::remove_record(FALLBACK_MARKER)?;
        let failed: Option<FailedBoot> = boot::read_record(FAILED_FILE)?;
        if failed.is_some_and(|failed| failed.system == booted) {
            boot::remove_record(FAILED_FILE)?;
        }
        // The verdict is written after the commit, so a reader that sees it sees the new default.
        if let Some(staged) = trial
            && let Err(error) = commit(&staged, kind)
        {
            record(BootCheckState::Failed, &checks);
            return Err(error);
        }
        record(BootCheckState::Passed, &checks);
        return Ok(exit::OK);
    }
    record(BootCheckState::Failed, &checks);
    let failing: Vec<String> = checks
        .iter()
        .filter(|check| !check.passed())
        .map(|check| check.name.clone())
        .collect();
    let message = format!("checks not passing: {}", failing.join(", "));
    eprintln!("belay-host: the boot check failed: {message}");
    if let Some(staged) = trial {
        fall_back(&staged, kind, &boot_id, &message)?;
    }
    Ok(exit::FAILED)
}

/// Samples the required checks every round until all have kept passing for `stableSeconds`, or until
/// `bootCheck.timeout`, which also ends the wait for a check that hangs. Units that failed meanwhile
/// are only logged.
fn judge(config: &BelayConfig) -> (bool, Vec<CheckSample>) {
    let deadline = Instant::now() + Duration::from_secs(config.boot_check_timeout);
    let required = config.required_checks();
    let mut window = None;
    loop {
        let round = Instant::now();
        let (checks, _) = worker::sample(&required, None, Some(deadline));
        let observations = Observations {
            activation: Activation::Exited(0),
            checks,
            new_failed_units: Some(Vec::new()),
            now_mono: systemd::monotonic_now(),
        };
        window = next_window(window.as_ref(), &observations);
        let stable = window.as_ref().is_some_and(|window| {
            stable_for(window, observations.now_mono).as_secs() >= config.stable_seconds
        });
        if stable || Instant::now() >= deadline {
            match systemd::failed_units() {
                Ok(failed) if failed.is_empty() => {}
                Ok(failed) => eprintln!(
                    "belay-host: failed units (a warning): {}",
                    failed.join(", ")
                ),
                Err(error) => eprintln!("belay-host: {error}; failed units are not known"),
            }
            return (stable, observations.checks);
        }
        record(BootCheckState::Pending, &observations.checks);
        std::thread::sleep(ROUND.saturating_sub(round.elapsed()));
    }
}

/// The trial of a booted system whose install did not get to its staged record.
fn cut_short(booted: &str) -> Option<Staged> {
    let plan: Option<Plan> = boot::read_record(PLAN_FILE).unwrap_or_else(|error| {
        eprintln!("belay-host: {error}; {booted} is not taken for a system on trial");
        None
    });
    plan?.cut_short(booted, loader::profile_target(Path::new(booted)))
}

/// A staged system passed its boot check: it becomes the boot default. Under `counting`,
/// `systemd-bless-boot` marks it good once `boot-complete.target` is reached.
fn commit(staged: &Staged, kind: LoaderKind) -> Result<(), Error> {
    // Another system's plan says that it is on trial, should it boot after all.
    let mut plan = boot::read_record(PLAN_FILE)?.filter(|plan: &Plan| plan.system == staged.system);
    if staged.protection != Protection::Counting {
        let proof = loader::commit(&staged.system, &staged.target, kind, &[])?;
        println!("committed {}: {}", staged.system, proof.join("; "));
        if let Some(plan) = plan.as_mut() {
            plan.boot.proof = proof;
        }
    }
    loader::remove_staged()?;
    // Why the host runs this system stays known.
    let failed: Option<FailedBoot> = boot::read_record(FAILED_FILE)?;
    if failed.is_some_and(|failed| !failed.led_to(&staged.system)) {
        boot::remove_record(FAILED_FILE)?;
    }
    if let Some(plan) = plan.as_mut() {
        plan.boot.staged = None;
        plan.boot.armed = false;
        boot::write_record(PLAN_FILE, plan)?;
    }
    // SAFETY: sync has no preconditions.
    unsafe { libc::sync() };
    Ok(())
}

/// Records that systemd-boot gave up on the system it should start and started this one, unless that
/// is known already or something newer is staged. Such a system never got as far as a verdict, or was
/// not staged because its boot inputs were the same. Returns whether it forgot the staged system.
fn note_given_up(staged: Option<&Staged>, booted: &str, boot_id: &str) -> Result<bool, Error> {
    let (system, entry) = match loader::given_up() {
        Ok(Some(given_up)) => given_up,
        Ok(None) => return Ok(false),
        Err(error) => {
            eprintln!("belay-host: cannot read the boot entries' tries: {error}");
            return Ok(false);
        }
    };
    let known = match staged {
        Some(staged) => staged.system != system,
        None => boot::read_record::<FailedBoot>(FAILED_FILE)?
            .is_some_and(|failed| failed.system == system),
    };
    if system == booted || known {
        return Ok(false);
    }
    let message = format!("its boot entry {entry} has no tries left");
    eprintln!("belay-host: {system} failed: {message}");
    record_failure(&FailedBoot {
        target: loader::profile_target(Path::new(&system)),
        system,
        previous: booted.to_string(),
        boot_id: boot_id.to_string(),
        message,
    })?;
    Ok(true)
}

/// Records a failed boot trial, and forgets the plan to boot that system and the staged record. When its
/// install was cut short, the record is that of an earlier system. It stays if the host falls back to that
/// one, which is still on trial.
fn record_failure(failed: &FailedBoot) -> Result<(), Error> {
    boot::write_record(FAILED_FILE, failed)?;
    boot::remove_record(PLAN_FILE)?;
    if loader::staged().is_some_and(|staged| failed.led_to(&staged.system)) {
        return Ok(());
    }
    loader::remove_staged()
}

/// A staged system failed its boot check: once, and only when the proof holds, reboot into the
/// system the boot loader starts instead. `counting` marks the entry bad first.
fn fall_back(staged: &Staged, kind: LoaderKind, boot_id: &str, message: &str) -> Result<(), Error> {
    if staged.protection == Protection::Counting {
        let bless = "/run/current-system/systemd/lib/systemd/systemd-bless-boot";
        if let Err(error) = systemd::run(bless, &["bad"]) {
            eprintln!("belay-host: {error}");
        }
    }
    if let Err(error) = loader::clear(kind) {
        eprintln!("belay-host: cannot clear the one-time boot entry: {error}");
    }
    let way_back = way_back(staged, kind);
    record_failure(&FailedBoot {
        system: staged.system.clone(),
        target: staged.target.clone(),
        previous: way_back
            .as_ref()
            .map_or(&staged.system, |(previous, _)| previous)
            .clone(),
        boot_id: boot_id.to_string(),
        message: message.to_string(),
    })?;
    match way_back {
        Ok((previous, proof)) => {
            boot::write_record(FALLBACK_MARKER, &staged.system)?;
            eprintln!(
                "belay-host: {proof}; rebooting once into {previous} after {} failed its boot check",
                staged.system
            );
            systemd::run("systemctl", &["reboot"]).map(drop)
        }
        Err(why) => {
            eprintln!("belay-host: not rebooting: {why}");
            Ok(())
        }
    }
}

/// The system a reboot starts instead of the failed one, with the proof; or why the host stays.
fn way_back(staged: &Staged, kind: LoaderKind) -> Result<(String, String), String> {
    let marker: Option<String> =
        boot::read_record(FALLBACK_MARKER).map_err(|error| error.to_string())?;
    if marker.as_deref() == Some(staged.system.as_str()) {
        return Err(format!("already rebooted once for {}", staged.system));
    }
    if staged.protection == Protection::Counting {
        // systemd-boot skips an entry marked bad and starts the newest one that is not, which need
        // not be the one that was booted when this system was staged.
        let entry = loader::exhausted_entry(&staged.system)
            .map_err(|error| error.to_string())?
            .ok_or("the failed entry could not be marked bad")?;
        let previous = loader::default_system(kind)
            .map_err(|error| error.to_string())?
            .unwrap_or_else(|| staged.previous.clone());
        return if previous == staged.system {
            Err("the boot loader has no other entry to start".to_string())
        } else {
            Ok((previous, format!("the failed entry {entry} is marked bad")))
        };
    }
    if let Ok(Some(entry)) = loader::armed(kind) {
        return Err(format!("a one-time entry is still armed ({entry})"));
    }
    let back = match staged.protection {
        // `kexec` leaves the loader as it was, so its default may be a system that is untested too.
        Protection::Kexec => loader::fallback(kind, &staged.system, &staged.previous),
        _ => staged.default.clone(),
    };
    let proof = loader::prove_default(kind, &back)?;
    Ok((back, proof))
}

/// `belay-host restart`: proves where the next boot lands, then the caller reboots (or kexecs).
pub fn restart() -> Result<(Report, i32), Failure> {
    if !systemd::is_root() {
        return Err(Failure::Refused("restarting needs root".into()));
    }
    let pending = systemd::pending()?;
    if !pending.is_empty() {
        return Err(Failure::Refused(format!(
            "a belay trial or boot check is running:\n  {}",
            pending.join("\n  ")
        )));
    }
    let mut report = report::host(ResultKind::Ok)?;
    let staged: Option<Staged> = boot::read_record(STAGED_FILE)?;
    let needed = report
        .restart
        .as_ref()
        .is_some_and(|restart| restart.needed);
    if staged.is_none() && !needed {
        return Err(Failure::RefusedWith(
            Box::new(report),
            "nothing to restart into: no staged system and no restart needed".into(),
        ));
    }
    let running = crate::trial::running()?;
    let kind = BelayConfig::read(Path::new(&running))?.boot_loader.kind;
    let mut proof = Vec::new();
    let fail = |why: String| {
        Failure::Error(Error::Command {
            command: "belay-host restart".into(),
            message: format!("not restarting: {why}"),
        })
    };
    match &staged {
        Some(staged) if staged.default.is_empty() => {
            return Err(fail(format!(
                "belay could not keep a tested system as the boot default when it staged {}; \
                 deploy it again",
                staged.system
            )));
        }
        Some(staged) => match staged.protection {
            Protection::Oneshot | Protection::GrubReboot => {
                proof.push(loader::prove_default(kind, &staged.default).map_err(fail)?);
                // Arms the entry again unless it is armed for the staged system; a restart that
                // cannot arm it is not protected, so it is refused.
                let line = loader::rearm(kind, &staged.system, &staged.default).map_err(|error| {
                    Failure::RefusedWith(
                        Box::new(report.clone()),
                        format!(
                            "not restarting: {} is staged, but its one-time boot entry cannot be \
                             armed, so the restart would not be protected: {error}",
                            staged.system
                        ),
                    )
                })?;
                proof.push(line);
            }
            Protection::Counting => {
                proof.push(loader::prove_default(kind, &staged.system).map_err(fail)?);
                proof.push("its boot entry counts its tries".into());
            }
            Protection::Kexec => {
                proof.push(loader::prove_default(kind, &staged.default).map_err(fail)?);
                proof.push(loader::load_kexec(&staged.system)?);
                KEXEC.store(true, Ordering::SeqCst);
            }
            other => return Err(fail(format!("staged with {}", boot::name(other)))),
        },
        None => {
            let expected = report.boot_default.clone().unwrap_or_default();
            loader::clear(kind)?;
            proof.push(loader::prove_default(kind, &expected).map_err(fail)?);
        }
    }
    if let Some(boot) = report.boot.as_mut() {
        boot.proof = proof;
    }
    Ok((report, exit::OK))
}

/// Reboots, or kexecs into the image `restart` loaded.
pub fn reboot_now() -> i32 {
    let verb = if KEXEC.load(Ordering::SeqCst) {
        "kexec"
    } else {
        "reboot"
    };
    match systemd::run("systemctl", &[verb]) {
        Ok(_) => exit::OK,
        Err(error) => {
            eprintln!("belay-host: {error}");
            exit::NEEDS_HUMAN
        }
    }
}
