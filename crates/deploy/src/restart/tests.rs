use super::*;

fn report(restart: &str, boot: &str) -> Report {
    serde_json::from_str(&format!(
        r#"{{"protocol":1,"engine":"1.0.0","result":"ok","boot_id":"b","running":"/r",
            "booted":"/r","restart":{restart}{boot}}}"#
    ))
    .unwrap()
}

const OWED: &str =
    r#"{"needed":true,"reasons":[{"kind":"kernel"},{"kind":"unit","name":"held.service"}]}"#;
const NOTHING: &str = r#"{"needed":false,"reasons":[]}"#;

#[test]
fn nothing_owed_needs_no_restart() {
    for when in [RestartWhen::Ask, RestartWhen::Auto, RestartWhen::Never] {
        assert_eq!(plan(when, &report(NOTHING, "")), Plan::NotNeeded);
    }
}

#[test]
fn never_and_ask_leave_the_decision_to_the_policy() {
    let owed = report(OWED, r#","boot":{"protection":"oneshot","armed":true}"#);
    assert!(matches!(plan(RestartWhen::Never, &owed), Plan::Owed(_)));
    assert_eq!(plan(RestartWhen::Ask, &owed), Plan::Ask);
    assert_eq!(plan(RestartWhen::Auto, &owed), Plan::Restart);
}

#[test]
fn auto_refuses_an_unprotected_restart_unless_none_was_chosen() {
    let resolved = report(
        OWED,
        r#","boot":{"protection":"none","resolved_from":"auto","armed":false}"#,
    );
    let Plan::Owed(why) = plan(RestartWhen::Auto, &resolved) else {
        panic!("an unprotected restart was planned");
    };
    assert!(why.contains("not protected"), "{why}");
    // A reason that ends with this restart is no reason to give up the protection.
    let yet = "this restart is not protected yet: belay did not stage /s";
    let unstaged = report(
        OWED,
        &format!(
            r#","boot":{{"protection":"none","resolved_from":"auto","armed":false,"warnings":["{yet}"]}}"#
        ),
    );
    let refused = format!("not restarting automatically: {yet}");
    assert_eq!(plan(RestartWhen::Auto, &unstaged), Plan::Owed(refused));
    let chosen = report(OWED, r#","boot":{"protection":"none","armed":false}"#);
    assert_eq!(plan(RestartWhen::Auto, &chosen), Plan::Restart);
    // An engine that reports no boot protection protects nothing.
    assert!(matches!(
        plan(RestartWhen::Auto, &report(OWED, "")),
        Plan::Owed(_)
    ));
    for protection in ["counting", "grub-reboot", "kexec"] {
        let protected = report(
            OWED,
            &format!(r#","boot":{{"protection":"{protection}","armed":true}}"#),
        );
        assert_eq!(
            plan(RestartWhen::Auto, &protected),
            Plan::Restart,
            "{protection}"
        );
    }
}

#[test]
fn auto_refuses_a_system_staged_without_its_one_time_entry() {
    for protection in ["oneshot", "grub-reboot"] {
        let unarmed = report(
            OWED,
            &format!(
                r#","boot":{{"protection":"{protection}","resolved_from":"auto","staged":"/s","armed":false}}"#
            ),
        );
        let Plan::Owed(why) = plan(RestartWhen::Auto, &unarmed) else {
            panic!("a restart without its one-time entry was planned ({protection})");
        };
        assert!(why.contains("not armed"), "{why}");
    }
    // kexec arms nothing until the restart loads the image.
    let kexec = report(
        OWED,
        r#","boot":{"protection":"kexec","staged":"/s","armed":false}"#,
    );
    assert_eq!(plan(RestartWhen::Auto, &kexec), Plan::Restart);
}

#[test]
fn reasons_in_words() {
    let owed = report(OWED, "");
    assert_eq!(
        reasons(owed.restart.as_ref().unwrap(), 3),
        "kernel, unit held.service"
    );
    let kept = report(
        r#"{"needed":true,"reasons":[{"kind":"not-activated"}]}"#,
        "",
    );
    assert_eq!(reasons(kept.restart.as_ref().unwrap(), 3), "not-activated");
}

#[test]
fn the_expected_boot_is_the_staged_then_the_new_then_the_running_system() {
    let staged = report(
        OWED,
        r#","boot":{"protection":"oneshot","staged":"/staged","armed":true}"#,
    );
    assert_eq!(expected_boot("/new", &staged), "/staged");
    assert_eq!(expected_boot(engine::CURRENT, &staged), "/staged");
    let plain = report(OWED, "");
    assert_eq!(expected_boot("/new", &plain), "/new");
    assert_eq!(expected_boot(engine::CURRENT, &plain), "/r");
    // A restart owed to a committed default (protection none): that default, not what runs.
    let committed = report(OWED, r#","boot_default":"/default""#);
    assert_eq!(expected_boot(engine::CURRENT, &committed), "/default");
}

#[test]
fn a_boot_into_another_system_is_a_fall_back() {
    let back = report(NOTHING, "");
    assert_eq!(fell_back("/r", &back), None);
    let why = fell_back("/new", &back).expect("booting /r instead of /new is a fall-back");
    assert!(why.contains("not the new system"), "{why}");
}
