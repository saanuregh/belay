use super::*;

fn metadata(url: &str, resolved: &str, revision: &str) -> Flake {
    Flake::parse(&format!(
        r#"{{"url":"{url}","resolved":{resolved},"revision":{revision},"locks":{{}}}}"#
    ))
    .unwrap()
}

#[test]
fn the_variable_wins_over_the_current_folder_and_says_so() {
    let source = |variable: Option<&str>, here: Option<&str>| {
        default_source(variable.map(OsStr::new), here.map(Path::new)).unwrap()
    };
    assert_eq!(source(None, Some("/a")), (Source::default(), None));
    assert_eq!(source(Some(""), Some("/a")), (Source::default(), None));
    let (chosen, note) = source(Some("/srv/infra"), None);
    assert_eq!(chosen, Source::Flake("/srv/infra".into()));
    assert_eq!(note.unwrap(), "using /srv/infra (BELAY_FLAKE)");
    let (_, note) = source(Some("/srv/infra/"), Some("/srv/infra"));
    assert!(!note.unwrap().contains("not the flake here"));
    let (_, note) = source(Some("/srv/infra"), Some("/srv/copy"));
    assert!(note.unwrap().contains("--flake ."));
    let (chosen, _) = source(Some("github:org/infra"), None);
    assert_eq!(chosen, Source::Flake("github:org/infra".into()));
}

#[test]
fn a_relative_variable_is_a_usage_error() {
    let error = default_source(Some(OsStr::new("./infra")), None).unwrap_err();
    assert_eq!(error.exit, belay_protocol::exit::USAGE);
    assert!(error.message.contains("./infra"));
}

#[test]
fn without_any_flake_the_error_names_both_ways_to_give_one() {
    for variable in [None, Some(OsStr::new(""))] {
        let error = default_source(variable, None).unwrap_err();
        assert_eq!(error.exit, belay_protocol::exit::USAGE);
        assert!(error.message.contains("--flake"), "{}", error.message);
        assert!(error.message.contains(FLAKE_ENV), "{}", error.message);
    }
}

#[test]
fn a_clean_checkout_has_a_folder_and_a_revision() {
    let flake = metadata(
        "git+file:///srv/a%20b?dir=infra&ref=refs/heads/main&rev=abc",
        r#"{"type":"git","url":"file:///srv/a%20b","dir":"infra"}"#,
        r#""abc""#,
    );
    assert_eq!(
        flake.place,
        Place::Checkout {
            root: "/srv/a b".into(),
            dir: "infra".into()
        }
    );
    assert_eq!(flake.folder().unwrap(), Path::new("/srv/a b/infra"));
    assert_eq!(flake.revision.as_deref(), Some("abc"));
    assert_eq!(
        flake.at("def"),
        Source::Commit("git+file:///srv/a%20b?dir=infra&rev=def".into())
    );
}

#[test]
fn a_commit_named_by_its_revision_is_not_the_checkout() {
    let flake = metadata(
        "git+file:///srv/infra?rev=abc",
        r#"{"type":"git","url":"file:///srv/infra","rev":"abc"}"#,
        r#""abc""#,
    );
    assert_eq!(flake.place, Place::Remote { dir: String::new() });
    let flake = metadata(
        "github:org/infra/abc?dir=nix",
        r#"{"type":"github","owner":"org","repo":"infra","dir":"nix"}"#,
        r#""abc""#,
    );
    assert_eq!(flake.place, Place::Remote { dir: "nix".into() });
}

#[test]
fn a_folder_outside_git_has_no_revision() {
    let flake = metadata(
        "path:/srv/infra?lastModified=1",
        r#"{"type":"path","path":"/srv/infra"}"#,
        "null",
    );
    assert_eq!(flake.place, Place::Folder("/srv/infra".into()));
    assert_eq!(flake.revision, None);
}

#[test]
fn lfs_is_read_from_the_locked_url() {
    let with = |url: &str| metadata(url, r#"{"type":"git","url":"file:///r"}"#, "null");
    assert!(with("git+file:///r?lfs=1&rev=a").fetches_lfs());
    assert!(!with("git+file:///r?rev=a").fetches_lfs());
}

#[test]
fn the_locked_belay_is_the_input_of_that_name() {
    let read = |inputs: &str| {
        let locks = format!(
            r#"{{"root":"root","nodes":{{"root":{{"inputs":{inputs}}},"belay_2":{{
                "locked":{{"lastModified":1798280220,"rev":"a"}},
                "original":{{"type":"github","owner":"o","repo":"belay"}}}}}}}}"#
        );
        locked_input(&serde_json::from_str(&locks).unwrap(), "belay")
    };
    let belay = read(r#"{"belay":"belay_2"}"#).unwrap();
    assert_eq!(belay.made, 1_798_280_220);
    assert_eq!(belay.original["repo"], "belay");
    assert_eq!(read(r#"{"deploy":"belay_2"}"#), None);
    assert_eq!(
        read(r#"{"belay":["infra","belay"]}"#),
        None,
        "a followed one"
    );
}
