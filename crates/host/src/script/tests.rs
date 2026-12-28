use super::*;

// The shape nix/engine.nix generates for a hook with `script` and `path`.
const HOOK_UNIT: &str = "[Unit]\nDescription=belay beforeTrial hook snapshot\n\n[Service]\n\
    Environment=\"LOCALE_ARCHIVE=/nix/store/l/locale-archive\"\n\
    Environment=\"PATH=/nix/store/c/bin:/nix/store/c/sbin\"\n\
    ExecStart=/nix/store/s-unit-script-belay-hook-beforeTrial-snapshot-start/bin/belay-hook-beforeTrial-snapshot-start\n\
    TimeoutStartSec=300\nType=oneshot\n";

#[test]
fn a_generated_hook_unit_becomes_a_transient_unit_named_after_the_trial() {
    let hook = hook(
        "belay-hook-beforeTrial-snapshot.service",
        HOOK_UNIT,
        "20261221T101500Z",
    )
    .expect("hook");
    assert_eq!(
        hook,
        Transient {
            unit: "belay-hook-beforeTrial-snapshot-20261221T101500Z.service".into(),
            properties: vec![
                "Environment=\"LOCALE_ARCHIVE=/nix/store/l/locale-archive\"".into(),
                "Environment=\"PATH=/nix/store/c/bin:/nix/store/c/sbin\"".into(),
                "TimeoutStartSec=300".into(),
            ],
            argv: vec![
                "/nix/store/s-unit-script-belay-hook-beforeTrial-snapshot-start/bin/belay-hook-beforeTrial-snapshot-start".into()
            ],
            timeout: Some(300),
        }
    );
    let args = hook.systemd_run_args();
    assert_eq!(
        &args[..6],
        [
            "--quiet",
            "--wait",
            "--pipe",
            "--collect",
            "--unit=belay-hook-beforeTrial-snapshot-20261221T101500Z.service",
            "--service-type=oneshot"
        ]
    );
    assert_eq!(args[9], "--");
}

#[test]
fn hook_units_without_a_plain_command_are_errors() {
    let error = hook("h.service", "[Service]\nType=oneshot\n", "t").unwrap_err();
    assert_eq!(error, "h.service has no ExecStart");
    assert!(hook("h.service", "[Service]\nExecStart=-/bin/x\n", "t").is_err());
    assert!(hook("h.service", "[Service]\nExecStart=/bin/sh -c 'x'\n", "t").is_err());
    // Settings outside [Service] are not the command.
    assert!(hook("h.service", "[Unit]\nExecStart=/bin/x\n", "t").is_err());
}

#[test]
fn timers_hold_a_fixed_deadline_and_start_the_one_rollback_service() {
    let text = timer("T", TimerKind::Confirm, Duration::from_millis(5_900), 180);
    // Rounded up, so it never fires early.
    assert!(text.contains("\nOnBootSec=186\n"), "{text}");
    assert!(text.contains("\nOnActiveSec=180\n"), "{text}");
    assert!(text.contains("\nAccuracySec=1s\n"), "{text}");
    assert!(text.contains("\nRemainAfterElapse=no\n"), "{text}");
    assert!(text.contains("\nUnit=belay-rollback-T.service\n"), "{text}");
    assert!(
        text.contains("\nIgnoreOnIsolate=yes\n\n[Timer]\n"),
        "{text}"
    );
}

fn rollback() -> Rollback {
    Rollback {
        id: "T".into(),
        old: "/nix/store/old".into(),
        old_switch: "/nix/store/old/bin/switch-to-configuration".into(),
        tools: "/nix/store/old/sw/bin".into(),
        restore_profile: false,
        old_target: "/nix/store/old".into(),
        old_kept: true,
        menu_limit: None,
        leave_loader: false,
        reboot_on_failure: true,
        install_bootloader: None,
        hooks: vec![],
        activation_timeout: 300,
    }
}

#[test]
fn the_rollback_service_runs_the_old_systems_shell_on_the_script() {
    let text = rollback_service(&rollback());
    for line in [
        "IgnoreOnIsolate=yes",
        "Type=oneshot",
        "RemainAfterExit=yes",
        "Environment=NIXOS_NO_CHECK=1",
        "ExecCondition=/nix/store/old/sw/bin/sh /run/belay/T/rollback.sh claim",
        "ExecStart=/nix/store/old/sw/bin/sh /run/belay/T/rollback.sh run",
        "ExecStopPost=/nix/store/old/sw/bin/sh /run/belay/T/rollback.sh stop-post",
        "TimeoutStartSec=480",
    ] {
        assert!(
            text.lines().any(|l| l == line),
            "{line} missing from\n{text}"
        );
    }
}

#[test]
fn the_rollback_script_uses_only_the_old_system() {
    let script = rollback_script(&rollback());
    assert!(
        script.contains("\nPATH='/nix/store/old/sw/bin'\n"),
        "{script}"
    );
    assert!(script.contains("\nswitch='/nix/store/old/bin/switch-to-configuration'\n"));
    assert!(script.contains("systemctl stop 'belay-trial-T.service'"));
    assert!(script.contains("reboot=yes"));
    assert!(!script.contains("restore_profile"));
    for word in script.split(['\'', ' ', '"', '\n', '=']) {
        if word.starts_with("/nix/store/") {
            assert!(word.starts_with("/nix/store/old"), "{word}");
        }
    }
    let mut plan = rollback();
    plan.hooks = vec![hook("belay-hook-afterRollback-n.service", HOOK_UNIT, "T").unwrap()];
    let script = rollback_script(&plan);
    assert!(
        script.contains("  systemd-run '--quiet' '--wait' '--pipe' '--collect' '--unit=belay-hook-afterRollback-n-T.service'"),
        "{script}"
    );
}

#[test]
fn every_rollback_script_is_valid_sh() {
    let mut plan = rollback();
    plan.hooks = vec![hook("belay-hook-afterRollback-n.service", HOOK_UNIT, "T").unwrap()];
    for restore_profile in [false, true] {
        for reboot_on_failure in [false, true] {
            for leave_loader in [false, true] {
                plan.restore_profile = restore_profile;
                plan.reboot_on_failure = reboot_on_failure;
                plan.leave_loader = leave_loader;
                let output = std::process::Command::new("sh")
                    .args(["-n", "-c", &rollback_script(&plan)])
                    .output()
                    .expect("run sh -n");
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
    }
}

#[test]
fn the_rollback_script_reads_the_staged_record_belay_host_writes() {
    let staged = crate::boot::Staged {
        system: "/nix/store/new".into(),
        target: "/nix/store/new".into(),
        default: "/nix/store/old".into(),
        previous: "/nix/store/old".into(),
        protection: belay_protocol::Protection::GrubReboot,
        loader: crate::boot::LoaderKind::Grub,
        armed: true,
        staged_at: 1,
    };
    let record = serde_json::to_string(&staged).expect("serialize");
    let output = std::process::Command::new("sh")
        .args([
            "-c",
            &format!(
                "{}\nstaged_field default \"$1\"; staged_field loader \"$1\"; \
                 staged_field absent \"$1\"; clear_oneshot extlinux && echo cleared",
                part("clear-oneshot")
            ),
            "sh",
            &record,
        ])
        .output()
        .expect("run sh");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "/nix/store/old\ngrub\ncleared\n"
    );
    let unknown = std::process::Command::new("sh")
        .args([
            "-c",
            &format!("{}\nclear_oneshot unknown", part("clear-oneshot")),
        ])
        .status()
        .expect("run sh");
    assert!(!unknown.success());
}

#[test]
fn the_rollback_script_checks_that_grub_has_no_one_time_entry_left() {
    let env = std::env::temp_dir().join(format!("belay-grubenv-{}", std::process::id()));
    // A `grub-editenv` whose `unset` does nothing, so the file says what is left.
    let script = format!(
        "grub-editenv() {{ [ \"$2\" != list ] || cat \"$1\"; }}\n{}\nclear_oneshot grub",
        part("clear-oneshot").replace("/boot/grub/grubenv", &env.display().to_string()),
    );
    let cleared = |left: &str| {
        std::fs::write(&env, left).unwrap();
        let status = std::process::Command::new("sh")
            .args(["-c", &script])
            .status();
        status.expect("run sh").success()
    };
    assert!(cleared(""));
    assert!(cleared("saved_entry=0\nnext_entry=\nmy_next_entry=2\n"));
    assert!(!cleared("next_entry=NixOS\nsaved_entry=0\n"));
    assert!(!cleared("saved_entry=0\nnext_entry=1>2\n"));
    std::fs::remove_file(&env).unwrap();
}

#[test]
fn a_restored_profile_puts_the_old_system_where_its_boot_menu_lists_it() {
    let scratch = std::env::temp_dir().join(format!("belay-profile-{}", std::process::id()));
    let profiles = scratch.join("profiles");
    let link = |name: &str| {
        let target = std::fs::read_link(profiles.join(name)).ok()?;
        Some(target.file_name()?.to_string_lossy().into_owned())
    };
    // Two generations are newer than the old system's.
    for (limit, holds_old, ran) in [
        (None, "system-9-link", "old"),
        (Some(3), "system-9-link", "old"),
        (Some(2), "system-12-link", "old"),
        (Some(1), "system-12-link", "old"),
        // A specialisation of it ran, which no generation holds itself.
        (None, "system-9-link", "old-night"),
    ] {
        std::fs::create_dir_all(&profiles).unwrap();
        for (generation, system) in [(8, "old"), (9, "old"), (10, "other"), (11, "new")] {
            let store = scratch.join(system);
            std::fs::create_dir_all(&store).unwrap();
            std::fs::write(store.join("nixos-version"), "").unwrap();
            let link = profiles.join(format!("system-{generation}-link"));
            std::os::unix::fs::symlink(store, link).unwrap();
        }
        std::os::unix::fs::symlink("system-11-link", profiles.join("system")).unwrap();
        let limit = limit.unwrap_or(0).to_string();
        let script = format!(
            "set -u\nid=T\nold={}\n{}{}restore_profile",
            scratch.join(ran).display(),
            part("held-system"),
            fill(
                &part("restore-profile"),
                &[
                    ("OLD_TARGET", &quote(&scratch.join("old").to_string_lossy())),
                    ("MENU_LIMIT", &limit),
                ],
            )
            .replace("/nix/var/nix/profiles", &profiles.display().to_string()),
        );
        let output = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .expect("run sh");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(link("system").as_deref(), Some(holds_old), "limit {limit}");
        assert_eq!(link(holds_old).as_deref(), Some("old"), "limit {limit}");
        assert_eq!(std::fs::read_dir(&profiles).unwrap().count(), {
            if holds_old == "system-9-link" { 5 } else { 6 }
        });
        std::fs::remove_dir_all(&scratch).unwrap();
    }
}

#[test]
fn the_rollback_script_restores_the_profile_only_when_a_tool_had_moved_it() {
    let mut plan = rollback();
    plan.restore_profile = true;
    plan.reboot_on_failure = false;
    plan.install_bootloader = Some("1".into());
    let script = rollback_script(&plan);
    assert!(script.contains("restore_profile() {"));
    assert!(script.contains("NIXOS_INSTALL_BOOTLOADER='1' \"$switch\" boot"));
    assert!(!script.contains("reboot=yes"));
}

#[test]
fn an_untried_old_system_gets_its_profile_back_but_not_its_boot() {
    let mut plan = rollback();
    plan.restore_profile = true;
    let boots = rollback_script(&plan);
    assert!(boots.contains("\nleave_loader=no\n"), "{boots}");
    plan.leave_loader = true;
    let leaves = rollback_script(&plan);
    assert!(leaves.contains("\nleave_loader=yes\n"), "{leaves}");
    // The choice is made in the script from the value, so both carry the same branch.
    assert!(
        leaves.contains("if [ \"$leave_loader\" = yes ]; then"),
        "{leaves}"
    );
    assert!(leaves.contains("restore_profile; then"), "{leaves}");
}

#[test]
fn every_template_value_is_filled() {
    let mut plan = rollback();
    plan.restore_profile = true;
    plan.install_bootloader = Some("1".into());
    plan.hooks = vec![hook("belay-hook-afterRollback-n.service", HOOK_UNIT, "T").unwrap()];
    let script = rollback_script(&plan);
    for line in script.lines() {
        assert!(
            !line.contains('@') || line.contains("unit=belay-hook"),
            "unfilled value in {line}"
        );
    }
    assert!(!script.contains("#@"), "{script}");
}

#[test]
fn quoting() {
    assert_eq!(quote("a b"), "'a b'");
    assert_eq!(quote("it's"), r"'it'\''s'");
}

#[test]
fn a_clock_step_does_not_end_the_lock_retry_early() {
    let scratch = std::env::temp_dir().join(format!("belay-retry-{}", std::process::id()));
    let bin = scratch.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let write = |name: &str, text: &str| {
        let path = bin.join(name);
        std::fs::write(&path, text).unwrap();
        std::process::Command::new("chmod")
            .args(["+x", &path.to_string_lossy()])
            .status()
            .unwrap();
    };
    // The wall clock jumps a day ahead after its first reading, as when NTP corrects it.
    write(
        "date",
        &format!(
            "#!/bin/sh\nif [ -e {0}/stepped ]; then echo 86400; else : >{0}/stepped; echo 0; fi\n",
            scratch.display()
        ),
    );
    write("sleep", "#!/bin/sh\n");
    // The switch lock is held for the first attempt only.
    write(
        "switch",
        &format!(
            "#!/bin/sh\nif [ -e {0}/tried ]; then echo activated; exit 0; fi\n: >{0}/tried\n\
             echo 'Could not acquire lock'; exit 1\n",
            scratch.display()
        ),
    );
    let script = format!(
        "{}{}\nPATH={}:$PATH\ndir={}\nswitch={}/switch\nlock=unknown\nattempt() {{\n{}  echo \"lock=$lock status=$status\"\n}}\nattempt\n",
        part("locked-out"),
        part("uptime"),
        bin.display(),
        scratch.display(),
        bin.display(),
        fill(&part("activate"), &[("RETRY", "60")]),
    );
    let output = std::process::Command::new("sh")
        .args(["-c", &script])
        .output()
        .expect("run sh");
    std::fs::remove_dir_all(&scratch).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.ends_with("lock=acquired status=0\n"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// What a rollback did. Each step has its exit status and what it said on stderr.
struct Ran {
    claim: (Option<i32>, String),
    run: (Option<i32>, String),
    /// The files in the trial's directory.
    left: Vec<String>,
    record: String,
}

/// Runs a rendered rollback script in a scratch directory in place of `/run/belay/T`, with
/// stand-ins for the programs that would touch the host. `prepare` breaks the directory first.
fn run_rollback(name: &str, prepare: fn(&std::path::Path)) -> Ran {
    use std::os::unix::fs::PermissionsExt;

    let scratch = std::env::temp_dir().join(format!("belay-{name}-{}", std::process::id()));
    let (bin, dir) = (scratch.join("bin"), scratch.join("trial"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    // `cat` too, because `/dev/full` never ends when read.
    for (program, text) in [
        // The trial's worker has not failed.
        ("systemctl", "case $* in *is-failed*) exit 1 ;; esac"),
        ("cat", "exit 0"),
        (
            "switch",
            // Holds its lock once, when the test has planted the file.
            "echo activating || exit 101\n\
             if [ -e \"${0%/*}/held\" ]; then rm \"${0%/*}/held\"\n\
             echo 'Could not acquire lock'; exit 11; fi\n\
             : >\"$0-done\"",
        ),
    ] {
        let path = bin.join(program);
        std::fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    prepare(&dir);
    let mut plan = rollback();
    plan.reboot_on_failure = false;
    plan.old_switch = bin.join("switch").display().to_string();
    let script = rollback_script(&plan)
        .replace("/run/belay/T", &dir.display().to_string())
        .replace(
            "PATH='/nix/store/old/sw/bin'",
            &format!("PATH={}:$PATH", bin.display()),
        );
    // systemd was reloaded before `run`, so it does not name the timer again, unless the test has planted
    // the file.
    let timer = Some("belay-rollback-T-activation.timer");
    let again = timer.filter(|_| bin.join("named-again").exists());
    let [claim, run] = [("claim", timer), ("run", again)].map(|(step, trigger)| {
        let output = std::process::Command::new("sh")
            .args(["-c", &script, "rollback.sh", step])
            .env_remove("TRIGGER_UNIT")
            .envs(trigger.map(|timer| ("TRIGGER_UNIT", timer)))
            .output()
            .expect("run sh");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.code(), stderr)
    });
    let activated = bin.join("switch-done").exists();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    let record = std::fs::read_to_string(dir.join("rollback")).unwrap_or_default();
    std::fs::remove_dir_all(&scratch).unwrap();
    assert!(
        activated,
        "the old system was not activated: {claim:?} {run:?}"
    );
    Ran {
        claim,
        run,
        left,
        record,
    }
}

#[test]
fn the_rollback_record_says_what_began_it() {
    let timer = "\ntrigger=belay-rollback-T-activation.timer\n";
    let Ran { record, .. } = run_rollback("timer", |_| {});
    assert!(record.contains(timer), "{record}");
    assert!(!record.contains("asked"), "{record}");
    // The first step could not note the timer, as when /run is full, but systemd still names it.
    let Ran { record, .. } = run_rollback("timer-not-noted", |dir| {
        use std::os::unix::fs::PermissionsExt;

        let noted = dir.join("trigger");
        std::fs::write(&noted, "").unwrap();
        std::fs::set_permissions(&noted, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::write(dir.with_file_name("bin").join("named-again"), "").unwrap();
    });
    assert!(record.contains(timer), "{record}");
    let Ran { record, .. } = run_rollback("asked", |dir| {
        std::fs::write(dir.join("asked"), "").unwrap();
    });
    assert!(record.contains("\nasked=yes\n"), "{record}");
}

#[test]
fn the_rollback_runs_when_its_directory_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;

    let Ran { claim, run, .. } = run_rollback("read-only", |dir| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    });
    assert_eq!(claim.0, Some(0), "{claim:?}");
    assert!(claim.1.contains("rolling back anyway"), "{claim:?}");
    assert_eq!(run.0, Some(0), "{run:?}");
}

#[test]
fn the_rollback_waits_for_the_lock_when_it_cannot_write_its_log() {
    let Ran { run, .. } = run_rollback("locked", |dir| {
        std::os::unix::fs::symlink("/dev/full", dir.join("rollback.log")).unwrap();
        std::fs::write(dir.with_file_name("bin").join("held"), "").unwrap();
    });
    assert_eq!(run.0, Some(0), "{run:?}");
}

#[test]
fn the_rollback_runs_the_switch_again_when_its_output_does_not_fit() {
    let Ran {
        claim, run, left, ..
    } = run_rollback("full", |dir| {
        std::os::unix::fs::symlink("/dev/full", dir.join("rollback.log")).unwrap();
    });
    assert_eq!((claim.0, run.0), (Some(0), Some(0)), "{claim:?} {run:?}");
    let kept = [
        "decision",
        "rollback",
        "rollback-started",
        "rollback.log",
        "trigger",
    ];
    assert_eq!(left, kept);
}

#[test]
fn a_rollback_record_that_does_not_fit_is_not_put_in_place() {
    let Ran { run, left, .. } = run_rollback("no-record", |dir| {
        std::os::unix::fs::symlink("/dev/full", dir.join("rollback.tmp")).unwrap();
        std::fs::write(dir.join("check-output.json"), "{}").unwrap();
    });
    assert_eq!(run.0, Some(0), "{run:?}");
    assert!(run.1.contains("cannot record"), "{run:?}");
    // Nor is `rollback-started` left, by which `stop-post` would take it for a killed one.
    assert_eq!(left, ["decision", "trigger"]);
}

#[test]
fn a_failed_rollback_reboots_only_when_the_loader_starts_the_old_system() {
    let scratch = std::env::temp_dir().join(format!("belay-decide-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    // The shell that ran `boot`, or the one that `stop-post` starts after the first was killed.
    let decide = |setup: &str| {
        let script = format!(
            "old=/old\ndir={0}\nlock=never\nloader=known\nleave_loader=no\nreboot=no\n{1}\n\
             held_system() {{ echo /old; }}\ndecide() {{\n{2}\n}}\n{setup}\ndecide 1\necho \"$reboot\"\n",
            scratch.display(),
            part("clear-oneshot"),
            part("reboot-decision").replace("/var/lib/belay", &scratch.display().to_string())
        );
        let output = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .expect("run sh");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        stdout.lines().last().unwrap_or_default().to_string()
    };
    assert_eq!(decide(""), "yes");
    assert_eq!(decide("loader=unknown"), "no");
    assert_eq!(decide("leave_loader=yes"), "no");
    // The staged record says what the loader started before the rollback ran `boot`.
    let staged = r#"{"system":"/new","default":"/old","protection":"kexec","loader":"grub"}"#;
    std::fs::write(scratch.join("staged.json"), staged).unwrap();
    assert_eq!(decide(""), "yes");
    assert_eq!(decide("loader=unknown"), "no");
    std::fs::remove_dir_all(&scratch).unwrap();
}

#[test]
fn a_failed_boot_of_the_old_system_is_known_after_the_rollback_was_killed() {
    let scratch = std::env::temp_dir().join(format!("belay-boot-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let after = |boot: &str| {
        let restore = fill(&part("restore-and-boot"), &[("INSTALL", "")]);
        let dispatch = part("dispatch");
        let stop_post = &dispatch[..dispatch.find("case ").unwrap()];
        let script = format!(
            "old=/old\ndir={}\nswitch={boot}\nlock=acquired\nleave_loader=no\nboot=ok\nloader=known\n\
             restore_profile() {{ :; }}\nrecord() {{ echo \"$boot $loader\"; }}\n{stop_post}\n\
             touch \"$dir/rollback-started\"\nbooting() {{\n{restore}\n}}\nbooting\n\
             boot=ok\nloader=known\nstop_post\n",
            scratch.display(),
        );
        let output = std::process::Command::new("sh")
            .args(["-c", &script])
            .output()
            .expect("run sh");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    assert_eq!(after("true"), "ok known\n");
    assert_eq!(after("false"), "failed unknown\n");
    std::fs::remove_dir_all(&scratch).unwrap();
}
