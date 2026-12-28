use super::*;

fn target(user: Option<&str>) -> Target {
    Target {
        address: "gw.example.net".to_string(),
        user: user.map(str::to_string),
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn argv_puts_options_user_address_and_one_quoted_command() {
    let remote = strings(&["nix", "build", "/nix/store/x.drv^out", "--no-link"]);
    assert_eq!(
        argv(&target(Some("sr")), Connection::Shared, &remote),
        strings(&[
            "ssh",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=3",
            "-l",
            "sr",
            "--",
            "gw.example.net",
            "nix build /nix/store/x.drv'^out' --no-link",
        ])
    );
}

#[test]
fn a_fresh_connection_never_shares_a_master() {
    let argv = argv(&target(None), Connection::Fresh, &strings(&["true"]));
    assert_eq!(
        argv,
        strings(&[
            "ssh",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=5",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "--",
            "gw.example.net",
            "true",
        ])
    );
}

#[test]
fn without_a_user_ssh_config_decides() {
    let argv = argv(&target(None), Connection::Shared, &strings(&["id", "-u"]));
    assert!(!argv.contains(&"-l".to_string()));
    assert_eq!(argv.last().unwrap(), "id -u");
}

#[test]
fn quote_keeps_every_word_intact_for_a_posix_shell() {
    let cases: &[&[&str]] = &[
        &["a", "b-c_d/e.f:g,h=i@j%k+l"],
        &[""],
        &["it's"],
        &["$HOME", "a b", "*"],
        &["--prompt="],
        &["nix", "build", "/nix/store/x.drv^out", "--no-link"],
    ];
    for case in cases {
        let words = strings(case);
        let quoted = quote(&words);
        assert_eq!(shlex::split(&quoted).unwrap(), words, "quoted: {quoted}");
    }
    assert_eq!(quote(&strings(&[""])), "''");
    assert_eq!(quote(&strings(&["$HOME", "a b", "*"])), "'$HOME' 'a b' '*'");
}

proptest::proptest! {
    #[test]
    fn quote_round_trips_any_non_nul_words(
        words in proptest::collection::vec("[^\\x00]{0,32}", 1..8)
    ) {
        let quoted = quote(&words);
        let parsed = shlex::split(&quoted);
        proptest::prop_assert_eq!(parsed, Some(words));
    }
}

#[test]
fn store_url_names_the_login_user_when_set() {
    assert_eq!(store_url(&target(Some("sr"))), "ssh-ng://sr@gw.example.net");
    assert_eq!(store_url(&target(None)), "ssh-ng://gw.example.net");
    let v6 = |address: &str, user: Option<&str>| Target {
        address: address.to_string(),
        user: user.map(str::to_string),
    };
    assert_eq!(
        store_url(&v6("2001:db8::1", None)),
        "ssh-ng://[2001:db8::1]"
    );
    assert_eq!(
        store_url(&v6("2001:db8::1", Some("deploy"))),
        "ssh-ng://deploy@[2001:db8::1]"
    );
    assert_eq!(
        store_url(&v6("fe80::1%eth0", Some("ops"))),
        "ssh-ng://ops@[fe80::1%eth0]"
    );
}

#[test]
fn rejects_option_injection_in_address_or_user() {
    assert!(validate_address("gw.example.net").is_ok());
    assert!(validate_address("2001:db8::1").is_ok());
    for bad in ["", "-oProxyCommand=id", "a b", "host\nid"] {
        assert!(validate_address(bad).is_err(), "{bad:?}");
    }
    assert!(validate_user("deploy").is_ok());
    for bad in ["", "-o", "user@host", "a b"] {
        assert!(validate_user(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn nix_sshopts_adds_the_same_options_to_the_operators_own() {
    let options = "-o ConnectTimeout=10 -o ServerAliveInterval=5 -o ServerAliveCountMax=3";
    assert_eq!(nix_sshopts(None), options);
    assert_eq!(nix_sshopts(Some("")), options);
    assert_eq!(nix_sshopts(Some("-i /k")), format!("-i /k {options}"));
}

#[test]
fn output_tells_an_unreachable_host_from_a_failed_command() {
    let output = |code| Output {
        code,
        stdout: String::new(),
        stderr: String::new(),
    };
    assert!(output(Some(0)).success());
    assert!(!unreachable(&output(Some(1))));
    assert!(unreachable(&output(Some(UNREACHABLE))));
    assert!(!output(None).success());
}

#[test]
fn the_reason_is_what_ssh_said_last_without_the_address() {
    let refused = "Warning: x\r\nssh: connect to host gw port 22: Connection refused\r\n";
    assert_eq!(reason(refused), "Connection refused");
    assert_eq!(
        reason("root@gw: Permission denied (publickey).\n"),
        "root@gw: Permission denied (publickey)."
    );
    assert_eq!(reason(""), "ssh gave no reason");
    let held = "To authenticate, visit: https://x Connection to 192.0.2.7 port 22 timed out\n";
    assert_eq!(reason(held), "the login was not finished in time");
    for none in [refused, held, "Timeout, server gw not responding.\n"] {
        assert!(no_connection(none), "{none}");
    }
    // A login that may ask can still get in, whatever the server's own message says.
    let banner = "Idle sessions are timed out after 10 minutes.\n";
    assert!(!no_connection(&format!(
        "{banner}gw: Permission denied (publickey).\n"
    )));
}

#[test]
fn a_login_that_ran_out_of_time_may_have_asked_for_something() {
    let end = "Connection to 192.0.2.7 port 22 timed out";
    let link = "# To authenticate, visit: https://x";
    for (stderr, expected) in [
        (format!("{link}\n{end}\n"), Some(true)),
        (format!("{link}{end}\n"), Some(true)),
        (
            format!("{link}\nTimeout, server gw not responding.\n"),
            Some(true),
        ),
        (format!("{end}\n"), Some(false)),
        (
            format!("Warning: Permanently added 'gw'.\n{end}\n"),
            Some(false),
        ),
        (
            "ssh: connect to host gw port 22: Connection timed out\n".to_string(),
            None,
        ),
        (
            "root@gw: Permission denied (publickey).\n".to_string(),
            None,
        ),
    ] {
        assert_eq!(
            ran_out(&stderr).map(|held| held.asked),
            expected,
            "{stderr}"
        );
    }
}
