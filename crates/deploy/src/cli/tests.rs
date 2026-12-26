use belay_protocol::exit;

use super::*;

fn run(args: &str) -> Result<Cli> {
    let args: Vec<String> = args.split_whitespace().map(str::to_string).collect();
    parse(&args, None)
}

/// On the machine `desk`, which is on belay.
fn run_on_desk(args: &str) -> Result<Cli> {
    let args: Vec<String> = args.split_whitespace().map(str::to_string).collect();
    parse(&args, Some("desk"))
}

fn usage_error(args: &str) -> String {
    let error = run(args).unwrap_err();
    assert_eq!(error.exit, exit::USAGE, "{args}: {error}");
    error.to_string()
}

fn names(selectors: &[&str]) -> Selection {
    Selection {
        selectors: selectors.iter().map(|text| Selector::parse(text)).collect(),
        all: false,
    }
}

#[test]
fn plan_with_selectors_and_globals_anywhere() {
    let cli =
        run("--json --color always plan gw @web --flake github:o/r web-* -v -v --non-interactive")
            .unwrap();
    assert_eq!(
        cli.command,
        Command::Plan {
            selection: names(&["gw", "@web", "web-*"]),
            diff: false,
        }
    );
    assert_eq!(
        cli.global,
        Global {
            source: Source::Flake("github:o/r".into()),
            json: true,
            non_interactive: true,
            verbose: 2,
            color: ColorMode::Always,
        }
    );
}

#[test]
fn defaults() {
    let cli = run("plan --all").unwrap();
    assert_eq!(cli.global, Global::default());
    assert_eq!(cli.global.source, Source::Flake(".".into()));
    assert_eq!(
        cli.command,
        Command::Plan {
            selection: Selection {
                selectors: vec![],
                all: true
            },
            diff: false,
        }
    );
    assert_eq!(
        run("plan --diff --all").unwrap().command,
        Command::Plan {
            selection: Selection {
                selectors: vec![],
                all: true
            },
            diff: true,
        }
    );
    usage_error("plan --diff --json --all");
}

#[test]
fn equals_form_and_file_source() {
    let cli = run("status --file=./hosts.nix --attr nodes a").unwrap();
    assert_eq!(
        cli.global.source,
        Source::File {
            path: "./hosts.nix".into(),
            attr: "nodes".into()
        }
    );
    assert_eq!(
        cli.command,
        Command::Status {
            selection: names(&["a"]),
            watch: false,
        }
    );
}

#[test]
fn source_mistakes() {
    usage_error("plan a --file x.nix");
    usage_error("plan a --attr nodes");
    usage_error("plan a --flake . --file x.nix --attr n");
    usage_error("plan a --flake");
}

#[test]
fn help_version_and_completions() {
    assert_eq!(
        run("--help").unwrap().command,
        Command::Help {
            topic: None,
            long: true,
        }
    );
    assert_eq!(
        run("deploy -h").unwrap().command,
        Command::Help {
            topic: Some("deploy".into()),
            long: false,
        }
    );
    assert_eq!(
        run("help switch").unwrap().command,
        Command::Help {
            topic: Some("switch".into()),
            long: true,
        }
    );
    assert_eq!(run("--version").unwrap().command, Command::Version);
    assert_eq!(run("-V").unwrap().command, Command::Version);
    assert_eq!(run("generations").unwrap().command, Command::Generations);
    assert_eq!(run("check").unwrap().command, Command::CheckHere);
    assert_eq!(
        run("check --all").unwrap().command,
        Command::Check(Selection {
            selectors: vec![],
            all: true,
        })
    );
    assert_eq!(
        run("completions zsh").unwrap().command,
        Command::Completions(CompletionsOptions {
            shell: "zsh".into(),
            install: false,
            force: false,
        })
    );
    assert_eq!(
        run("completion fish --install --force").unwrap().command,
        Command::Completions(CompletionsOptions {
            shell: "fish".into(),
            install: true,
            force: true,
        })
    );
    usage_error("completions csh");
    usage_error("completions zsh --force");
    usage_error("generations extra");
    let typo = run("deply gw").unwrap_err();
    assert_eq!(typo.hint.as_deref(), Some("did you mean `belay deploy`?"));
    let opt_typo = run("deploy gw --parralel 2").unwrap_err();
    assert_eq!(opt_typo.hint.as_deref(), Some("did you mean `--parallel`?"));

    let overview = render_help(None, true, Palette::plain());
    assert!(overview.contains("belay deploy"), "{overview}");
    assert!(overview.contains("belay switch"), "{overview}");
    assert!(overview.contains("The fleet:"), "{overview}");
    assert!(!overview.contains("Commands:"), "{overview}");
    assert!(!overview.contains('\x1b'));
    let styled_help = render_help(Some("deploy"), true, Palette::styled());
    assert!(styled_help.contains('\x1b'));
    assert!(styled_help.contains("--parallel"));

    let spec = handle_protocol_requests(&[OsString::from("__usage_spec__")]).unwrap();
    assert!(spec.contains("cmd deploy"), "{spec}");
}

#[test]
fn command_mistakes() {
    assert!(usage_error("--json").contains("no command given"));
    assert!(usage_error("frobnicate").contains("frobnicate"));
    assert!(usage_error("plan --bogus").contains("--bogus"));
    usage_error("plan --all gw");
    usage_error("plan --restart auto gw");
}

#[test]
fn deploy_options() {
    let cli = run(
        "deploy @web --ask --restart auto --parallel 3 --keep-going --build-on target \
         --address gw=192.168.1.1 --address=web-1=10.0.0.2 --goal boot",
    )
    .unwrap();
    let mut addresses = BTreeMap::new();
    addresses.insert("gw".to_string(), "192.168.1.1".to_string());
    addresses.insert("web-1".to_string(), "10.0.0.2".to_string());
    assert_eq!(
        cli.command,
        Command::Deploy(
            names(&["@web"]),
            DeployOptions {
                restart: Some(RestartWhen::Auto),
                parallel: 3,
                keep_going: true,
                build_on: Some(BuildOn::Target),
                addresses,
                goal: DeployGoal::Boot,
                ask: true,
                pick: false,
            }
        )
    );
    assert_eq!(
        run("deploy --all").unwrap().command,
        Command::Deploy(
            Selection {
                selectors: vec![],
                all: true
            },
            DeployOptions::default()
        )
    );
}

#[test]
fn deploy_option_mistakes() {
    assert!(usage_error("deploy a --restart sometimes").contains("sometimes"));
    usage_error("deploy a --parallel 0");
    usage_error("deploy a --parallel x");
    usage_error("deploy a --build-on cloud");
    usage_error("deploy a --address gw");
    usage_error("deploy a --address =x");
    usage_error("deploy a --address gw=-oProxyCommand=id");
    usage_error("confirm a --address -oProxyCommand=id");
    usage_error("deploy a --goal test");
    usage_error("deploy a --restart");
    usage_error("plan --verbose=2 a");
    usage_error("--help=1");
    usage_error("exec --json gw -- id");
}

#[test]
fn confirm_and_rollback_take_one_host() {
    assert_eq!(
        run("confirm gw --address 10.0.0.1").unwrap().command,
        Command::Confirm {
            host: "gw".into(),
            address: Some("10.0.0.1".into())
        }
    );
    assert_eq!(
        run("rollback gw").unwrap().command,
        Command::Rollback { host: "gw".into() }
    );
    usage_error("confirm");
    usage_error("confirm a b");
    usage_error("confirm @web");
    usage_error("rollback web-*");
    usage_error("rollback --all");
}

#[test]
fn exec_takes_the_command_after_the_separator() {
    assert_eq!(
        run("exec @web --sudo -- systemctl status --json -v")
            .unwrap()
            .command,
        Command::Exec {
            selection: names(&["@web"]),
            sudo: true,
            argv: vec![
                "systemctl".into(),
                "status".into(),
                "--json".into(),
                "-v".into()
            ],
        }
    );
    usage_error("exec gw");
    usage_error("exec gw --");
    usage_error("plan gw -- x");
}

#[test]
fn without_a_host_the_command_is_for_this_machine() {
    let plain = SwitchOptions {
        build: LocalBuild::default(),
        goal: DeployGoal::Switch,
        ask: false,
    };
    assert_eq!(run("switch").unwrap().command, Command::Switch(plain));
    assert_eq!(
        run("switch --ask --goal boot --host desk -- --show-trace --option cores 2")
            .unwrap()
            .command,
        Command::Switch(SwitchOptions {
            build: LocalBuild {
                host: Some("desk".into()),
                nix_args: ["--show-trace", "--option", "cores", "2"]
                    .map(String::from)
                    .to_vec(),
            },
            goal: DeployGoal::Boot,
            ask: true,
        })
    );
    assert_eq!(
        run("build").unwrap().command,
        Command::BuildHere(LocalBuild::default())
    );
    assert_eq!(
        run("rollback").unwrap().command,
        Command::RollbackHere {
            to: None,
            pick: false,
        }
    );
    assert_eq!(
        run("rollback --to 12").unwrap().command,
        Command::RollbackHere {
            to: Some(12),
            pick: false,
        }
    );
    assert_eq!(
        run("rollback --pick").unwrap().command,
        Command::RollbackHere {
            to: None,
            pick: true,
        }
    );
    assert_eq!(
        run("rollback -p").unwrap().command,
        Command::RollbackHere {
            to: None,
            pick: true,
        }
    );
    usage_error("rollback --pick --to 12");
    usage_error("rollback gw --pick");
}

#[test]
fn this_machines_name_is_the_same_as_no_name() {
    for (named, plain) in [
        ("build desk", "build"),
        ("build desk -- --show-trace", "build -- --show-trace"),
        ("rollback desk", "rollback"),
        ("rollback desk --to 3", "rollback --to 3"),
    ] {
        assert_eq!(run_on_desk(named).unwrap(), run(plain).unwrap(), "{named}");
    }
    assert_eq!(
        run_on_desk("build desk gw").unwrap().command,
        Command::Build(names(&["desk", "gw"]))
    );
    assert_eq!(
        run_on_desk("deploy desk").unwrap().command,
        Command::Deploy(names(&["desk"]), DeployOptions::default())
    );
    for mistake in ["build desk --all", "rollback desk --all"] {
        assert_eq!(run_on_desk(mistake).unwrap_err().exit, exit::USAGE);
    }
    // A deployed host that names itself still gets its `--json` line.
    assert_eq!(
        run_on_desk("build desk --json").unwrap().command,
        Command::Build(names(&["desk"]))
    );
}

#[test]
fn status_without_a_selector_is_every_machine() {
    assert_eq!(
        run("status").unwrap().command,
        Command::Status {
            selection: names(&[]),
            watch: false,
        }
    );
    assert_eq!(
        run("status -w gw").unwrap().command,
        Command::Status {
            selection: names(&["gw"]),
            watch: true,
        }
    );
    let bundled = run("status -vw gw").unwrap();
    assert_eq!(bundled.global.verbose, 1);
    assert_eq!(
        bundled.command,
        Command::Status {
            selection: names(&["gw"]),
            watch: true,
        }
    );
    usage_error("status --watch --json");
    assert!(usage_error("status --all").contains("--all"));
}

#[test]
fn a_host_never_mixes_with_the_options_of_this_machine() {
    let error = usage_error("switch gw");
    assert!(error.contains("`belay deploy gw`"), "{error}");
    assert!(error.contains("`--host gw`"), "{error}");
    usage_error("switch --all");
    usage_error("switch --goal test");
    usage_error("switch --json");
    usage_error("switch --ask=yes");
    usage_error("build gw --host desk");
    usage_error("build --all -- --show-trace");
    usage_error("build gw -- --show-trace");
    usage_error("status --host desk");
    usage_error("status -- x");
    usage_error("rollback gw --to 3");
    usage_error("rollback --to newest");
    usage_error("rollback -- x");
    usage_error("plan gw --ask");
    assert_eq!(
        run("rollback gw").unwrap().command,
        Command::Rollback { host: "gw".into() }
    );
}

#[test]
fn pick_options_and_conflicts() {
    assert_eq!(
        run("deploy --pick").unwrap().command,
        Command::Deploy(
            Selection::default(),
            DeployOptions {
                pick: true,
                ..DeployOptions::default()
            }
        )
    );
    assert_eq!(
        run("deploy -p --ask").unwrap().command,
        Command::Deploy(
            Selection::default(),
            DeployOptions {
                pick: true,
                ask: true,
                ..DeployOptions::default()
            }
        )
    );
    assert_eq!(
        run("restart --pick").unwrap().command,
        Command::Restart(
            Selection::default(),
            RestartOptions {
                pick: true,
                ..RestartOptions::default()
            }
        )
    );
    assert_eq!(
        run("restart --all --keep-going").unwrap().command,
        Command::Restart(
            Selection {
                all: true,
                ..Selection::default()
            },
            RestartOptions {
                keep_going: true,
                ..RestartOptions::default()
            }
        )
    );
    usage_error("deploy --pick --all");
    usage_error("deploy --pick gw");
    usage_error("deploy --pick --json");
    usage_error("restart --pick gw");
    usage_error("restart --pick --all");
    usage_error("restart --pick --json");
}

#[test]
fn a_usage_error_marks_the_argument_and_names_the_help_to_read() {
    let told = |line: &str| {
        let text = run(line).unwrap_err().render(Palette::styled());
        console::strip_ansi_codes(&text).into_owned()
    };
    assert_eq!(
        told("deploy gw --parralel 2"),
        "\
✗ unknown option `--parralel`
  belay deploy gw --parralel 2
                  ^^^^^^^^^^
  hint: did you mean `--parallel`?
  see: belay deploy --help
"
    );
    assert_eq!(
        told("deply gw"),
        "\
✗ unknown command `deply`
  belay deply gw
        ^^^^^
  hint: did you mean `belay deploy`?
  see: belay --help
"
    );
    // Another command's option.
    assert_eq!(
        told("plan gw --pick"),
        "\
✗ `belay plan` takes no `--pick`
  belay plan gw --pick
                ^^^^^^
  see: belay plan --help
"
    );
}

#[test]
fn usage_test_help_tree_and_dynamic_completion_protocol() {
    let pages = usage_rs::test::help_tree(RawCli::spec(), usage_rs::test::Page::Long);
    assert!(pages.contains("belay deploy"), "{pages}");
    assert!(pages.contains("--diff"), "{pages}");
    assert!(pages.contains("--pick"), "{pages}");

    // Top-level subcommand completion via usage-test.
    let sub_cands = usage_rs::test::candidates(RawCli::spec(), "belay de");
    assert_eq!(sub_cands, vec!["deploy"]);

    // Flag completion on `belay plan --di` and `belay deploy --pi`.
    assert_eq!(
        usage_rs::test::candidates(RawCli::spec(), "belay plan --di"),
        vec!["--diff"]
    );
    assert_eq!(
        usage_rs::test::candidates(RawCli::spec(), "belay deploy --pi"),
        vec!["--pick"]
    );
    assert_eq!(
        usage_rs::test::candidates(RawCli::spec(), "belay deploy --goal "),
        vec!["boot", "switch"]
    );

    // Raw __complete_word__ wire protocol used by installed shell scripts.
    let reply = handle_protocol_requests(&[
        OsString::from("__complete_word__"),
        OsString::from("--shell"),
        OsString::from("zsh"),
        OsString::from("--line"),
        OsString::from("belay plan --di"),
        OsString::from("--cursor"),
        OsString::from("15"),
    ])
    .unwrap();
    assert!(reply.contains("--diff"), "{reply}");
}

proptest::proptest! {
    #[test]
    fn cli_parse_never_panics_on_arbitrary_argv(
        args in proptest::collection::vec(".{0,32}", 0..8)
    ) {
        let _ = parse(&args, None);
        let _ = parse(&args, Some("desk"));
    }
}
