use super::*;

#[test]
fn status_entries_become_lines_and_a_rename_names_both_paths() {
    let text = " M flake.nix\0R  new.nix\0old.nix\0?? a file\0";
    assert_eq!(
        status_lines(text),
        [
            "   M flake.nix",
            "  R  new.nix (from old.nix)",
            "  ?? a file"
        ]
    );
    assert!(status_lines("").is_empty());
}

#[test]
fn a_filter_is_found_unless_nix_fetches_lfs() {
    let attributes = "a\0filter\0unspecified\0b\0filter\0lfs\0";
    assert_eq!(
        filtered(attributes, false),
        Some(("b".to_string(), "lfs".to_string()))
    );
    assert_eq!(filtered(attributes, true), None);
    let attributes = "a\0filter\0unset\0secret\0filter\0git-crypt\0";
    assert_eq!(filtered(attributes, true).unwrap().1, "git-crypt");
}

#[test]
fn a_path_is_under_a_file_or_folder_but_not_a_longer_name() {
    let allowed = [".sops.yaml", "infra/secrets"].map(str::to_string);
    assert!(is_under(".sops.yaml", &allowed));
    assert!(is_under("infra/secrets/gw.yaml", &allowed));
    assert!(!is_under("infra/secrets-old/gw.yaml", &allowed));
    assert!(!is_under(".sops.yaml.bak", &allowed));
}
