use belay_protocol::{PROTOCOL, exit};

use super::*;

/// The evaluation's JSON for a few hosts: `gw` has two addresses and wave 900, `web-1`/`web-2`
/// are tagged `web`, `canary` is in wave -1, `laptop` has no `belay.enable`, and `desk` is never
/// deployed.
fn fixture() -> String {
    let deploy = |addresses: &str, tags: &str, wave: i64| {
        format!(
            r#"{{"addresses":{addresses},"user":null,"tags":{tags},"wave":{wave},"buildOn":"auto",
               "checks":{{}},"restart":{{"when":"ask","message":null,"timeout":300}}}}"#
        )
    };
    let host = |deploy: String| {
        format!(r#"{{"enable":true,"deploy":{deploy},"protocols":[1],"system":"x86_64-linux"}}"#)
    };
    format!(
        r#"{{"web-2":{},"gw":{},"web-1":{},"canary":{},"laptop":{{"enable":false}},
            "desk":{{"enable":false,"switchesItself":true}}}}"#,
        host(deploy("[]", r#"["web"]"#, 0)),
        host(deploy(r#"["gw-a","gw-b"]"#, "[]", 900)),
        host(deploy("[]", r#"["web","eu"]"#, 0)),
        host(deploy("[]", "[]", -1)),
    )
}

fn inventory() -> Inventory {
    parse(&fixture(), &Source::default()).unwrap()
}

fn names(hosts: &[Host]) -> Vec<&str> {
    hosts.iter().map(|host| host.name.as_str()).collect()
}

fn selection(selectors: &[&str]) -> Selection {
    Selection {
        selectors: selectors.iter().map(|text| Selector::parse(text)).collect(),
        all: false,
    }
}

#[test]
fn parse_keeps_enabled_hosts_in_name_order() {
    let inventory = inventory();
    assert_eq!(names(&inventory.hosts), ["canary", "gw", "web-1", "web-2"]);
    assert_eq!(inventory.disabled, ["laptop"]);
    assert_eq!(inventory.switch_themselves, ["desk"]);
    let gw = &inventory.hosts[1];
    assert_eq!(gw.protocols, [1]);
    assert_eq!(gw.system, "x86_64-linux");
    assert_eq!(gw.deploy.build_on, BuildOn::Auto);
    assert_eq!(gw.deploy.restart.when, RestartWhen::Ask);
}

#[test]
fn empty_addresses_default_to_the_attribute_name() {
    let inventory = inventory();
    assert_eq!(inventory.hosts[0].deploy.addresses, ["canary"]);
    assert_eq!(inventory.hosts[1].deploy.addresses, ["gw-a", "gw-b"]);
}

#[test]
fn parse_rejects_an_enabled_host_without_deploy_facts() {
    let error = parse(r#"{"a":{"enable":true}}"#, &Source::default()).unwrap_err();
    assert!(error.to_string().contains("`a`"), "{error}");
    assert!(parse("[", &Source::default()).unwrap_err().source.is_some());
}

#[test]
fn selector_kinds() {
    assert_eq!(Selector::parse("gw"), Selector::Name("gw".into()));
    assert_eq!(Selector::parse("web-*"), Selector::Glob("web-*".into()));
    assert_eq!(Selector::parse("@web"), Selector::Tag("web".into()));
}

#[test]
fn globs() {
    assert!(glob_matches("web-*", "web-1"));
    assert!(glob_matches("*", "anything"));
    assert!(glob_matches("*-1", "web-1"));
    assert!(glob_matches("w*b*1", "web-1"));
    assert!(glob_matches("web-*", "web-"));
    assert!(!glob_matches("web-*", "gw"));
    assert!(!glob_matches("*-2", "web-1"));
    assert!(!glob_matches("web", "web-1"));
    assert!(glob_matches("a*a", "aa"));
    assert!(!glob_matches("a*a", "a"));
}

#[test]
fn select_by_name_glob_and_tag() {
    let inventory = inventory();
    let pick = |selectors: &[&str]| select(&inventory, &selection(selectors)).unwrap();
    assert_eq!(names(&pick(&["gw"])), ["gw"]);
    assert_eq!(names(&pick(&["web-*"])), ["web-1", "web-2"]);
    assert_eq!(names(&pick(&["@eu"])), ["web-1"]);
    assert_eq!(
        names(&pick(&["web-2", "@web", "canary"])),
        ["canary", "web-1", "web-2"]
    );
}

#[test]
fn select_all() {
    let all = Selection {
        selectors: vec![],
        all: true,
    };
    assert_eq!(
        names(&select(&inventory(), &all).unwrap()),
        ["canary", "gw", "web-1", "web-2"]
    );
}

#[test]
fn no_selector_lists_the_eligible_hosts() {
    let error = select(&inventory(), &selection(&[])).unwrap_err();
    assert_eq!(error.exit, exit::USAGE);
    let text = error.to_string();
    assert!(text.contains("--all"), "{text}");
    assert!(text.contains("canary, gw, web-1, web-2"), "{text}");
    assert!(!text.contains("laptop"), "{text}");
}

#[test]
fn a_selector_matching_nothing_is_a_usage_error() {
    for selector in ["nope", "db-*", "@db"] {
        let error = select(&inventory(), &selection(&["gw", selector])).unwrap_err();
        assert_eq!(error.exit, exit::USAGE);
        assert!(error.to_string().contains(selector), "{error}");
    }
}

#[test]
fn a_host_without_belay_enable_is_never_selected() {
    let error = select(&inventory(), &selection(&["laptop"])).unwrap_err();
    assert_eq!(error.exit, exit::USAGE);
    assert!(error.to_string().contains("belay.enable"), "{error}");
    let everything = select(&inventory(), &selection(&["*"])).unwrap();
    assert!(!names(&everything).contains(&"laptop"));
}

#[test]
fn a_host_that_is_never_deployed_says_how_to_switch_it() {
    let error = select(&inventory(), &selection(&["gw", "desk"])).unwrap_err();
    assert_eq!(error.exit, exit::USAGE);
    let text = error.to_string();
    assert!(text.contains("belay.deploy.enable"), "{text}");
    assert!(text.contains("`belay switch` on it"), "{text}");
    let everything = select(&inventory(), &selection(&["*"])).unwrap();
    assert!(!names(&everything).contains(&"desk"));
}

#[test]
fn no_enabled_host_at_all() {
    let empty = parse(r#"{"laptop":{"enable":false}}"#, &Source::default()).unwrap();
    let error = select(&empty, &selection(&[])).unwrap_err();
    assert_eq!(error.exit, exit::USAGE);
    assert!(error.to_string().contains("belay.enable"), "{error}");
}

#[test]
fn only_plain_names_restrict_the_evaluation() {
    assert_eq!(
        selection(&["gw", "web-1"]).names_only(),
        Some(vec!["gw".to_string(), "web-1".to_string()])
    );
    assert_eq!(selection(&["gw", "@web"]).names_only(), None);
    assert_eq!(selection(&["web-*"]).names_only(), None);
    assert_eq!(selection(&[]).names_only(), None);
    let all = Selection {
        selectors: vec![],
        all: true,
    };
    assert_eq!(all.names_only(), None);
}

#[test]
fn waves_ascend_and_ties_keep_name_order() {
    let hosts = inventory().hosts;
    let waves = waves(hosts);
    let shape: Vec<(i64, Vec<&str>)> = waves
        .iter()
        .map(|wave| (wave.number, names(&wave.hosts)))
        .collect();
    assert_eq!(
        shape,
        [
            (-1, vec!["canary"]),
            (0, vec!["web-1", "web-2"]),
            (900, vec!["gw"])
        ]
    );
}

#[test]
fn protocol_mismatch_names_both_sides() {
    let mut hosts = inventory().hosts;
    assert!(check_protocols(&Source::default(), &hosts).is_ok());
    hosts[1].protocols = vec![PROTOCOL + 1, PROTOCOL + 2];
    let error = check_protocols(&Source::default(), &hosts).unwrap_err();
    assert_eq!(error.exit, exit::REFUSED);
    let text = error.to_string();
    assert!(text.contains("gw"), "{text}");
    assert!(
        text.contains(&format!("{}, {}", PROTOCOL + 1, PROTOCOL + 2)),
        "{text}"
    );
    assert!(text.contains(&format!("speaks {PROTOCOL}")), "{text}");
}

#[test]
fn eval_command_for_a_flake() {
    let argv = eval_command(&Source::default(), None);
    assert_eq!(argv[0], "nix");
    assert!(
        argv.contains(&".#nixosConfigurations".to_string()),
        "{argv:?}"
    );
    assert!(argv.contains(&"--json".to_string()));
    let apply = argv.iter().position(|arg| arg == "--apply").unwrap();
    assert_eq!(argv[apply + 1], apply_expression(None));
    let argv = eval_command(&Source::Flake("github:o/r".into()), None);
    assert!(
        argv.contains(&"github:o/r#nixosConfigurations".to_string()),
        "{argv:?}"
    );
}

#[test]
fn eval_command_for_a_file() {
    let source = Source::File {
        path: "./hosts.nix".into(),
        attr: "nodes".into(),
    };
    let argv = eval_command(&source, None);
    let file = argv.iter().position(|arg| arg == "--file").unwrap();
    assert_eq!(argv[file + 1], "./hosts.nix");
    assert_eq!(argv[file + 2], "nodes");
}

#[test]
fn apply_reads_only_deploy_facts() {
    let all = apply_expression(None);
    for path in [
        "config.belay.enable",
        "config.belay.deploy",
        "deploy.enable",
        "config.belay.protocols",
        "pkgs.stdenv.hostPlatform.system",
    ] {
        assert!(all.contains(path), "{path} in {all}");
    }
    assert!(!all.contains("toplevel"));
    assert!(!all.contains("intersectAttrs"));
}

#[test]
fn apply_restricts_to_named_hosts_and_quotes_them() {
    let names = vec!["gw".to_string(), "we\"ird${x}\\".to_string()];
    let apply = apply_expression(Some(&names));
    assert!(apply.contains("intersectAttrs"), "{apply}");
    assert!(apply.contains(r#""gw""#), "{apply}");
    assert!(apply.contains(r#""we\"ird\${x}\\""#), "{apply}");
}
