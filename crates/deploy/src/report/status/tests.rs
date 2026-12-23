use super::*;

const RUNNING: &str = "/nix/store/0p24sp9gmx2d3nh2isxf2c9d2c11mrba-nixos-system-gw";
const OTHER: &str = "/nix/store/rq24kwbpa2l00bdhkz13av185mya0yzd-nixos-system-gw";

fn report(rest: serde_json::Value) -> Found {
    let mut report = json!({
        "protocol": 1, "engine": "1.0.0", "result": "ok", "boot_id": "b",
        "running": RUNNING, "booted": RUNNING, "boot_default": RUNNING,
    });
    for (key, value) in rest.as_object().unwrap() {
        report[key] = value.clone();
    }
    Found::Report(Box::new(serde_json::from_value(report).unwrap()))
}

fn machine(host: &str, found: Found) -> Status {
    Status {
        host: host.into(),
        here: host == "desk",
        address: host.into(),
        found,
    }
}

fn trial(phase: &str, rest: serde_json::Value) -> serde_json::Value {
    let mut trial = json!({
        "id": "20261223T060842Z", "phase": phase, "goal": "switch", "confirm": "remote",
        "old": OTHER, "new": RUNNING,
    });
    for (key, value) in rest.as_object().unwrap() {
        trial[key] = value.clone();
    }
    json!({ "trial": trial })
}

/// The notes column of a machine with this report.
fn noted(rest: serde_json::Value) -> String {
    row(&machine("gw", report(rest)), Palette::plain()).remove(4)
}

#[test]
fn a_row_per_machine() {
    let owes = json!({
        "boot_default": OTHER,
        "restart": {"needed": true, "reasons": [{"kind": "kernel"}]},
        "failed_units": ["foo.service"],
    });
    assert_eq!(
        render(
            &[
                machine("desk", report(json!({}))),
                machine("gw", report(owes)),
                machine("web-1", Found::NoEngine),
                machine("web-2", Found::Unreachable("cannot reach web-2".into())),
            ],
            false
        ),
        "\
host         runs      next boot  restart  notes
desk (here)  0p24sp9g  same       no
gw           0p24sp9g  rq24kwbp   needed   kernel changed; 1 failed unit: foo.service
web-1        -         -          -        not on belay yet
web-2        -         -          -        unreachable
"
    );
}

#[test]
fn the_next_boot_is_the_staged_system_only_while_its_entry_is_armed() {
    let staged = |armed: bool| {
        let boot = json!({"protection": "oneshot", "armed": armed, "staged": RUNNING});
        row(
            &machine("gw", report(json!({"boot_default": OTHER, "boot": boot}))),
            Palette::plain(),
        )
        .remove(2)
    };
    assert_eq!(staged(true), "same");
    assert_eq!(staged(false), "rq24kwbp");
}

#[test]
fn notes_name_only_what_needs_attention() {
    assert_eq!(noted(trial("confirmed", json!({}))), "");
    assert_eq!(noted(json!({"boot_check": {"state": "passed"}})), "");
    assert_eq!(
        noted(trial("awaiting-confirm", json!({"seconds_left": 40}))),
        "switch in progress: awaiting-confirm, 40 s left"
    );
    let undone = |old: &str| {
        trial(
            "rolled-back",
            json!({"old": old, "new": "/new", "rollback": {"clean": true}}),
        )
    };
    assert_eq!(noted(undone(RUNNING)), "last switch undone");
    assert_eq!(noted(undone(OTHER)), "", "switched since, without belay");
    let mut refused = trial("rolled-back", json!({"old": RUNNING, "new": "/new"}));
    refused["refusal"] = json!({"reason": "before-trial-hook", "output": "not now"});
    assert_eq!(noted(refused), "last switch refused");
    assert_eq!(
        noted(trial("confirmed", json!({"confirm_exit": 4}))),
        "last switch not kept for the next boot; see `-v`"
    );
    let warned = json!({"protection": "oneshot", "armed": false, "warnings": ["fell back"]});
    assert_eq!(noted(json!({"boot": warned})), "boot warning; see `-v`");
    assert_eq!(
        noted(trial("rolled-back", json!({"rollback": {"clean": false}}))),
        "last switch undone, but not cleanly"
    );
    assert_eq!(
        noted(json!({"boot_check": {"state": "failed"}, "failed_units": ["a", "b"]})),
        "boot check failed; 2 failed units: a, b"
    );
    let never_ran = json!({"needed": true, "reasons": [{"kind": "not-activated"}]});
    assert_eq!(
        noted(json!({"restart": never_ran})),
        "the next system never ran"
    );
}

#[test]
fn an_unprotected_boot_is_noted_only_while_a_restart_is_needed() {
    let boot = |warnings: &[&str]| json!({"protection": "none", "resolved_from": "auto", "armed": false, "warnings": warnings});
    let why =
        "no boot protection: Limine takes one-time entries only through writable EFI variables";
    assert_eq!(noted(json!({"boot": boot(&[why])})), "");
    let details = render(
        &[machine("gw", report(json!({"boot": boot(&[why])})))],
        true,
    );
    assert!(details.contains(why), "{details}");
    let kernel = json!({"needed": true, "reasons": [{"kind": "kernel"}]});
    assert_eq!(
        noted(json!({"boot": boot(&[why]), "restart": kernel})),
        "kernel changed; boot warning; see `-v`"
    );
    assert_eq!(
        noted(json!({"boot": boot(&[why, "/s failed its boot check"])})),
        "boot warning; see `-v`",
        "a failed boot is always noted"
    );
}

#[test]
fn details_follow_the_table_for_each_machine_that_was_read() {
    let mut full = trial("confirmed", json!({}));
    full["boot"] = json!({"protection": "oneshot", "armed": false});
    full["boot_check"] = json!({"state": "passed"});
    let text = render(
        &[
            machine("gw", report(full)),
            machine("web-1", Found::NoEngine),
        ],
        true,
    );
    let (_, details) = text.split_once("\n\n").unwrap();
    assert_eq!(
        details,
        format!(
            "\
gw
  runs             {RUNNING}
  next boot        {RUNNING}
  restart          not needed
  last switch      20261223T060842Z, confirmed
    from           {OTHER}
    to             {RUNNING}
  boot protection  oneshot
  boot check       passed
"
        )
    );
}

#[test]
fn a_json_line_has_the_report_or_why_there_is_none() {
    let line = |found| -> serde_json::Value {
        serde_json::from_str(&json(&machine("gw", found))).unwrap()
    };
    let read = line(report(json!({})));
    assert_eq!(
        (&read["type"], &read["host"]),
        (&json!("status"), &json!("gw"))
    );
    assert_eq!(read["report"]["running"], RUNNING);
    assert_eq!(line(Found::NoEngine)["report"], serde_json::Value::Null);
    assert_eq!(line(Found::Unreachable("why".into()))["error"], "why");
}

#[test]
fn styled_status_keeps_here_contiguous_and_adds_fleet_summary() {
    let owes = json!({
        "boot_default": OTHER,
        "restart": {"needed": true, "reasons": [{"kind": "kernel"}]},
    });
    let styled = render_styled(
        &[
            machine("desk", report(json!({}))),
            machine("gw", report(owes)),
        ],
        false,
        Palette::styled(),
    );
    assert!(styled.contains("desk (here)"), "{styled}");
    assert!(styled.contains("1 healthy"), "{styled}");
    assert!(styled.contains("1 restart needed"), "{styled}");
    assert!(styled.contains('\x1b'));

    let verbose = render_styled(
        &[machine(
            "gw",
            report(json!({"restart": {"needed": true, "reasons": [{"kind": "kernel"}]}})),
        )],
        true,
        Palette::styled(),
    );
    assert!(verbose.contains("belay restart gw"), "{verbose}");
}
