use belay_protocol::{Phase, Protection, exit};

use super::*;

fn report(extra: &str) -> String {
    format!(
        r#"{{"protocol":1,"engine":"1.0.0","result":"ok","boot_id":"b","running":"/nix/store/r",
            "booted":"/nix/store/r"{extra}}}"#
    )
}

fn trial(phase: &str) -> String {
    report(&format!(
        r#","trial":{{"id":"20261221T101500Z","phase":"{phase}","goal":"switch",
            "confirm":"remote","old":"/nix/store/o","new":"/nix/store/n"}}"#
    ))
}

fn systems(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn probe_reads_the_login_keys_and_the_engines_status() {
    let text = format!(
        "uid=1000\nengine-path=/nix/store/e/bin/belay-host\ntrusted-public-keys=cache:a op-1:b\nengine=0\n{}\n",
        report(r#","boot":{"protection":"oneshot","armed":false}"#)
    );
    let probe = parse_probe(&text).unwrap();
    assert_eq!(probe.uid, 1000);
    assert_eq!(probe.trusted_keys, Ok(systems(&["cache:a", "op-1:b"])));
    assert_eq!(
        probe.engine_path.as_deref(),
        Some("/nix/store/e/bin/belay-host")
    );
    let (code, engine) = probe.engine.unwrap();
    assert_eq!(code, Some(0));
    assert_eq!(engine.boot.unwrap().protection, Protection::Oneshot);
}

#[test]
fn probe_of_a_host_without_the_engine() {
    let probe = parse_probe("uid=0\nengine=absent\n").unwrap();
    assert_eq!(probe.uid, 0);
    assert_eq!(
        probe.trusted_keys,
        Err("the probe printed no trusted-public-keys".to_string())
    );
    assert!(probe.engine.is_none());
}

#[test]
fn probe_keeps_why_nix_config_show_failed() {
    let probe = parse_probe(
        "uid=1000\ntrusted-public-keys-error=error: experimental Nix feature 'nix-command' is \
         disabled\nengine=absent\n",
    )
    .unwrap();
    assert_eq!(
        probe.trusted_keys,
        Err("error: experimental Nix feature 'nix-command' is disabled".to_string())
    );
}

#[test]
fn probe_without_a_uid_or_with_bad_json_is_an_error() {
    assert!(parse_probe("engine=absent\n").is_err());
    let error = parse_probe("uid=0\nengine=0\nnot json\n").unwrap_err();
    assert!(error.message.contains("status"), "{error}");
}

#[test]
fn probe_reads_the_last_json_line_after_extra_output() {
    let single_line = report("").replace('\n', " ");
    let text = format!("uid=0\nengine=0\nbanner line\n{single_line}\n");
    let probe = parse_probe(&text).unwrap();
    assert_eq!(probe.engine.unwrap().1.running, "/nix/store/r");
}

#[test]
fn a_pending_trial_refuses_the_host() {
    for phase in [
        "activating",
        "checking",
        "awaiting-confirm",
        "confirming",
        "rolling-back",
    ] {
        let report: Report = serde_json::from_str(&trial(phase)).unwrap();
        let error = pending_trial("gw", Some(75), &report).unwrap();
        assert_eq!(error.exit, exit::REFUSED);
        assert!(error.message.contains("20261221T101500Z"), "{error}");
        assert!(error.message.contains("belay confirm gw"), "{error}");
    }
    for phase in ["confirmed", "rolled-back"] {
        let report: Report = serde_json::from_str(&trial(phase)).unwrap();
        assert!(pending_trial("gw", Some(0), &report).is_none(), "{phase}");
    }
    let report: Report = serde_json::from_str(&report("")).unwrap();
    assert!(pending_trial("gw", Some(0), &report).is_none());
    assert!(pending_trial("gw", Some(75), &report).is_some());
    assert_eq!(
        serde_json::from_str::<Report>(&trial("awaiting-confirm"))
            .unwrap()
            .trial
            .unwrap()
            .phase,
        Phase::AwaitingConfirm
    );
}

#[test]
fn config_show_lists_what_the_operator_can_build() {
    let text = "substituters = https://cache.nixos.org/\nsystem = x86_64-linux\n\
                extra-platforms = aarch64-linux i686-linux\n";
    assert_eq!(
        parse_config_show(text).unwrap(),
        systems(&["x86_64-linux", "aarch64-linux", "i686-linux"])
    );
    assert_eq!(
        parse_config_show("system = x86_64-linux\nextra-platforms = \n").unwrap(),
        systems(&["x86_64-linux"])
    );
    assert!(parse_config_show("extra-platforms = x\n").is_err());
}

#[test]
fn store_info_reports_whether_the_daemon_trusts_the_login() {
    assert!(
        parse_store_info(r#"{"trusted":true,"url":"ssh-ng://gw","version":"2.35.6"}"#).unwrap()
    );
    assert!(!parse_store_info(r#"{"trusted":false,"url":"ssh-ng://gw"}"#).unwrap());
    assert!(!parse_store_info(r#"{"url":"ssh-ng://gw"}"#).unwrap());
    assert!(parse_store_info("Store URL: x").is_err());
}

#[test]
fn trust_needs_probing_only_when_a_local_build_is_possible() {
    let x86 = systems(&["x86_64-linux"]);
    assert!(needs_trust(BuildOn::Auto, "x86_64-linux", &x86));
    assert!(needs_trust(BuildOn::Local, "aarch64-linux", &x86));
    assert!(!needs_trust(BuildOn::Auto, "aarch64-linux", &x86));
    assert!(!needs_trust(BuildOn::Target, "x86_64-linux", &x86));
}

#[test]
fn auto_builds_locally_only_when_the_host_accepts_it() {
    let x86 = systems(&["x86_64-linux"]);
    let decide =
        |trust: Option<Trust>, system: &str| decide(BuildOn::Auto, system, &x86, trust.as_ref());

    let root = decide(Some(Trust::Root), "x86_64-linux");
    assert_eq!(root.side, Side::Local);
    assert!(root.reason.contains("root"), "{}", root.reason);
    assert!(!root.check_sigs);

    let trusted = decide(Some(Trust::TrustedUser), "x86_64-linux");
    assert_eq!(trusted.side, Side::Local);
    assert!(
        trusted.reason.contains("trusted user"),
        "{}",
        trusted.reason
    );
    assert!(!trusted.check_sigs);

    let signed = decide(Some(Trust::SigningKey), "x86_64-linux");
    assert_eq!(signed.side, Side::Local);
    assert!(signed.reason.contains("signing key"), "{}", signed.reason);
    assert!(signed.check_sigs);

    let none = decide(Some(Trust::None("no key".into())), "x86_64-linux");
    assert_eq!(none.side, Side::Target);
    assert!(none.reason.contains("does not accept"), "{}", none.reason);
    assert!(none.reason.contains("no key"), "{}", none.reason);

    let foreign = decide(None, "aarch64-linux");
    assert_eq!(foreign.side, Side::Target);
    assert!(
        foreign.reason.contains("aarch64-linux"),
        "{}",
        foreign.reason
    );
}

#[test]
fn an_explicit_build_side_wins() {
    let x86 = systems(&["x86_64-linux"]);
    let target = decide(BuildOn::Target, "x86_64-linux", &x86, None);
    assert_eq!(target.side, Side::Target);
    assert!(target.reason.contains("buildOn = target"));
    let local = decide(
        BuildOn::Local,
        "x86_64-linux",
        &x86,
        Some(&Trust::None("x".into())),
    );
    assert_eq!(local.side, Side::Local);
    assert!(local.reason.contains("buildOn = local"));
    assert!(local.check_sigs);
}

#[test]
fn the_signing_key_counts_only_when_the_live_keys_list_it() {
    let keys = systems(&["cache:a", "op-1:b"]);
    assert!(key_trusted(Some("op-1:b"), Some(&keys)));
    assert!(!key_trusted(Some("op-2:c"), Some(&keys)));
    assert!(!key_trusted(None, Some(&keys)));
    assert!(!key_trusted(Some("op-1:b"), None));
}
