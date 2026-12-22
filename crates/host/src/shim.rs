//! `belay-host shim ACTION [ARGS]`: what `<toplevel>/bin/switch-to-configuration` runs under
//! `belay.shim.enable`. `switch` and `test` become trials that the caller waits for, as it waits
//! for the real program, and `boot` of a changed system is kept for the next boot by the engine.
//! The real `switch` and `boot` install the boot loader first, so they run only where no trial can
//! (without root, or without systemd as PID 1), and `boot` also for the system that runs and boots
//! next already. Every other action runs the real program, `switch-to-configuration-direct`,
//! unchanged.
//!
//! The shim starts nothing that must outlive it: the trial runs in its own units, so a caller
//! wrapped in `systemd-run --wait --collect` (nh, clan, nixos-rebuild) may be killed and the trial
//! still settles. The shim only waits and relays the trial's journal.

use std::ffi::OsString;
use std::fs;
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use belay_host::Error;
use belay_host::config::BelayConfig;
use belay_host::outcome::{self, TrialFiles};
use belay_host::state::TrialState;
use belay_protocol::{Goal, Phase, RefusalReason, ResultKind, exit, units};

use crate::trial::{self, StartOptions, TrialDir, read_optional};
use crate::worker::ACTIVATION_FILE;
use crate::{Failure, systemd};

/// The real `switch-to-configuration`, moved aside by `nix/engine.nix`.
const DIRECT: &str = "bin/switch-to-configuration-direct";

/// What the shim does with an action before it asks systemd anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Run the real program unchanged.
    Direct,
    /// `boot`, after the pending-trial refusal.
    Boot,
    /// A trial with this goal, unless [`switch_step`] says otherwise.
    Trial(Goal),
}

/// `dry-activate`, `check` and unknown actions change nothing a trial guards; without root the
/// real program prints its own error; without systemd as PID 1 (a chroot or an installer) there
/// is no trial to run.
fn first_step(action: Option<&str>, root: bool, systemd_runs: bool) -> Step {
    let step = match action {
        Some("switch") => Step::Trial(Goal::Switch),
        Some("test") => Step::Trial(Goal::Test),
        Some("boot") => Step::Boot,
        _ => return Step::Direct,
    };
    if root && systemd_runs {
        step
    } else {
        Step::Direct
    }
}

/// What the shim does with a `switch` or `test` once it knows the systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwitchStep {
    /// A trial, which the engine may also find unchanged.
    Trial,
    /// Keep the new system for the next boot and ask for a reboot (exit 100).
    NextBoot,
    /// The new system runs and is staged for the next boot already.
    Nothing,
    /// The real program, which installs nothing for this action.
    Direct,
}

/// A changed init interface activates nothing: a `switch` keeps the new system for the next boot,
/// staged when the protection defers, where the real program would install it as the default;
/// a `test` installs nothing, so the real program answers it. A `switch` to the running system
/// that is staged already changes nothing.
fn switch_step(goal: Goal, init_interface_changed: bool, running_and_staged: bool) -> SwitchStep {
    match (goal, init_interface_changed) {
        (Goal::Switch, true) => SwitchStep::NextBoot,
        (_, true) => SwitchStep::Direct,
        (Goal::Switch, false) if running_and_staged => SwitchStep::Nothing,
        _ => SwitchStep::Trial,
    }
}

/// The caller's exit status, in `switch-to-configuration`'s terms: 0 kept, or awaiting its
/// confirm; the activation's own status when it failed and was rolled back cleanly; 4 when a
/// health check failed or the rollback was not clean; 1 refused; 100 the init interface changed.
fn exit_code(state: &TrialState, files: &TrialFiles, activation: Option<&str>) -> i32 {
    match outcome::phase(state, files) {
        Phase::AwaitingConfirm => exit::OK,
        Phase::Confirmed => files.confirm.as_ref().map_or(exit::OK, |c| c.exit),
        Phase::RolledBack => match &state.refusal {
            Some(refusal) if refusal.reason == RefusalReason::InitInterface => exit::NEEDS_REBOOT,
            Some(_) => exit::FAILED,
            None if !files.rollback.as_ref().is_some_and(|r| r.clean()) => exit::NEEDS_HUMAN,
            None => match activation.and_then(|text| text.trim().parse::<i32>().ok()) {
                Some(code) if code != exit::OK => code,
                // A health check failed, or the activation was killed at its timeout.
                _ => exit::NEEDS_HUMAN,
            },
        },
        _ => exit::NEEDS_HUMAN,
    }
}

/// `belay-host shim ACTION [ARGS]`; returns the exit status for the caller.
pub fn run(args: &[String]) -> i32 {
    let failure = match shim(args) {
        Ok(code) => return code,
        Err(failure) => failure,
    };
    match failure {
        Failure::Usage(message) | Failure::Refused(message) => {
            eprintln!("belay: {message}");
            exit::FAILED
        }
        Failure::RefusedWith(report, message) => {
            eprintln!("belay: {message}");
            if let Some(refusal) = report.refusal {
                eprintln!("{}", refusal.output);
            }
            exit::FAILED
        }
        Failure::Error(error) => {
            eprintln!("belay: {error}");
            exit::NEEDS_HUMAN
        }
    }
}

struct Shim<'a> {
    toplevel: PathBuf,
    args: &'a [String],
    /// PATH as the caller set it, for the real program.
    caller_path: Option<OsString>,
}

impl Shim<'_> {
    /// Replaces this process with the real program and the caller's arguments and environment.
    fn direct(&self) -> Failure {
        let program = self.toplevel.join(DIRECT);
        let mut command = Command::new(&program);
        command
            .args(self.args)
            .env_remove("BELAY_TOPLEVEL")
            .env_remove("BELAY_ENGINE_PATH");
        match &self.caller_path {
            Some(path) => command.env("PATH", path),
            None => command.env_remove("PATH"),
        };
        let source = command.exec();
        Error::Command {
            command: program.display().to_string(),
            message: format!("cannot run: {source}"),
        }
        .into()
    }
}

fn shim(args: &[String]) -> Result<i32, Failure> {
    let toplevel = crate::toplevel()?;
    let toplevel = fs::canonicalize(&toplevel).map_err(Error::io("resolve", &toplevel))?;
    let shim = Shim {
        toplevel,
        args,
        caller_path: std::env::var_os("PATH"),
    };
    let action = args.first().map(String::as_str);
    let goal = match first_step(action, systemd::is_root(), systemd_runs()) {
        Step::Direct => return Err(shim.direct()),
        Step::Boot => None,
        Step::Trial(goal) => Some(goal),
    };
    use_engine_path(shim.caller_path.as_ref());

    let pending = systemd::pending()?;
    if !pending.is_empty() {
        eprintln!(
            "belay: refusing {}: a belay trial is pending:\n  {}\nWait for it to settle, confirm \
             it (belay-host confirm --id ID) or roll it back (belay-host rollback); {} bypasses belay.",
            action.unwrap_or_default(),
            pending.join("\n  "),
            shim.toplevel.join(DIRECT).display()
        );
        return Ok(exit::FAILED);
    }
    // `boot` keeps a changed system for the next boot without activating it.
    let Some(goal) = goal else {
        if let Some(code) = crate::loader::shim_boot(&shim.toplevel)? {
            return Ok(code);
        }
        return Err(shim.direct());
    };

    let new = shim.toplevel.to_string_lossy().into_owned();
    let interface = |toplevel: &Path| -> Result<String, Error> {
        Ok(read_optional(&toplevel.join("init-interface-version"))?.unwrap_or_default())
    };
    let interface_changed =
        interface(Path::new("/run/current-system"))? != interface(&shim.toplevel)?;
    let running_and_staged = trial::running()? == new
        && crate::loader::staged().is_some_and(|staged| staged.system == new);
    match switch_step(goal, interface_changed, running_and_staged) {
        SwitchStep::Trial => {}
        SwitchStep::NextBoot => return next_boot(&shim.toplevel),
        SwitchStep::Nothing => {
            eprintln!("belay: {new} already runs and is staged for the next boot; nothing to do");
            return Ok(exit::OK);
        }
        SwitchStep::Direct => return Err(shim.direct()),
    }

    let confirm = BelayConfig::read(&shim.toplevel)?.shim_confirm;
    let (start_from, specialisation) = match trial::parent_of(&shim.toplevel) {
        Some((parent, name)) => (parent, Some(name)),
        None => (shim.toplevel.clone(), None),
    };
    let options = StartOptions {
        confirm,
        goal,
        specialisation,
        timeout: None,
        wait: false,
    };
    let (report, _) = trial::start(&start_from, &options)?;
    match report.result {
        ResultKind::Started | ResultKind::Unconfirmed => {}
        ResultKind::Unchanged => {
            eprintln!("belay: {new} already runs; nothing to try");
            return Ok(exit::OK);
        }
        // The init interface changed after the shim looked.
        ResultKind::NeedsReboot => return next_boot(&shim.toplevel),
        _ => {
            if let Some(refusal) = &report.refusal {
                eprintln!("{}", refusal.output);
            }
            eprintln!(
                "belay: the trial was refused ({}); nothing changed",
                crate::name(&report.refusal.map(|r| r.reason))
            );
            return Ok(exit::FAILED);
        }
    }
    let Some(started) = report.trial else {
        return Err(Error::Command {
            command: "belay-host start".into(),
            message: format!("reported {} without a trial", crate::name(&report.result)),
        }
        .into());
    };
    eprintln!(
        "belay: trial {}: {} -> {}, confirmed by {}",
        started.id,
        started.old,
        started.new,
        crate::name(&started.confirm)
    );
    let dir = TrialDir::new(&started.id);
    let relay = follow_journal(&started.id);
    let settled = dir.wait();
    stop_following(relay);
    let (state, files) = settled?;
    let activation = read_optional(&dir.file(ACTIVATION_FILE))?;
    let code = exit_code(&state, &files, activation.as_deref());
    explain(&state, &files);
    Ok(code)
}

/// A `switch` whose init interface changed: nothing is activated, and the new system is kept for
/// the next boot as `boot` would keep it. Exit 100, as the real program asks for a reboot.
fn next_boot(toplevel: &Path) -> Result<i32, Failure> {
    let new = toplevel.to_string_lossy().into_owned();
    let kept = crate::loader::keep(
        &new,
        &crate::loader::profile_target(toplevel),
        &trial::recorded_environment(),
        crate::loader::Activated::No,
    )?;
    crate::loader::tell_kept(&new, &kept);
    eprintln!(
        "belay: nothing was activated: {new} has another init interface, so it runs only after \
         a reboot"
    );
    Ok(exit::NEEDS_REBOOT)
}

/// systemd runs as PID 1 of this root: its runtime directory exists, and PID 1's root is ours.
fn systemd_runs() -> bool {
    let same_root = match (fs::metadata("/proc/1/root"), fs::metadata("/")) {
        (Ok(pid1), Ok(ours)) => pid1.dev() == ours.dev() && pid1.ino() == ours.ino(),
        _ => false,
    };
    same_root && Path::new("/run/systemd/system").is_dir()
}

/// The engine runs systemctl, systemd-run, journalctl and nix-env of the new system.
fn use_engine_path(caller_path: Option<&OsString>) {
    let Some(engine) = std::env::var_os("BELAY_ENGINE_PATH") else {
        return;
    };
    let mut path = engine;
    if let Some(caller) = caller_path.filter(|caller| !caller.is_empty()) {
        path.push(":");
        path.push(caller);
    }
    // SAFETY: the shim has started no threads yet, so nothing reads the environment concurrently.
    unsafe { std::env::set_var("PATH", path) };
}

/// Relays the trial's units' journal (worker, hooks, confirm, rollback) to stderr, from its start.
fn follow_journal(id: &str) -> Option<Child> {
    let stderr = match std::io::stderr().as_fd().try_clone_to_owned() {
        Ok(fd) => fd,
        Err(error) => {
            eprintln!("belay: cannot relay the trial's journal: {error}");
            return None;
        }
    };
    let spawned = Command::new("journalctl")
        .args([
            "--follow",
            "--lines=all",
            "--output=cat",
            "--no-pager",
            "--quiet",
            &format!("--unit=belay-*{id}*"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(stderr))
        .spawn();
    match spawned {
        Ok(child) => Some(child),
        Err(error) => {
            eprintln!("belay: cannot relay the trial's journal: journalctl: {error}");
            None
        }
    }
}

/// Lets the relay catch up with what the units logged last, then ends it.
fn stop_following(relay: Option<Child>) {
    let Some(mut relay) = relay else {
        return;
    };
    if let Err(error) = Command::new("journalctl")
        .arg("--sync")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
    {
        eprintln!("belay: journalctl --sync: {error}");
    }
    std::thread::sleep(Duration::from_millis(500));
    // kill() fails only when journalctl already exited, which needs no action.
    let _ = relay.kill();
    let _ = relay.wait();
}

/// One line on how the trial ended, and what to do when it needs someone.
fn explain(state: &TrialState, files: &TrialFiles) {
    let id = &state.id;
    if let Some(message) = files
        .confirm
        .as_ref()
        .and_then(|c| c.message.clone())
        .or_else(|| state.message.clone())
    {
        eprintln!("belay: {message}");
    }
    match outcome::phase(state, files) {
        Phase::AwaitingConfirm => {
            let seconds = systemd::seconds_left(&units::rollback_confirm_timer(id))
                .map_or_else(String::new, |s| format!(" within {s} s"));
            let host = fs::read_to_string("/proc/sys/kernel/hostname")
                .map(|name| name.trim().to_string())
                .unwrap_or_else(|_| "HOST".into());
            eprintln!(
                "belay: trial {id} is healthy and awaits its confirm{seconds}; otherwise it rolls \
                 back. Confirm over a new connection:\n  ssh -o ControlMaster=no -o \
                 ControlPath=none {host} sudo {}/bin/belay-host confirm --id {id}",
                state.new
            );
        }
        Phase::Confirmed => eprintln!("belay: trial {id} kept {}", state.new),
        Phase::RolledBack if state.refusal.is_some() => {
            if let Some(refusal) = &state.refusal {
                eprintln!(
                    "belay: trial {id} refused ({}); nothing was activated:\n{}",
                    crate::name(&refusal.reason),
                    refusal.output
                );
            }
        }
        Phase::RolledBack => match &files.rollback {
            Some(record) if record.clean() => {
                eprintln!("belay: trial {id} rolled back to {}", state.old);
            }
            record => eprintln!(
                "belay: trial {id} was rolled back to {}, but not cleanly (exit {:?}, failed \
                 units: {:?}); check the host with belay-host status",
                state.old,
                record.as_ref().and_then(|r| r.exit),
                record
                    .as_ref()
                    .map(|r| r.failed_units.clone())
                    .unwrap_or_default()
            ),
        },
        phase => eprintln!("belay: trial {id} is {}", crate::name(&phase)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use belay_host::config::FailedUnits;
    use belay_host::outcome::{ConfirmRecord, RollbackRecord};
    use belay_host::state::STATE_VERSION;
    use belay_protocol::{ConfirmMode, DecisionLink, Refusal};

    #[test]
    fn switch_and_test_are_trials_and_everything_else_runs_the_real_program() {
        assert_eq!(
            first_step(Some("switch"), true, true),
            Step::Trial(Goal::Switch)
        );
        assert_eq!(
            first_step(Some("test"), true, true),
            Step::Trial(Goal::Test)
        );
        assert_eq!(first_step(Some("boot"), true, true), Step::Boot);
        for action in [Some("dry-activate"), Some("check"), Some("bogus"), None] {
            assert_eq!(first_step(action, true, true), Step::Direct, "{action:?}");
        }
        for action in ["switch", "test", "boot"] {
            // Not root: the real program prints its own error.
            assert_eq!(first_step(Some(action), false, true), Step::Direct);
            // A chroot or an installer: no systemd to run a trial.
            assert_eq!(first_step(Some(action), true, false), Step::Direct);
        }
    }

    #[test]
    fn a_switch_never_hands_the_boot_loader_to_the_real_program() {
        use SwitchStep::*;
        // A changed init interface activates nothing: a switch is kept for the next boot (staged
        // when the protection defers), and only a test, which installs nothing, runs directly.
        assert_eq!(switch_step(Goal::Switch, true, false), NextBoot);
        assert_eq!(switch_step(Goal::Switch, true, true), NextBoot);
        assert_eq!(switch_step(Goal::Test, true, false), Direct);
        // The running system that is already staged: nothing to do.
        assert_eq!(switch_step(Goal::Switch, false, true), Nothing);
        // Everything else is a trial; the engine reports a system that runs and boots next as
        // unchanged, and checks a running system that would not boot next before keeping it.
        assert_eq!(switch_step(Goal::Switch, false, false), Trial);
        assert_eq!(switch_step(Goal::Test, false, false), Trial);
        assert_eq!(switch_step(Goal::Test, false, true), Trial);
    }

    fn state(refusal: Option<RefusalReason>) -> TrialState {
        TrialState {
            state_version: STATE_VERSION,
            id: "T".into(),
            result: ResultKind::Started,
            goal: Goal::Switch,
            confirm: ConfirmMode::SelfConfirm,
            specialisation: None,
            parent: None,
            old: "/nix/store/o".into(),
            new: "/nix/store/n".into(),
            skip_activation: false,
            environment: vec![],
            profile_had_new: true,
            phase: if refusal.is_some() {
                Phase::RolledBack
            } else {
                Phase::Checking
            },
            stable_seconds: 15,
            failed_units: FailedUnits::Fail,
            failed_before: vec![],
            window: None,
            checks: vec![],
            message: None,
            refusal: refusal.map(|reason| Refusal {
                reason,
                output: String::new(),
            }),
        }
    }

    fn rolled_back(record: &str) -> TrialFiles {
        TrialFiles {
            decision: Some(DecisionLink::RollingBack),
            confirm: None,
            rollback: Some(RollbackRecord::parse(record)),
        }
    }

    const CLEAN: &str = "exit=0\nlock=acquired\nhooks=ok\n";

    #[test]
    fn exit_codes_in_switch_to_configuration_terms() {
        let kept = |exit| TrialFiles {
            decision: Some(DecisionLink::Confirmed),
            confirm: Some(ConfirmRecord {
                exit,
                message: None,
            }),
            rollback: None,
        };
        assert_eq!(exit_code(&state(None), &kept(0), Some("0")), 0);
        // Kept running, but not made the boot default.
        assert_eq!(exit_code(&state(None), &kept(4), Some("0")), 4);
        let mut awaiting = state(None);
        awaiting.phase = Phase::AwaitingConfirm;
        assert_eq!(exit_code(&awaiting, &TrialFiles::default(), Some("0")), 0);

        // The activation failed and was rolled back cleanly: its own status.
        for code in ["1", "2", "4"] {
            let expected: i32 = code.parse().unwrap();
            assert_eq!(
                exit_code(&state(None), &rolled_back(CLEAN), Some(code)),
                expected
            );
        }
        // A health check failed after a good activation, or the activation was killed.
        assert_eq!(exit_code(&state(None), &rolled_back(CLEAN), Some("0")), 4);
        assert_eq!(
            exit_code(&state(None), &rolled_back(CLEAN), Some("signal")),
            4
        );
        assert_eq!(exit_code(&state(None), &rolled_back(CLEAN), None), 4);
        // A rollback that was not clean needs a human, whatever the activation did.
        let degraded = "exit=4\nlock=acquired\nhooks=ok\n";
        assert_eq!(
            exit_code(&state(None), &rolled_back(degraded), Some("2")),
            4
        );

        let refused = TrialFiles {
            decision: Some(DecisionLink::RollingBack),
            ..TrialFiles::default()
        };
        assert_eq!(
            exit_code(&state(Some(RefusalReason::BeforeTrialHook)), &refused, None),
            1
        );
        assert_eq!(
            exit_code(
                &state(Some(RefusalReason::InitInterface)),
                &refused,
                Some("100")
            ),
            100
        );
    }
}
