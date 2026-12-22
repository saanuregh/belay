use std::collections::BTreeMap;

use belay_protocol::exit;

use super::*;

#[test]
fn no_variable_means_defaults() {
    let settings = load_from(None).unwrap();
    assert_eq!(settings, Settings::default());
    assert_eq!(settings.schema, SCHEMA);
    assert!(settings.hooks.before_run.is_empty());
    assert_eq!(settings.sudo.password_command, None);
}

#[test]
fn reads_the_mk_deploy_shape() {
    let text = r#"{
        "schema": 1,
        "hooks": {
            "beforeRun": {"b-clean": ["check-clean"], "a-first": ["true", "x"]},
            "beforeBuild": {}, "beforeActivate": {}, "afterHost": {"note": ["echo"]}, "afterRun": {}
        },
        "sudo": {"passwordCommand": ["pw", "--batch"]},
        "build": {"signingPublicKeyFile": "/etc/nix/key.pub"}
    }"#;
    let settings = parse(text, "test").unwrap();
    let names: Vec<_> = settings.hooks.before_run.keys().cloned().collect();
    assert_eq!(names, ["a-first", "b-clean"]);
    assert_eq!(
        settings.hooks.after_host,
        BTreeMap::from([("note".to_string(), vec!["echo".to_string()])])
    );
    assert_eq!(
        settings.sudo.password_command,
        Some(vec!["pw".to_string(), "--batch".to_string()])
    );
    assert_eq!(
        settings.build.signing_public_key_file.as_deref(),
        Some("/etc/nix/key.pub")
    );
}

#[test]
fn reads_nulls_as_unset() {
    let text = r#"{"schema":1,"hooks":{},"sudo":{"passwordCommand":null},"build":{"signingPublicKeyFile":null}}"#;
    assert_eq!(parse(text, "test").unwrap(), Settings::default());
}

#[test]
fn unknown_schema_asks_to_update_belay() {
    let error = parse(r#"{"schema": 2}"#, "/nix/store/x-belay-settings.json").unwrap_err();
    assert_eq!(error.exit, exit::REFUSED);
    let text = error.to_string();
    assert!(text.contains("schema 2"), "{text}");
    assert!(text.contains("update belay"), "{text}");
    assert!(text.contains("/nix/store/x-belay-settings.json"), "{text}");
}

#[test]
fn missing_schema_and_bad_json_are_errors() {
    assert!(parse("{}", "test").is_err());
    let error = parse("{", "test").unwrap_err();
    assert!(error.source.is_some());
}

#[test]
fn unreadable_file_names_the_path() {
    let path = std::env::temp_dir().join("belay-settings-test-missing.json");
    let error = load_from(Some(path.clone().into_os_string())).unwrap_err();
    assert!(error.to_string().contains(&*path.to_string_lossy()));
    assert!(error.source.is_some());
}

#[test]
fn reads_a_file() {
    let path =
        std::env::temp_dir().join(format!("belay-settings-test-{}.json", std::process::id()));
    std::fs::write(&path, r#"{"schema":1,"sudo":{"passwordCommand":["pw"]}}"#).unwrap();
    let settings = load_from(Some(path.clone().into_os_string()));
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        settings.unwrap().sudo.password_command,
        Some(vec!["pw".to_string()])
    );
}
