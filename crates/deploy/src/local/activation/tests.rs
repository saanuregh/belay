use super::*;

fn entry(from: From, text: &str) -> Entry {
    Entry {
        from,
        text: text.to_string(),
    }
}

fn activation(lines: &[&str]) -> Activation {
    let mut activation = Activation::default();
    for line in lines {
        activation.take(&entry(From::Activation, line));
    }
    activation
}

#[test]
fn an_entry_says_who_wrote_it() {
    let from = |line: &str| Entry::parse(line).unwrap().from;
    assert_eq!(
        from(
            r#"{"_PID":"1","MESSAGE":"Started belay: x.","__CURSOR":"s=1","_SYSTEMD_UNIT":"init.scope"}"#
        ),
        From::Systemd
    );
    let of = |unit: &str| {
        from(&format!(
            r#"{{"_PID":"7","MESSAGE":"x","_SYSTEMD_UNIT":"{unit}"}}"#
        ))
    };
    assert_eq!(of("belay-trial-T.service"), From::Activation);
    assert_eq!(of("belay-confirm-T.service"), From::Confirm);
    assert_eq!(of("belay-rollback-T.service"), From::Rollback);
    assert_eq!(from(r#"{"MESSAGE":"belay: refused"}"#), From::Helper);
}

#[test]
fn only_entries_are_entries_and_their_text_cannot_move_the_cursor() {
    for line in [
        "",
        r#"{"protocol":1,"engine":"1","result":"ok"}"#,
        r#"{"MESSAGE":null,"_PID":"7"}"#,
        "{",
    ] {
        assert_eq!(Entry::parse(line), None, "{line}");
    }
    let bytes = Entry::parse(r#"{"MESSAGE":[27,91,51,49,109,97,255,98]}"#).unwrap();
    assert_eq!(bytes.text, "a\u{fffd}b");
}

#[test]
fn a_small_switch() {
    let switch = activation(&[
        "Checking switch inhibitors... done",
        "activating the configuration...",
        "setting up /etc...",
        "reloading user units for ops...",
        "stopping the following user units: panel.service",
        "starting the following user units: panel.service",
        "restarting the following user units: nixos-activation.service",
        "restarting sysinit-reactivation.target",
        "reloading the following units: dbus-broker.service",
        "restarting the following units: home-manager-ops.service",
        "the following new units were started: NetworkManager-dispatcher.service",
    ]);
    assert_eq!(
        switch.services().unwrap(),
        "restarted home-manager-ops, panel (user); started NetworkManager-dispatcher"
    );
    assert_eq!(switch.now(), Some("restarting home-manager-ops"));
}

#[test]
fn a_switch_that_touched_no_service_says_nothing_about_them() {
    let switch = activation(&[
        "activating the configuration...",
        "restarting the following user units: nixos-activation.service",
        "restarting sysinit-reactivation.target",
    ]);
    assert_eq!(switch.services(), None);
    assert_eq!(switch.now(), Some("starting services"));
}

#[test]
fn many_services_are_counted() {
    let units: Vec<String> = (10..40).map(|n| format!("unit-{n}.service")).collect();
    let units = units.join(", ");
    let switch = activation(&[
        &format!("stopping the following units: {units}"),
        &format!("starting the following units: {units}"),
    ]);
    assert_eq!(
        switch.services().unwrap(),
        "restarted 30: unit-10, unit-11, unit-12, +27 more"
    );
}

#[test]
fn a_service_whose_socket_starts_again_is_not_stopped() {
    let switch = activation(&[
        "stopping the following units: cups.service, cups.socket, docker.service, old.timer",
        "starting the following units: cups.socket, docker.socket, fresh.socket",
    ]);
    assert_eq!(
        switch.services().unwrap(),
        "restarted cups, docker; started fresh.socket; stopped old.timer"
    );
}

const FAILED: [&str; 15] = [
    "restarting the following units: api.service, web.service",
    "Failed to restart api.service",
    "warning: the following units failed: api.service, web.service",
    "× api.service - The API",
    "     Loaded: loaded (/etc/systemd/system/api.service; enabled; preset: ignored)",
    "     Active: failed (Result: exit-code) since Mon 2026-12-28 15:53:49 UTC; 20ms ago",
    "    Process: 12 ExecStart=/nix/store/x-api/bin/api (code=exited, status=1/FAILURE)",
    "",
    "Dec 28 15:53:49 desk systemd[1]: Starting The API...",
    "Dec 28 15:53:49 desk api[12]: config: line 12: unknown key",
    "Dec 28 15:53:49 desk systemd[1]: api.service: Main process exited, code=exited, status=1/FAILURE",
    "",
    // Without a description.
    "× web.service",
    "Dec  8 15:53:49 desk systemd[1]: Starting The site...",
    "Dec  8 15:53:49 desk systemd[1]: web.service: Failed with result 'exit-code'.",
];

#[test]
fn a_failed_unit_speaks_for_itself_and_systemd_for_a_silent_one() {
    assert_eq!(
        activation(&FAILED).failure(),
        [
            (
                "api".to_string(),
                "config: line 12: unknown key".to_string()
            ),
            (
                "web".to_string(),
                "web.service: Failed with result 'exit-code'.".to_string()
            ),
        ]
    );
}

#[test]
fn a_failure_shows_a_few_lines_in_all() {
    let mut lines = vec!["warning: the following units failed: a.service, b.service".to_string()];
    for unit in ["a", "b"] {
        lines.push(format!("× {unit}.service - {unit}"));
        lines.extend((0..12).map(|n| format!("Dec 28 15:53:49 desk {unit}[1]: line {n}")));
    }
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let told = activation(&lines).failure();
    let count: usize = told.iter().map(|(_, text)| text.lines().count()).sum();
    assert_eq!(count, SHOWN);
    assert!(told[0].1.ends_with("line 11"), "{told:?}");
    assert!(told[1].1.ends_with("line 11"), "{told:?}");
}

#[test]
fn without_a_failed_unit_the_last_lines_tell_why() {
    let switch = activation(&[
        "activating the configuration...",
        "chown: invalid user: 'x'",
        "Activation script snippet 'users' failed (1)",
    ]);
    assert_eq!(switch.failure()[0].0, "activation");
    assert!(switch.failure()[0].1.contains("invalid user"));
    assert!(activation(&[]).failure().is_empty());
    // A check failed after it.
    let fine = activation(&[
        "activating the configuration...",
        "finished switching to system configuration /nix/store/x",
    ]);
    assert!(fine.failure().is_empty());
}

#[test]
fn the_way_back_is_told_apart() {
    let mut switch = activation(&FAILED);
    switch.take(&entry(
        From::Rollback,
        "restarting the following units: api.service",
    ));
    switch.take(&entry(From::Systemd, "Started belay: roll back trial T."));
    assert_eq!(switch.failure().len(), 2);
    // The old system runs again, but the step after that failed.
    for line in [
        "finished switching to system configuration /nix/store/x",
        "the old system's boot failed; the boot default may still be the new system",
    ] {
        switch.take(&entry(From::Rollback, line));
    }
    let back = switch.rollback_failure();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].0, "rollback");
    assert!(
        back[0].1.ends_with("may still be the new system"),
        "{back:?}"
    );
    assert!(switch.helper.is_empty());
}

#[test]
fn the_engine_speaks_for_itself() {
    let mut switch = activation(&["belay-host: rolling back: check web failed: 503"]);
    assert!(switch.failure().is_empty(), "the report says so too");
    switch.take(&entry(
        From::Helper,
        "belay-host: Job for x failed.\nSee \"systemctl status x\".\nbelay-host: another",
    ));
    switch.take(&entry(From::Helper, "belay: refused\nplain"));
    assert_eq!(
        switch.warnings,
        ["Job for x failed.\nSee \"systemctl status x\".", "another"]
    );
    assert_eq!(switch.helper, ["refused", "plain"]);
}
