use super::*;

use Protection as P;
use belay_protocol::Reason;

fn facts(loader: LoaderKind) -> LoaderFacts {
    LoaderFacts {
        loader,
        counting_enabled: false,
        efi_vars_writable: false,
        grub_plain_partition: false,
        grub_users_set: false,
        kexec_supported: false,
        initrd_secrets: false,
        watchdog_or_panic: false,
        menu_limit: None,
        booted_engine: true,
    }
}

fn counting() -> LoaderFacts {
    LoaderFacts {
        counting_enabled: true,
        efi_vars_writable: true,
        ..facts(LoaderKind::SystemdBoot)
    }
}

fn oneshot() -> LoaderFacts {
    LoaderFacts {
        efi_vars_writable: true,
        ..facts(LoaderKind::SystemdBoot)
    }
}

fn grub() -> LoaderFacts {
    LoaderFacts {
        grub_plain_partition: true,
        ..facts(LoaderKind::Grub)
    }
}

fn kexec() -> LoaderFacts {
    LoaderFacts {
        kexec_supported: true,
        watchdog_or_panic: true,
        ..facts(LoaderKind::Extlinux)
    }
}

fn protection(wanted: Protection, facts: &LoaderFacts) -> Protection {
    resolve_protection(wanted, facts).protection
}

#[test]
fn auto_prefers_counting_then_oneshot_then_grub_reboot() {
    assert_eq!(protection(P::Auto, &counting()), P::Counting);
    assert_eq!(protection(P::Auto, &oneshot()), P::Oneshot);
    assert_eq!(protection(P::Auto, &grub()), P::GrubReboot);
}

#[test]
fn auto_never_picks_kexec_and_says_why_it_found_none() {
    let cases = [
        (facts(LoaderKind::SystemdBoot), "systemd-boot has neither"),
        (
            LoaderFacts {
                grub_users_set: true,
                ..grub()
            },
            "GRUB has users",
        ),
        (
            facts(LoaderKind::Grub),
            "GRUB's /boot is not a plain partition",
        ),
        (
            facts(LoaderKind::Limine),
            "Limine takes one-time entries only",
        ),
        (kexec(), "extlinux"),
        (facts(LoaderKind::Other), "not one belay knows"),
    ];
    for (facts, why) in cases {
        let resolved = resolve_protection(P::Auto, &facts);
        assert_eq!(resolved.protection, P::None, "{why}");
        assert!(!resolved.defers);
        assert_eq!(resolved.warnings.len(), 1);
        assert!(
            resolved.warnings[0].contains(why),
            "{:?}",
            resolved.warnings
        );
    }
}

#[test]
fn counting_needs_room_in_the_menu_for_a_system_to_go_back_to() {
    let limited = |limit, facts| LoaderFacts {
        menu_limit: Some(limit),
        ..facts
    };
    assert_eq!(protection(P::Auto, &limited(2, counting())), P::Counting);
    assert_eq!(
        protection(P::Counting, &limited(2, counting())),
        P::Counting
    );
    // The one-time entry cannot be armed there either, but it keeps the old system the default.
    assert_eq!(protection(P::Auto, &limited(1, counting())), P::Oneshot);
    assert_eq!(protection(P::Auto, &limited(1, oneshot())), P::Oneshot);
    let no_variables = LoaderFacts {
        efi_vars_writable: false,
        ..limited(1, counting())
    };
    for (wanted, facts) in [
        (P::Counting, limited(1, counting())),
        (P::Auto, no_variables),
    ] {
        let resolved = resolve_protection(wanted, &facts);
        assert_eq!(resolved.protection, P::None, "{wanted:?}");
        let [warning] = resolved.warnings.as_slice() else {
            panic!("{:?}", resolved.warnings);
        };
        assert!(warning.contains("configurationLimit = 1"), "{warning}");
    }
}

#[test]
fn an_explicit_method_resolves_only_where_it_works() {
    assert_eq!(protection(P::Counting, &counting()), P::Counting);
    assert_eq!(protection(P::Counting, &oneshot()), P::None);
    assert_eq!(protection(P::Oneshot, &counting()), P::Oneshot);
    assert_eq!(
        protection(P::Oneshot, &facts(LoaderKind::SystemdBoot)),
        P::None
    );
    assert_eq!(protection(P::GrubReboot, &grub()), P::GrubReboot);
    let with_users = LoaderFacts {
        grub_users_set: true,
        ..grub()
    };
    let unusable = resolve_protection(P::GrubReboot, &with_users);
    assert_eq!(unusable.protection, P::None);
    assert_eq!(
        unusable.warnings,
        ["grub-reboot is not usable on this host; no boot protection"]
    );
}

#[test]
fn kexec_only_when_asked_supported_and_without_initrd_secrets() {
    let resolved = resolve_protection(P::Kexec, &kexec());
    assert_eq!(
        resolved,
        Resolved {
            protection: P::Kexec,
            defers: true,
            warnings: vec![]
        }
    );
    let secrets = resolve_protection(
        P::Kexec,
        &LoaderFacts {
            initrd_secrets: true,
            ..kexec()
        },
    );
    assert_eq!(secrets.protection, P::None);
    assert_eq!(
        secrets.warnings,
        ["kexec cannot load initrd secrets; no boot protection"]
    );
    let unsupported = resolve_protection(
        P::Kexec,
        &LoaderFacts {
            kexec_supported: false,
            ..kexec()
        },
    );
    assert_eq!(unsupported.protection, P::None);
    assert_eq!(unsupported.warnings.len(), 1);
}

#[test]
fn kexec_without_a_watchdog_or_panic_warns() {
    let resolved = resolve_protection(
        P::Kexec,
        &LoaderFacts {
            watchdog_or_panic: false,
            ..kexec()
        },
    );
    assert_eq!(resolved.protection, P::Kexec);
    assert_eq!(resolved.warnings.len(), 1);
    assert!(resolved.warnings[0].contains("watchdog"));
}

#[test]
fn none_is_silent_and_only_one_shot_methods_defer() {
    assert_eq!(
        resolve_protection(P::None, &counting()),
        Resolved {
            protection: P::None,
            defers: false,
            warnings: vec![]
        }
    );
    assert!(!resolve_protection(P::Counting, &counting()).defers);
    assert!(resolve_protection(P::Oneshot, &oneshot()).defers);
    assert!(resolve_protection(P::GrubReboot, &grub()).defers);
    assert!(resolve_protection(P::Kexec, &kexec()).defers);
}

#[test]
fn limine_takes_a_one_time_entry_through_efi_variables() {
    let limine = LoaderFacts {
        efi_vars_writable: true,
        ..facts(LoaderKind::Limine)
    };
    assert_eq!(protection(P::Auto, &limine), P::Oneshot);
    assert_eq!(protection(P::Oneshot, &limine), P::Oneshot);
    assert_eq!(protection(P::Oneshot, &facts(LoaderKind::Limine)), P::None);
}

#[test]
fn a_booted_system_without_the_engine_is_not_protected_yet() {
    let first = LoaderFacts {
        booted_engine: false,
        ..counting()
    };
    for wanted in [P::Auto, P::Counting, P::Oneshot] {
        let resolved = resolve_protection(wanted, &first);
        assert_eq!(resolved.protection, P::None, "{wanted:?}");
        assert!(!resolved.defers, "{wanted:?}");
        let warning = format!("{NOT_PROTECTED_YET}{NO_ENGINE}");
        assert_eq!(resolved.warnings, [warning], "{wanted:?}");
    }
    assert!(resolve_protection(P::None, &first).warnings.is_empty());
}

#[test]
fn a_system_that_belay_did_not_stage_is_not_protected_yet() {
    let unstaged = |wanted| resolve_protection(wanted, &counting()).unstaged("/other");
    let resolved = unstaged(P::Auto);
    assert_eq!(resolved.protection, P::None);
    let [warning] = &resolved.warnings[..] else {
        panic!("{:?}", resolved.warnings);
    };
    assert!(warning.starts_with(NOT_PROTECTED_YET), "{warning}");
    assert!(warning.contains("/other"), "{warning}");
    assert!(unstaged(P::None).warnings.is_empty());
}

#[test]
fn a_booted_system_without_the_engine_promises_no_protection_the_host_cannot_have() {
    for (wanted, loader) in [
        (P::Auto, LoaderKind::Limine),
        (P::Auto, LoaderKind::SystemdBoot),
        (P::Auto, LoaderKind::Extlinux),
        (P::Kexec, LoaderKind::Extlinux),
    ] {
        let first = LoaderFacts {
            booted_engine: false,
            ..facts(loader)
        };
        let later = resolve_protection(wanted, &facts(loader));
        assert_eq!(later.protection, P::None, "{wanted:?} {loader:?}");
        assert_eq!(resolve_protection(wanted, &first), later);
    }
}

#[test]
fn every_reason_but_a_held_back_unit_is_a_boot_input() {
    assert!(!boot_inputs_changed(&[]));
    assert!(!boot_inputs_changed(&[Reason::Unit {
        name: "a.service".into()
    }]));
    assert!(boot_inputs_changed(&[
        Reason::Unit {
            name: "a.service".into()
        },
        Reason::KernelParams
    ]));
    assert!(boot_inputs_changed(&[Reason::Trigger {
        name: "fw".into()
    }]));
    // A system kept for the next boot without other differences changes no boot input.
    assert!(!boot_inputs_changed(&[Reason::NotActivated]));
}

#[test]
fn a_boot_check_with_a_verdict_answers_the_same_again() {
    use belay_protocol::BootCheckState as S;
    assert_eq!(settled_exit(S::Passed), Some(0));
    assert_eq!(settled_exit(S::Skipped), Some(0));
    assert_eq!(settled_exit(S::Failed), Some(1));
    for unsettled in [S::None, S::Pending, S::Unknown] {
        assert_eq!(settled_exit(unsettled), None, "{unsettled:?}");
    }
}

#[test]
fn a_boot_check_that_has_not_run_yet_is_pending() {
    let unit = |load: &str, active: &str, at: &str| {
        boot_check_unit_pending(
            &[
                ("LoadState", load),
                ("ActiveState", active),
                ("ConditionTimestampMonotonic", at),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        )
    };
    // Queued, not started yet: its condition was never checked.
    assert!(unit("loaded", "inactive", "0"));
    assert!(unit("loaded", "activating", "123"));
    // Its condition failed: the booted system has no engine, so no check will run.
    assert!(!unit("loaded", "inactive", "123"));
    // It finished without a record, or the unit does not exist.
    assert!(!unit("loaded", "active", "123"));
    assert!(!unit("loaded", "failed", "123"));
    assert!(!unit("not-found", "inactive", "0"));
}

#[test]
fn a_rollback_leaves_the_loader_alone_only_when_it_starts_another_tested_system() {
    let leaves = |default, staged, untested| {
        rollback_leaves_loader(default, "/old", "/new", staged, || untested)
    };
    assert!(leaves(Some("/other"), false, true));
    assert!(leaves(Some("/other"), true, false));
    assert!(!leaves(Some("/other"), false, false));
    // A tool ran `boot` before it switched.
    assert!(!leaves(Some("/new"), true, true));
    // The old system is the default already, or nobody knows: only a stage is kept.
    for default in [Some("/old"), None] {
        assert!(!leaves(default, false, true));
        assert!(leaves(default, true, true));
    }
}

#[test]
fn an_install_that_was_cut_short_is_on_trial() {
    let on_trial = |system: &str, protection, staged: Option<&str>| {
        let plan = Plan {
            system: system.into(),
            boot: BootReport {
                protection,
                resolved_from: None,
                staged: staged.map(str::to_string),
                armed: false,
                proof: Vec::new(),
                warnings: Vec::new(),
            },
        };
        plan.cut_short("/new", "/target".into())
            .map(|staged| (staged.system, staged.target, staged.protection))
    };
    assert_eq!(
        on_trial("/new", P::Counting, Some("/new")),
        Some(("/new".into(), "/target".into(), P::Counting))
    );
    // It was kept without a trial, or passed it.
    assert_eq!(on_trial("/new", P::Counting, None), None);
    assert_eq!(on_trial("/other", P::Counting, Some("/other")), None);
    // The other methods write the record before anything can start the new system.
    assert_eq!(on_trial("/new", P::Oneshot, Some("/new")), None);
}

#[test]
fn a_failed_boot_led_to_the_system_that_the_host_fell_back_to() {
    let led_to = |previous: &str, system| {
        FailedBoot {
            system: "/failed".into(),
            target: "/failed".into(),
            previous: previous.into(),
            boot_id: String::new(),
            message: String::new(),
        }
        .led_to(system)
    };
    assert!(led_to("/back", "/back"));
    assert!(!led_to("/back", "/other"));
    // It could not go back.
    assert!(!led_to("/failed", "/failed"));
}
