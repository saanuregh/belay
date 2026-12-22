use belay_protocol::exit;

use super::*;

fn flake() -> Source {
    Source::Flake("/srv/infra".into())
}

fn read_value(value: &str) -> Result<Settings> {
    let json = format!(r#"{{"value":{value},"drv":"/nix/store/s.drv"}}"#);
    let arguments = ["deploy", "gw"].map(str::to_string);
    parse(&json, &flake(), "x86_64-linux", &arguments).map(|declared| declared.unwrap().settings)
}

#[test]
fn no_output_means_no_settings() {
    assert_eq!(parse("{}", &flake(), "x86_64-linux", &[]).unwrap(), None);
    assert_eq!(read_value("{}").unwrap(), Settings::default());
}

#[test]
fn reads_what_mk_settings_writes() {
    let settings = read_value(
        r#"{
            "requireCommitted": true,
            "hooks": {
                "beforeRun": {"b": {"command": ["check"]}, "a": {"command": ["true", "x"]}},
                "beforeBuild": {"e": {"command": ["enroll"], "mayChange": ["secrets"]}}
            },
            "sudo": {"passwordCommand": ["pw", "--batch"]},
            "build": {"signingPublicKeyFile": "/etc/nix/key.pub"},
            "path": ["/nix/store/x/bin"]
        }"#,
    )
    .unwrap();
    assert!(settings.require_committed);
    let names: Vec<_> = settings.hooks.before_run.keys().cloned().collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(settings.hooks.before_build["e"].may_change, ["secrets"]);
    assert_eq!(
        settings.sudo.password_command,
        Some(vec!["pw".to_string(), "--batch".to_string()])
    );
    assert_eq!(
        settings.build.signing_public_key_file.as_deref(),
        Some("/etc/nix/key.pub")
    );
    assert_eq!(settings.path, ["/nix/store/x/bin"]);
}

/// An older belay must stop at every level instead of ignoring what it does not know.
#[test]
fn an_unknown_setting_names_it_and_the_belay_to_run() {
    for value in [
        r#"{"newRule":true}"#,
        r#"{"hooks":{"newRule":{}}}"#,
        r#"{"hooks":{"beforeRun":{"x":{"command":["x"],"newRule":1}}}}"#,
        r#"{"sudo":{"newRule":1}}"#,
        r#"{"build":{"newRule":1}}"#,
    ] {
        let error = read_value(value).unwrap_err();
        assert_eq!(error.exit, exit::REFUSED);
        let text = error.to_string();
        assert!(text.contains("newRule"), "{text}");
        assert!(
            text.contains("nix run --inputs-from /srv/infra belay -- deploy gw"),
            "{text}"
        );
    }
}

#[test]
fn a_changed_type_gives_the_same_message() {
    let text = read_value(r#"{"requireCommitted":"yes"}"#)
        .unwrap_err()
        .to_string();
    assert!(text.contains("--inputs-from"), "{text}");
}

#[test]
fn settings_for_other_systems_only_are_refused() {
    let error = parse(
        r#"{"systems":["aarch64-linux"]}"#,
        &flake(),
        "x86_64-linux",
        &[],
    )
    .unwrap_err();
    assert_eq!(error.exit, exit::REFUSED);
    let text = error.to_string();
    assert!(text.contains("aarch64-linux"), "{text}");
    assert!(text.contains("x86_64-linux"), "{text}");
}

#[test]
fn the_evaluation_reads_the_root_of_a_flake_or_file() {
    let argv = eval_command(&flake(), "x86_64-linux");
    assert!(argv.contains(&"/srv/infra#.".to_string()), "{argv:?}");
    assert!(argv.contains(&"--no-write-lock-file".to_string()));
    let file = Source::File {
        path: "hosts.nix".into(),
        attr: "nodes".into(),
    };
    let argv = eval_command(&file, "x86_64-linux");
    let index = argv.iter().position(|word| word == "--file").unwrap();
    assert_eq!(argv[index + 1..index + 3], ["hosts.nix", ""]);
}
