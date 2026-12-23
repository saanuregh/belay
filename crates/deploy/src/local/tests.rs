use super::show::{build_command, plain_switch};
use super::*;

fn flake(reference: &str) -> Source {
    Source::Flake(reference.into())
}

#[test]
fn the_build_links_its_result_and_never_writes_the_lock_file() {
    let extra = vec!["--show-trace".to_string()];
    let argv = build_command(&flake("/f"), "desk", "/run/link", &extra, true);
    assert!(
        argv.contains(&"--no-write-lock-file".to_string()),
        "{argv:?}"
    );
    let link = argv.iter().position(|word| word == "--out-link").unwrap();
    assert_eq!(argv[link + 1], "/run/link");
    let system = r#"/f#nixosConfigurations."desk".config.system.build.toplevel"#;
    assert!(argv.contains(&system.to_string()), "{argv:?}");
    assert!(argv.contains(&"internal-json".to_string()), "{argv:?}");
    assert_eq!(argv.last().unwrap(), "--show-trace");
    let plain = build_command(&flake("/f"), "desk", "/run/link", &[], false);
    assert!(!plain.contains(&"internal-json".to_string()), "{plain:?}");
}

#[test]
fn the_build_of_a_file() {
    let source = Source::File {
        path: "hosts.nix".into(),
        attr: "nodes".into(),
    };
    let argv = build_command(&source, "desk", "/l", &[], false);
    let file = argv.iter().position(|word| word == "--file").unwrap();
    assert_eq!(argv[file + 1], "hosts.nix");
    assert_eq!(
        argv[file + 2],
        r#"nodes."desk".config.system.build.toplevel"#
    );
    assert_eq!(
        plain_switch(&source, "desk", DeployGoal::Boot, &[]),
        "sudo nixos-rebuild boot --file hosts.nix --attr nodes.desk"
    );
}

#[test]
fn the_way_out_keeps_the_options_and_is_quoted_for_the_shell() {
    assert_eq!(
        plain_switch(
            &flake("/f"),
            "desk",
            DeployGoal::Switch,
            &["--impure".to_string()]
        ),
        "sudo nixos-rebuild switch --flake '/f#desk' --impure"
    );
}
