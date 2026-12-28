use super::*;
use crate::inventory::{self, Source};
use crate::reach::Side;

fn host() -> Host {
    let json = r#"{"web":{"enable":true,"protocols":[1],"system":"x86_64-linux","deploy":{
        "addresses":[],"user":"deploy","tags":[],"wave":0,"buildOn":"auto","checks":{},
        "restart":{"when":"ask","message":null,"timeout":300}}}}"#;
    inventory::parse(json, &Source::default())
        .unwrap()
        .hosts
        .remove(0)
}

fn report(boot: &str) -> Report {
    serde_json::from_str(&format!(
        r#"{{"protocol":1,"engine":"0.1.0","result":"ok","boot_id":"b","running":"/nix/store/r",
            "booted":"/nix/store/r","boot":{boot},"trial":{{"id":"20261221T101500Z",
            "phase":"awaiting-confirm","goal":"switch","confirm":"remote","old":"/o","new":"/n",
            "seconds_left":120}}}}"#
    ))
    .unwrap()
}

/// The level, then the text and the advice as a log has them.
fn said(finding: &Finding) -> (Level, String) {
    let advice = finding
        .advice
        .iter()
        .map(|advice| format!(" | {}", advice.plain()));
    (
        finding.level,
        finding.text.clone() + &advice.collect::<String>(),
    )
}

#[test]
fn a_login_that_failed_says_what_to_do_about_it() {
    let typed = Typed::default();
    let vpn = ["vpn".to_string()];
    let told = |why: &str, asks: bool, ran_out: Option<(String, RanOut)>| {
        let may_ask = if asks { &vpn[..] } else { &[] };
        said(&silent(&host(), why, may_ask, ran_out.as_ref(), &typed)).1
    };
    let held = |asked| ("vpn".to_string(), RanOut { asked });
    assert_eq!(
        told("Connection refused", false, None),
        "cannot be reached over SSH: Connection refused | fix: check that it is on and that \
         `belay.deploy.addresses` is right | look: ssh -v deploy@web"
    );
    assert_eq!(
        told("Permission denied (publickey).", true, None),
        "cannot log in over SSH: Permission denied (publickey). | look: ssh -v deploy@vpn"
    );
    assert_eq!(
        told("", false, Some(held(true))),
        "nobody did what it asked above, so the login was not finished in 2m | fix: belay doctor \
         web, and do what it asks, such as opening the link it shows"
    );
    assert_eq!(
        told("", false, Some(held(false))),
        "the login was not finished in 2m | look: ssh -v deploy@vpn"
    );
    let end = "Connection to web port 22 timed out\n";
    assert_eq!(
        said(&no_second_login(
            &host(),
            "vpn",
            &format!("open https://x\n{end}")
        ))
        .1,
        "it asks for something at every login, and a deploy logs in several times | fix: let the \
         server remember an approval for a while"
    );
    assert_eq!(
        said(&no_second_login(
            &host(),
            "vpn",
            "ssh: connect to host web port 22: Connection refused"
        ))
        .1,
        "a second login, as a deploy needs, failed: Connection refused | look: ssh -v deploy@vpn"
    );
}

#[test]
fn a_trial_that_runs_is_settled_by_its_own_command() {
    let report = report(r#"{"protection":"none","armed":false}"#);
    let typed = Typed::default();
    let busy = crate::reach::busy(Some(0), &report);
    assert_eq!(
        said(&open_trial("web", false, busy, &typed)),
        (
            Level::Problem,
            "an earlier deploy is not decided: waiting for confirm · rolls back in 2m 00s | fix: wait \
             for it, or belay confirm web or belay rollback web"
                .to_string()
        )
    );
    assert_eq!(
        said(&open_trial("desk", true, busy, &typed)).1,
        "a switch still runs here: waiting for confirm · rolls back in 2m 00s | fix: wait for it, \
         or belay rollback"
    );
    assert_eq!(open_trial("web", false, None, &typed).level, Level::Fine);
}

#[test]
fn a_host_must_take_builds_from_here_only_when_it_was_told_to() {
    let plan = |side, chosen| BuildPlan {
        side,
        reason: "because".to_string(),
        chosen,
        check_sigs: true,
    };
    let no_trust = || Some(Trust::None("no trust".to_string()));
    for (result, level, text) in [
        (
            Ok((plan(Side::Target, true), no_trust())),
            Level::Fine,
            "on the host: because",
        ),
        (
            Ok((plan(Side::Local, false), Some(Trust::Root))),
            Level::Fine,
            "here: because",
        ),
        (
            Ok((plan(Side::Target, false), None)),
            Level::Fine,
            "on the host: because",
        ),
        (
            Ok((plan(Side::Local, false), no_trust())),
            Level::Problem,
            "it must take builds from here (buildOn = local), but does not: no trust",
        ),
        (
            Err(Error::refused("cannot open the store")),
            Level::Problem,
            "cannot open the store",
        ),
    ] {
        let finding = builds(&result);
        assert_eq!((finding.level, finding.text.as_str()), (level, text));
    }
}

#[test]
fn a_failed_boot_goes_back_or_says_why_not() {
    const CONSOLE: &str = " | before a new kernel: make sure you can reach its console";
    const ACCEPT: &str = " | to accept this: belay.boot.protection = \"none\"";
    for (boot, level, text) in [
        (
            r#"{"protection":"oneshot","resolved_from":"auto","armed":false}"#,
            Level::Fine,
            "goes back to the old system by itself (oneshot)".to_string(),
        ),
        (
            r#"{"protection":"none","armed":false}"#,
            Level::Fine,
            "stays down, as `belay.boot.protection = \"none\"` accepts".to_string(),
        ),
        (
            r#"{"protection":"none","resolved_from":"auto","armed":false,
                "warnings":["no boot protection: extlinux has no one-time entry"]}"#,
            Level::Warning,
            format!(
                "a failed boot would stay down: extlinux has no one-time entry{CONSOLE}{ACCEPT}"
            ),
        ),
        (
            r#"{"protection":"none","resolved_from":"counting","armed":false,
                "warnings":["counting is not usable on this host; no boot protection"]}"#,
            Level::Warning,
            format!(
                "a failed boot would stay down: counting is not usable on this host{CONSOLE}{ACCEPT}"
            ),
        ),
        (
            r#"{"protection":"kexec","armed":false,"warnings":["a hung kernel keeps the host down"]}"#,
            Level::Warning,
            "a failed boot goes back to the old system (kexec), but its belay warns: a hung kernel \
             keeps the host down"
                .to_string(),
        ),
        // Ends with the next restart, so there is nothing to accept.
        (
            r#"{"protection":"none","resolved_from":"auto","armed":false,"warnings":["this restart is not
                protected yet: the booted system has no belay engine; the next one will be"]}"#,
            Level::Warning,
            format!(
                "a failed boot would stay down: the booted system has no belay engine; the next one will be{CONSOLE}"
            ),
        ),
    ] {
        let boot = boot.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(said(&failed_boot(Some(&report(&boot)))), (level, text));
    }
    assert_eq!(
        said(&failed_boot(None)).1,
        "not on belay yet: a failed boot would stay down at its first restart | before the first \
         deploy: make sure you can reach its console"
    );
}

#[test]
fn an_engine_is_the_flakes_when_it_lies_in_that_package() {
    let next = "/nix/store/a-belay-host-0.1.0";
    assert_eq!(
        engine(&format!("{next}/bin/belay-host"), next).text,
        "the one your flake locks"
    );
    let other = engine("/nix/store/b-belay-host-0.1.0/bin/belay-host", next);
    assert_eq!(other.level, Level::Fine);
    assert!(other.text.starts_with("not the one your flake locks"));
}

#[test]
fn a_login_without_any_sudo_cannot_deploy() {
    let probe = |code| Output {
        code: Some(code),
        stdout: String::new(),
        stderr: String::new(),
    };
    assert_eq!(sudo(false, &probe(127), true).level, Level::Problem);
    assert_eq!(sudo(false, &probe(0), true).text, "needs no password");
    assert!(
        sudo(false, &probe(1), false)
            .text
            .contains("belay will ask you")
    );
    assert!(sudo(true, &probe(0), false).text.starts_with("not needed"));
}

#[test]
fn this_machine_needs_a_configuration_that_belay_can_switch_to() {
    for here in [Here::Missing, Here::WithoutBelay] {
        assert_eq!(configuration(here).unwrap().level, Level::Warning);
    }
    for here in [Here::Unread, Here::WithEngine, Here::WithCommand] {
        assert_eq!(configuration(here), None);
    }
}
