use super::*;
use crate::inventory::Source;
use crate::ssh::Target;

fn target(user: Option<&str>) -> Target {
    Target {
        address: "gw".to_string(),
        user: user.map(str::to_string),
    }
}

#[test]
fn signature_rejections_are_recognised() {
    assert!(is_signature_error(
        "error: cannot add path '/nix/store/x' because it lacks a signature by a trusted key"
    ));
    assert!(is_signature_error("path '/nix/store/x' is not signed"));
    assert!(!is_signature_error("error: connection reset by peer"));
}

#[test]
fn toplevel_evaluation_reads_drv_and_out_of_the_named_hosts() {
    let argv = toplevels_command(
        &Source::Flake(".".into()),
        &["gw".to_string(), "web-1".to_string()],
    );
    assert!(argv.contains(&".#nixosConfigurations".to_string()));
    let apply = &argv[argv.iter().position(|word| word == "--apply").unwrap() + 1];
    assert!(apply.contains("toplevel.drvPath"), "{apply}");
    assert!(apply.contains("toplevel.outPath"), "{apply}");
    assert!(
        apply.contains(r#""gw""#) && apply.contains(r#""web-1""#),
        "{apply}"
    );
}

#[test]
fn a_build_needs_the_system_of_every_requested_host() {
    let json = r#"{"gw":{"drv":"/nix/store/g.drv","out":"/nix/store/g"},
                   "web-1":{"drv":"/nix/store/w.drv","out":"/nix/store/w"}}"#;
    let evaluated = parse_toplevels(json).unwrap();
    let parsed = all_of(evaluated.clone(), &["gw".to_string()]).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed["gw"].drv, "/nix/store/g.drv");
    assert_eq!(parsed["gw"].out, "/nix/store/g");
    let error = all_of(evaluated, &["nope".to_string()]).unwrap_err();
    assert!(error.message.contains("nope"));
}

#[test]
fn local_build_builds_each_derivation_once() {
    let argv = local_build_command(&[
        "/nix/store/a.drv".to_string(),
        "/nix/store/b.drv".to_string(),
        "/nix/store/a.drv".to_string(),
    ]);
    let tail: Vec<&str> = argv
        .iter()
        .map(String::as_str)
        .skip_while(|w| *w != "build")
        .collect();
    assert_eq!(
        tail,
        [
            "build",
            "--no-link",
            "--print-out-paths",
            "/nix/store/a.drv^out",
            "/nix/store/b.drv^out"
        ]
    );
}

#[test]
fn copies_substitute_on_the_destination_and_skip_signatures_only_for_trusted_logins() {
    let signed = copy_command(&target(Some("sr")), "/nix/store/g", true);
    let tail: Vec<&str> = signed
        .iter()
        .map(String::as_str)
        .skip_while(|w| *w != "copy")
        .collect();
    assert_eq!(
        tail,
        [
            "copy",
            "--to",
            "ssh-ng://sr@gw",
            "--substitute-on-destination",
            "/nix/store/g"
        ]
    );
    let trusted = copy_command(&target(None), "/nix/store/g", false);
    assert!(trusted.contains(&"--no-check-sigs".to_string()));
    assert!(trusted.contains(&"ssh-ng://gw".to_string()));
}

#[test]
fn the_target_lane_copies_the_derivation_then_builds_it_there() {
    let copy = copy_derivation_command(&target(Some("sr")), "/nix/store/g.drv");
    let tail: Vec<&str> = copy
        .iter()
        .map(String::as_str)
        .skip_while(|w| *w != "copy")
        .collect();
    assert_eq!(
        tail,
        [
            "copy",
            "--derivation",
            "--to",
            "ssh-ng://sr@gw",
            "/nix/store/g.drv"
        ]
    );
    let remote = remote_build_command("/nix/store/g.drv");
    let tail: Vec<&str> = remote
        .iter()
        .map(String::as_str)
        .skip_while(|w| *w != "build")
        .collect();
    assert_eq!(
        tail,
        [
            "build",
            "/nix/store/g.drv^out",
            "--no-link",
            "--print-out-paths"
        ]
    );
}

#[test]
fn built_output_must_contain_the_evaluated_path() {
    let toplevel = Toplevel {
        drv: "/nix/store/g.drv".into(),
        out: "/nix/store/g".into(),
    };
    assert!(check_built("/nix/store/x\n/nix/store/g\n", &toplevel, "gw").is_ok());
    let error = check_built("/nix/store/x\n", &toplevel, "gw").unwrap_err();
    assert!(error.message.contains("/nix/store/g"), "{error}");
}
