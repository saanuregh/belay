use std::cell::RefCell;
use std::process::Command;

use belay_protocol::exit;

use super::*;

fn secret(text: &str) -> Secret {
    Secret::copy_of(text.as_bytes())
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn a_secret_never_shows_its_bytes() {
    let password = secret("hunter2");
    assert_eq!(password.as_bytes(), b"hunter2");
    assert!(!format!("{password:?}").contains("hunter2"));
}

#[test]
fn wiping_a_secret_zeroes_its_whole_buffer() {
    let mut password = Secret::with_capacity(16);
    for byte in b"hunter2" {
        password.push(*byte).unwrap();
    }
    password.wipe();
    assert!(password.as_bytes().is_empty());
    assert!(password.buffer_is_zero());
}

#[test]
fn a_secret_never_grows_its_buffer() {
    let mut password = Secret::with_capacity(2);
    password.push(b'a').unwrap();
    password.push(b'b').unwrap();
    assert!(password.push(b'c').is_err());
}

#[test]
fn privileged_commands_go_through_sudo_reading_stdin() {
    // sudo runs `env` for every command, so a sudoers rule for one command (a NOPASSWD rule that
    // skips reading stdin) never applies, and the probe asks about exactly this wrapper.
    assert_eq!(
        sudo_argv(&names(&["/run/current-system/bin/belay-host", "start"])),
        names(&[
            "sudo",
            "-k",
            "--prompt=",
            "--stdin",
            "--",
            "env",
            "--",
            "/run/current-system/bin/belay-host",
            "start",
        ])
    );
    assert_eq!(
        PASSWORDLESS_PROBE.map(str::to_string).to_vec(),
        names(&["sudo", "-k", "-n", "--", "env", "true"])
    );
}

#[test]
fn the_password_is_the_first_stdin_line_and_nowhere_in_argv() {
    let password = secret("s3cret pass");
    let access = Access::Sudo(Some(password));
    let (argv, stdin) = privileged(&access, &names(&["true"]), b"more\n");
    assert!(argv.iter().all(|word| !word.contains("s3cret")));
    assert_eq!(stdin.unwrap().as_bytes(), b"s3cret pass\nmore\n");

    let (argv, stdin) = privileged(&Access::Root, &names(&["true"]), b"");
    assert_eq!(argv, names(&["true"]));
    assert!(stdin.is_none());

    let (argv, stdin) = privileged(&Access::Sudo(None), &names(&["true"]), b"input");
    assert_eq!(argv[0], "sudo");
    assert_eq!(stdin.unwrap().as_bytes(), b"input");
}

#[test]
fn password_command_reads_host_names_one_per_line() {
    assert_eq!(
        password_command_stdin(&names(&["web-1", "gw"])),
        b"web-1\ngw\n"
    );
}

#[test]
fn password_lines_split_at_the_first_equals_sign() {
    let output = secret("web-1=a=b\ngw=plain\nweb-2=\nstranger=x\nno separator here\n\n");
    let (passwords, warnings) = parse_passwords(&output, &names(&["web-1", "gw", "web-2"]));
    assert_eq!(passwords["web-1"].as_bytes(), b"a=b");
    assert_eq!(passwords["gw"].as_bytes(), b"plain");
    assert!(!passwords.contains_key("web-2"));
    assert!(!passwords.contains_key("stranger"));
    let text = warnings.join("\n");
    assert!(text.contains("line 4"), "{text}");
    assert!(text.contains("line 5"), "{text}");
    assert!(!text.contains("stranger"), "{text}");
    assert!(!text.contains("no separator"), "{text}");
    assert!(!text.contains("plain"));
}

#[test]
fn a_password_with_a_line_break_is_never_quoted() {
    // The second half looks like a line for a host of its own.
    let (passwords, warnings) = parse_passwords(&secret("gw=first\nhalf=1\n"), &names(&["gw"]));
    assert_eq!(passwords.len(), 1);
    let text = warnings.join("\n");
    assert!(text.contains("line 2"), "{text}");
    assert!(!text.contains("half"), "{text}");
}

#[test]
fn a_trailing_carriage_return_is_not_part_of_the_password() {
    let (passwords, _) = parse_passwords(&secret("gw=pw\r\n"), &names(&["gw"]));
    assert_eq!(passwords["gw"].as_bytes(), b"pw");
}

#[test]
fn a_verified_candidate_needs_no_prompt() {
    let prompts = RefCell::new(0);
    let password = settle(
        "gw",
        Some((secret("right"), Verdict::Accepted)),
        |_| panic!("verified already"),
        Some(|| {
            *prompts.borrow_mut() += 1;
            Ok(secret("typed"))
        }),
    )
    .unwrap();
    assert_eq!(password.as_bytes(), b"right");
    assert_eq!(*prompts.borrow(), 0);
}

#[test]
fn a_missing_or_rejected_candidate_falls_back_to_the_prompt() {
    let wrong = || Verdict::Rejected("1 incorrect password attempt".into());
    for candidate in [None, Some((secret("wrong"), wrong()))] {
        let typed = RefCell::new(vec![secret("still wrong"), secret("right")]);
        let verified = RefCell::new(Vec::new());
        let password = settle(
            "gw",
            candidate,
            |candidate| {
                verified
                    .borrow_mut()
                    .push(String::from_utf8_lossy(candidate.as_bytes()).into_owned());
                Ok(if candidate.as_bytes() == b"right" {
                    Verdict::Accepted
                } else {
                    wrong()
                })
            },
            Some(|| Ok(typed.borrow_mut().remove(0))),
        )
        .unwrap();
        assert_eq!(password.as_bytes(), b"right");
        assert_eq!(verified.borrow().last().unwrap(), "right");
    }
}

#[test]
fn three_rejected_prompts_refuse_the_run() {
    let prompts = RefCell::new(0);
    let error = settle(
        "gw",
        None,
        |_| Ok(Verdict::Rejected("Sorry, try again.".into())),
        Some(|| {
            *prompts.borrow_mut() += 1;
            Ok(secret("wrong"))
        }),
    )
    .unwrap_err();
    assert_eq!(*prompts.borrow(), 3);
    assert_eq!(error.exit, exit::REFUSED);
    assert!(error.message.contains("gw"));
}

#[test]
fn without_a_prompt_a_missing_password_refuses_the_run() {
    let error = settle(
        "gw",
        None,
        |_| panic!("nothing to verify"),
        None::<fn() -> Result<Secret>>,
    )
    .unwrap_err();
    assert_eq!(error.exit, exit::REFUSED);
    assert!(error.message.contains("gw"));
    assert!(error.message.contains("--non-interactive"));
}

#[test]
fn a_login_that_may_not_use_sudo_is_not_asked_again() {
    let output = |stderr: &str| Output {
        code: Some(1),
        stdout: String::new(),
        stderr: stderr.to_string(),
    };
    let forbidden = refusal(&output("sudo: deploy is not in the sudoers file.\n"));
    let rejected = refusal(&output("sudo: 1 incorrect password attempt\n"));
    assert!(matches!(rejected, Verdict::Rejected(why) if why.contains("incorrect")));
    let prompts = RefCell::new(0);
    let error = settle(
        "gw",
        None,
        |_| Ok(forbidden.clone()),
        Some(|| {
            *prompts.borrow_mut() += 1;
            Ok(secret("right"))
        }),
    )
    .unwrap_err();
    assert_eq!(*prompts.borrow(), 1);
    assert!(error.message.contains("not in the sudoers file"));
}

#[test]
fn a_failed_verification_is_not_a_wrong_password() {
    let error = settle(
        "gw",
        None,
        |_| Err(Error::refused("gw is not reachable")),
        Some(|| Ok(secret("pw"))),
    )
    .unwrap_err();
    assert!(error.message.contains("not reachable"));
}

#[test]
fn the_password_command_runs_with_host_names_on_stdin() {
    let mut command = Command::new("sh");
    command.args([
        "-c",
        r#"while read -r host; do [ "$host" = gw ] || printf '%s=pw-%s\n' "$host" "$host"; done"#,
    ]);
    let hosts = names(&["web-1", "gw", "web-2"]);
    let output = run_password_command(command, "sh", &hosts).unwrap();
    let (passwords, warnings) = parse_passwords(&output, &hosts);
    assert!(warnings.is_empty());
    assert_eq!(passwords["web-1"].as_bytes(), b"pw-web-1");
    assert_eq!(passwords["web-2"].as_bytes(), b"pw-web-2");
    assert!(!passwords.contains_key("gw"));
}

#[test]
fn a_failing_password_command_refuses_the_run() {
    let mut command = Command::new("sh");
    command.args(["-c", "cat >/dev/null; exit 4"]);
    let error = run_password_command(command, "sh", &names(&["gw"])).unwrap_err();
    assert_eq!(error.exit, exit::REFUSED);
}

#[test]
fn a_password_command_that_ignores_stdin_still_succeeds() {
    // Large host list so the pipe fills if unread, while the helper exits 0 immediately.
    let hosts: Vec<String> = (0..5000).map(|i| format!("host-{i:04}")).collect();
    let mut command = Command::new("sh");
    command.args(["-c", "printf 'host-0000=pw\\n'"]);
    let output = run_password_command(command, "sh", &hosts).unwrap();
    let (passwords, warnings) = parse_passwords(&output, &hosts);
    assert!(warnings.is_empty());
    assert_eq!(passwords["host-0000"].as_bytes(), b"pw");
}
