use belay_protocol::{Protection, exit};

use super::*;
use crate::inventory;
use crate::reach::{BuildPlan, Reached, Side};
use crate::ssh::Target;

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
    }
}

fn rows() -> Vec<PlanRow> {
    vec![
        PlanRow {
            wave: 0,
            host: "web-1".into(),
            change: None,
            address: "web-1".into(),
            build: BuildOn::Auto,
            build_reason: None,
            restart: RestartWhen::Ask,
            protection: None,
        },
        PlanRow {
            wave: 900,
            host: "gw".into(),
            change: Some(Change::None),
            address: "gw.tail.example.net".into(),
            build: BuildOn::Target,
            build_reason: Some("aarch64-linux".into()),
            restart: RestartWhen::Never,
            protection: Some(Protection::GrubReboot),
        },
    ]
}

#[test]
fn plan_rows_show_the_reached_address_build_side_and_protection() {
    let json = r#"{
      "b":{"enable":true,"protocols":[1],"system":"x86_64-linux","deploy":{"addresses":["b1","b2"],
        "user":null,"tags":[],"wave":5,"buildOn":"auto","checks":{},
        "restart":{"when":"auto","message":null,"timeout":300}}}}"#;
    let host = inventory::parse(json, &inventory::Source::default())
        .unwrap()
        .hosts
        .remove(0);
    let engine: belay_protocol::Report = serde_json::from_str(
        r#"{"protocol":1,"engine":"1.0.0","result":"ok","boot_id":"b","running":"/r",
            "booted":"/r","boot":{"protection":"grub-reboot","armed":false}}"#,
    )
    .unwrap();
    let reached = |engine| Reached {
        host: host.clone(),
        target: Target {
            address: "b2".into(),
            user: None,
        },
        root: false,
        engine,
        build: BuildPlan {
            side: Side::Target,
            reason: "buildOn = target".into(),
            check_sigs: true,
        },
    };
    let rows = plan_rows(&[reached(Some(engine)), reached(None)], &BTreeMap::new());
    assert_eq!(rows[0].change, None);
    assert_eq!(
        (
            rows[0].wave,
            rows[0].host.as_str(),
            rows[0].address.as_str()
        ),
        (5, "b", "b2")
    );
    assert_eq!(rows[0].build, BuildOn::Target);
    assert_eq!(rows[0].build_reason.as_deref(), Some("buildOn = target"));
    assert_eq!(rows[0].restart, RestartWhen::Auto);
    assert_eq!(rows[0].protection, Some(Protection::GrubReboot));
    assert_eq!(rows[1].protection, None);
}

#[test]
fn a_host_changes_unless_the_system_runs_and_boots_next() {
    let report = |rest: &str| -> Report {
        serde_json::from_str(&format!(
            r#"{{"protocol":1,"engine":"1.0.0","result":"ok","boot_id":"b","running":"/new",
                "booted":"/old"{rest}}}"#
        ))
        .unwrap()
    };
    let staged =
        r#","boot_default":"/old","boot":{"protection":"oneshot","armed":true,"staged":"/new"}"#;
    let kept = report(r#","boot_default":"/new""#);
    assert_eq!(change(Some(&kept), "/new"), Change::None);
    assert_eq!(change(Some(&kept), "/newer"), Change::Yes);
    assert_eq!(change(Some(&report(staged)), "/new"), Change::None);
    let only_runs = report(r#","boot_default":"/old""#);
    assert_eq!(change(Some(&only_runs), "/new"), Change::Yes);
    assert_eq!(change(None, "/new"), Change::Yes);
}

#[test]
fn plan_table() {
    assert_eq!(
        render_plan(&rows()),
        "\
wave  host   change   address              build                   restart  boot protection
0     web-1  unknown  web-1                auto                    ask      unknown
900   gw     none     gw.tail.example.net  target (aarch64-linux)  never    grub-reboot
"
    );
}

#[test]
fn plan_json_line() {
    let refused = [("web-9".to_string(), Error::refused("cannot reach web-9"))];
    let line = plan_json(&rows(), &refused);
    assert!(!line.contains('\n'));
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["type"], "plan");
    assert_eq!(value["hosts"][0]["host"], "web-1");
    assert_eq!(value["hosts"][0]["protection"], serde_json::Value::Null);
    assert_eq!(value["hosts"][0]["change"], serde_json::Value::Null);
    assert_eq!(value["hosts"][1]["change"], "none");
    assert_eq!(value["hosts"][1]["protection"], "grub-reboot");
    assert_eq!(value["hosts"][1]["build"], "target");
    assert_eq!(value["hosts"][1]["restart"], "never");
    assert_eq!(value["refused"][0]["host"], "web-9");
}

#[test]
fn outcome_lines() {
    assert_eq!(render_outcome(&outcome("gw", Outcome::Done)), "gw: done");
    let mut owed = outcome("gw", Outcome::RestartOwed);
    owed.message = Some("restart with `belay restart gw`".into());
    assert_eq!(
        render_outcome(&owed),
        "gw: done, restart needed; restart with `belay restart gw`"
    );
    assert_eq!(
        render_outcome(&outcome("gw", Outcome::NeedsHuman)),
        "gw: needs a human"
    );
}

#[test]
fn summary_table() {
    let mut back = outcome("web-1", Outcome::RolledBack);
    back.trial = "rolled back".into();
    back.runs = "old".into();
    back.boots = "old".into();
    let mut owed = outcome("gw", Outcome::RestartOwed);
    owed.restart = RestartStep::Owed;
    assert_eq!(
        render_summary(&[owed, back]),
        "\
host   build  trial        restart  runs  boots
gw     local  kept         needed   new   new
web-1  local  rolled back  -        old   old
"
    );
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
        render_build(&rows),
        "host   build   system\ngw     target  /nix/store/g\nweb-1  local   failed\n"
    );
    let line: serde_json::Value = serde_json::from_str(&build_json(&rows)).unwrap();
    assert_eq!(line["type"], "build");
    assert_eq!(line["hosts"][0]["toplevel"], "/nix/store/g");
    assert_eq!(line["hosts"][1]["error"], "building failed");
    assert!(line["hosts"][1].get("toplevel").is_none());
}

#[test]
fn styled_plan_outcome_and_summary_include_ansi_and_footer() {
    let styled_plan = render_plan_styled(&rows(), Palette::styled());
    assert!(styled_plan.contains('\x1b'));
    assert!(
        styled_plan.contains("hosts across 2 waves"),
        "{styled_plan}"
    );
    assert!(styled_plan.contains("1 unchanged"), "{styled_plan}");
    assert!(styled_plan.contains("1 unknown"), "{styled_plan}");

    let styled_outcome = render_outcome_styled(&outcome("gw", Outcome::Done), Palette::styled());
    assert!(styled_outcome.contains("✓"));
    assert!(styled_outcome.contains("gw"));

    let styled_summary = render_summary_styled(&[outcome("gw", Outcome::Done)], Palette::styled());
    assert!(styled_summary.contains("───"));
    assert!(styled_summary.contains("kept"));
}
