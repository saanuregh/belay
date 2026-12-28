use belay_protocol::exit;

use super::*;

fn outcome(host: &str, outcome: Outcome) -> HostOutcome {
    HostOutcome {
        host: host.to_string(),
        outcome,
        build: "local".to_string(),
        trial: "kept".to_string(),
        restart: RestartStep::Untried,
        runs: "new".to_string(),
        boots: "new".to_string(),
        new: None,
        message: None,
        details: Vec::new(),
        look: None,
    }
}

#[test]
fn ndjson_lines() {
    let mut owed = outcome("gw", Outcome::RestartOwed);
    owed.restart = RestartStep::Owed;
    let line = host_json(&owed);
    assert!(!line.contains('\n'));
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["type"], "host");
    assert_eq!(value["host"], "gw");
    assert_eq!(value["outcome"], "restart-owed");
    assert_eq!(value["restart"], "owed");
    assert_eq!(value["runs"], "new");

    let outcomes = [outcome("a", Outcome::Done), outcome("b", Outcome::Skipped)];
    let line = summary_json(&outcomes, 1);
    assert!(!line.contains('\n'));
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["type"], "summary");
    assert_eq!(value["exit"], 1);
    assert_eq!(value["hosts"][1]["host"], "b");
    assert_eq!(value["hosts"][1]["outcome"], "skipped");
}

#[test]
fn exit_codes() {
    let code = |kinds: &[Outcome], interrupted: bool| {
        let outcomes: Vec<_> = kinds.iter().map(|kind| outcome("h", *kind)).collect();
        exit_code(&outcomes, interrupted)
    };
    use Outcome::*;
    assert_eq!(code(&[], false), exit::OK);
    assert_eq!(code(&[Done, RestartOwed], false), exit::OK);
    assert_eq!(code(&[Done, Skipped], false), exit::OK);
    assert_eq!(code(&[Done, Refused], false), exit::REFUSED);
    assert_eq!(code(&[Refused, RolledBack], false), exit::FAILED);
    assert_eq!(code(&[Refused, BuildFailed], false), exit::FAILED);
    assert_eq!(
        code(&[RolledBack, NeedsHuman, Refused], false),
        exit::NEEDS_HUMAN
    );
    assert_eq!(code(&[NeedsHuman], true), exit::NEEDS_HUMAN);
    assert_eq!(code(&[Done, Interrupted], false), exit::INTERRUPTED);
}

#[test]
fn build_table_and_json_name_each_system_or_failure() {
    let rows = vec![
        BuildRow {
            host: "gw".into(),
            build: BuildOn::Target,
            reason: "buildOn = target".into(),
            toplevel: Some("/nix/store/g".into()),
            error: None,
        },
        BuildRow {
            host: "web-1".into(),
            build: BuildOn::Local,
            reason: "the host logs in as root".into(),
            toplevel: None,
            error: Some("building failed".into()),
        },
    ];
    assert_eq!(
        render_build(&rows, Palette::plain()),
        "host   build        system\ngw     on the host  /nix/store/g\nweb-1  here         failed\n"
    );
    let line: serde_json::Value = serde_json::from_str(&build_json(&rows)).unwrap();
    assert_eq!(line["type"], "build");
    assert_eq!(line["hosts"][0]["toplevel"], "/nix/store/g");
    assert_eq!(line["hosts"][1]["error"], "building failed");
    assert!(line["hosts"][1].get("toplevel").is_none());
}
