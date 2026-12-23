//! Fixtures: `tests/fixtures/toplevels/<case>` are fake toplevels that differ from `booted` in one
//! input each; their symlinks point into `tests/fixtures/store`, the fake store. `units-a` and
//! `units-b` there are the booted and target systems' `etc/systemd/system`.

use std::cell::RefCell;

use super::*;

fn toplevel(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/toplevels")
        .join(name)
}

fn everything_runs(_: &str) -> UnitLiveness {
    UnitLiveness::Running
}

fn reasons_against_booted(case: &str) -> Vec<Reason> {
    restart_reasons(&toplevel("booted"), &toplevel(case), &everything_runs).expect("compares")
}

fn name(name: &str) -> String {
    name.to_string()
}

#[test]
fn identical_inputs_need_no_restart() {
    assert_eq!(reasons_against_booted("booted"), []);
    // Separate files with the same content, and inhibitors in another key order.
    assert_eq!(reasons_against_booted("same"), []);
}

#[test]
fn each_input_is_its_own_reason() {
    let cases = [
        ("kernel", Reason::Kernel),
        ("initrd", Reason::Initrd),
        ("kernel-modules", Reason::KernelModules),
        ("kernel-params", Reason::KernelParams),
        ("dtbs", Reason::Dtbs),
        ("init-interface", Reason::InitInterface),
        ("firmware", Reason::Firmware),
        ("module-options", Reason::ModuleOptions),
        ("fstab", Reason::Fstab),
        ("crypttab", Reason::Crypttab),
    ];
    for (case, reason) in cases {
        assert_eq!(reasons_against_booted(case), [reason], "{case}");
    }
}

#[test]
fn only_inhibitors_present_on_both_sides_with_a_new_value_count() {
    assert_eq!(
        reasons_against_booted("inhibitors"),
        [Reason::Inhibitor {
            name: name("systemd")
        }]
    );
}

#[test]
fn only_triggers_present_on_both_sides_with_a_new_value_count() {
    assert_eq!(
        reasons_against_booted("trigger"),
        [Reason::Trigger {
            name: name("firmware")
        }]
    );
}

#[test]
fn held_back_units_are_changed_marked_existing_and_running() {
    let asked = RefCell::new(Vec::new());
    let live = |unit: &str| {
        asked.borrow_mut().push(unit.to_string());
        if unit == "idle.service" {
            UnitLiveness::NotRunning
        } else {
            UnitLiveness::Running
        }
    };
    let reasons = restart_reasons(&toplevel("booted"), &toplevel("units"), &live).unwrap();
    let unit = |unit: &str| Reason::Unit { name: name(unit) };
    // Not reasons: plain (no marker), same-held (unchanged), released (a drop-in clears the
    // marker), idle (no live process), brand-new (not in the booted system), held.socket.
    assert_eq!(
        reasons,
        [
            unit("dropin-changed.service"),
            unit("dropin-marked.service"),
            unit("held.service"),
            unit("manual.service"),
            unit("refuse.service"),
        ]
    );
    // Liveness is only asked about otherwise held-back units.
    assert_eq!(
        asked.into_inner(),
        [
            "dropin-changed.service",
            "dropin-marked.service",
            "held.service",
            "idle.service",
            "manual.service",
            "refuse.service",
        ]
    );
}

#[test]
fn a_missing_optional_input_is_no_change_on_both_sides_and_a_change_on_one() {
    let bare = toplevel("bare");
    assert_eq!(restart_reasons(&bare, &bare, &everything_runs).unwrap(), []);
    // No initrd, modules, firmware, crypttab, inhibitors or belay.json in `bare`: inhibitors and
    // triggers only count for keys on both sides.
    assert_eq!(
        restart_reasons(&toplevel("booted"), &bare, &everything_runs).unwrap(),
        [
            Reason::Initrd,
            Reason::KernelModules,
            Reason::Firmware,
            Reason::Crypttab
        ]
    );
}

#[test]
fn several_reasons_come_in_the_fixed_order() {
    // `many` changes the kernel, an inhibitor, the units, firmware, fstab and a trigger.
    let reasons = reasons_against_booted("many");
    let kinds: Vec<_> = reasons
        .iter()
        .map(|reason| serde_json::to_string(reason).unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            r#"{"kind":"kernel"}"#,
            r#"{"kind":"inhibitor","name":"systemd"}"#,
            r#"{"kind":"unit","name":"dropin-changed.service"}"#,
            r#"{"kind":"unit","name":"dropin-marked.service"}"#,
            r#"{"kind":"unit","name":"held.service"}"#,
            r#"{"kind":"unit","name":"idle.service"}"#,
            r#"{"kind":"unit","name":"manual.service"}"#,
            r#"{"kind":"unit","name":"refuse.service"}"#,
            r#"{"kind":"firmware"}"#,
            r#"{"kind":"fstab"}"#,
            r#"{"kind":"trigger","name":"firmware"}"#,
        ]
    );
}

#[test]
fn an_unreadable_inhibitor_file_is_an_error_naming_it() {
    let error = restart_reasons(
        &toplevel("booted"),
        &toplevel("broken-inhibitors"),
        &everything_runs,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.starts_with("cannot parse ") && error.contains("broken-inhibitors/switch-inhibitors"),
        "{error}"
    );
}

#[test]
fn a_system_that_never_ran_is_owed_a_restart_even_when_nothing_else_differs() {
    let (running, booted) = ("/nix/store/running", "/nix/store/booted");
    assert_eq!(owed(vec![], running, running, booted), []);
    assert_eq!(
        owed(vec![], "/nix/store/staged", running, booted),
        [Reason::NotActivated]
    );
    // After a `test`, a restart returns to the booted system, which owes nothing.
    assert_eq!(owed(vec![], booted, running, booted), []);
    // Other reasons say enough on their own.
    assert_eq!(
        owed(vec![Reason::Kernel], "/nix/store/staged", running, booted),
        [Reason::Kernel]
    );
}

#[test]
fn dangling_symlinks_in_units_and_modprobe_do_not_crash() {
    use std::os::unix::fs::symlink;
    let dir = std::env::temp_dir().join(format!("belay-dangling-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let a = dir.join("a");
    let b = dir.join("b");
    for root in [&a, &b] {
        fs::create_dir_all(root.join("etc/systemd/system")).unwrap();
        fs::create_dir_all(root.join("etc/modprobe.d")).unwrap();
        symlink(
            "/nonexistent/unit",
            root.join("etc/systemd/system/broken.service"),
        )
        .unwrap();
    }
    symlink("/nonexistent/old", a.join("etc/modprobe.d/bad.conf")).unwrap();
    symlink("/nonexistent/new", b.join("etc/modprobe.d/bad.conf")).unwrap();
    let reasons = restart_reasons(&a, &b, &everything_runs).expect("handles dangling symlinks");
    assert_eq!(reasons, [Reason::ModuleOptions]);
    fs::remove_dir_all(&dir).unwrap();
}
