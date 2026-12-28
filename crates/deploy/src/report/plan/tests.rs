use belay_protocol::Protection;

use super::*;
use crate::inventory;
use crate::reach::{BuildPlan, Reached, Side};
use crate::ssh::Target;

fn rows() -> Vec<PlanRow> {
    vec![
        PlanRow {
            wave: 0,
            host: "web-1".into(),
            change: None,
            address: "web-1".into(),
            build: BuildOn::Local,
            build_reason: None,
            build_chosen: false,
            restart: RestartWhen::Ask,
            protection: None,
        },
        PlanRow {
            wave: 900,
            host: "gw".into(),
            change: Some(Change::None),
            address: "gw.tail.example.net".into(),
            build: BuildOn::Target,
            build_reason: Some("this machine cannot build aarch64-linux".into()),
            build_chosen: true,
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
            chosen: false,
            check_sigs: true,
        },
    };
    let rows = super::rows(&[reached(Some(engine)), reached(None)], &BTreeMap::new());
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
fn a_log_gets_every_column_and_the_reason_where_belay_chose() {
    assert_eq!(
        render(&rows(), 0, false, Palette::plain()),
        "\
wave  host   change   address              build        restart  boot protection
0     web-1  unknown  web-1                here         ask      not on belay yet
900   gw     none     gw.tail.example.net  on the host  never    yes (grub-reboot)

gw: this machine cannot build aarch64-linux
"
    );
}

#[test]
fn a_terminal_also_gets_the_counts() {
    let text = render(&rows(), 0, false, Palette::styled());
    let text = console::strip_ansi_codes(&text);
    assert!(
        text.ends_with("\n\n2 hosts in 2 waves: 1 unchanged, 1 unknown\n"),
        "{text}"
    );
    // A host that cannot be reached counts too.
    let text = render(&rows(), 1, false, Palette::styled());
    let text = console::strip_ansi_codes(&text);
    assert!(
        text.ends_with("\n\n3 hosts: 1 unchanged, 1 unknown in 2 waves, 1 not in this plan\n"),
        "{text}"
    );
}

#[test]
fn plan_json_line() {
    let refused = [("web-9".to_string(), Error::refused("cannot reach web-9"))];
    let line = json_line(&rows(), &refused);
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
