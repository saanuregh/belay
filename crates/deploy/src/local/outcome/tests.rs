use std::time::UNIX_EPOCH;

use super::super::activation::{Entry, From};
use super::super::generations::Generation;
use super::*;

const WAY_OUT: &str = "sudo nixos-rebuild switch --flake /f#desk";

fn report(extra: &str) -> Report {
    serde_json::from_str(&format!(
        r#"{{"protocol":1,"engine":"1","result":"ok","boot_id":"b","running":"/r",
             "booted":"/r"{extra}}}"#
    ))
    .unwrap()
}

fn trial(phase: &str, extra: &str) -> Report {
    report(&format!(
        r#","trial":{{"id":"T","phase":"{phase}","goal":"switch","confirm":"self","old":"/old",
             "new":"/new"{extra}}}"#
    ))
}

fn attempt(goal: DeployGoal) -> Attempt<'static> {
    Attempt {
        system: "/new",
        goal,
        way_out: WAY_OUT.into(),
        at_next_boot: "belay switch --goal boot".into(),
        again: "belay switch".into(),
        back_to: None,
        owed_before: None,
    }
}

/// The lines of a log.
fn told(code: i32, report: &Report, goal: DeployGoal) -> (String, i32) {
    let told = verdict(code, report, None, &attempt(goal), &Profile::default());
    (told.log.join("\n"), told.code)
}

/// Generation 1 holds the old system, and 2 the new one, which runs.
fn profile() -> Profile {
    let generation = |number, system: &str| Generation {
        number,
        system: system.into(),
        made: UNIX_EPOCH,
        nixos_version: Some("26.11".into()),
        kernel: None,
        has_engine: true,
    };
    Profile::with(vec![generation(1, "/old"), generation(2, "/new")], 2)
}

/// What a terminal shows.
fn shown(told: &Told) -> String {
    let palette = Palette::styled();
    let text = ui::facts(palette, "*", &told.head, &told.rest, &told.rows);
    console::strip_ansi_codes(&text).into_owned()
}

fn on_a_terminal(code: i32, report: &Report, lines: &[&str], attempt: &Attempt) -> String {
    let mut activation = Activation::default();
    for line in lines {
        activation.take(&Entry {
            from: From::Activation,
            text: (*line).to_string(),
        });
    }
    shown(&verdict(
        code,
        report,
        Some(&activation),
        attempt,
        &profile(),
    ))
}

fn runs_new(mut report: Report) -> Report {
    report.running = "/new".into();
    report
}

fn owing(mut report: Report) -> Report {
    report.restart =
        Some(serde_json::from_str(r#"{"needed":true,"reasons":[{"kind":"kernel"}]}"#).unwrap());
    report
}

#[test]
fn a_clean_switch_is_a_line_and_what_it_did() {
    let report = runs_new(trial("confirmed", ""));
    let lines = ["restarting the following units: web.service"];
    assert_eq!(
        on_a_terminal(0, &report, &lines, &attempt(DeployGoal::Switch)),
        "* switched to generation 2 (NixOS 26.11) · no restart needed\n    \
             services   restarted web\n    \
             go back    belay rollback (to generation 1)"
    );
}

#[test]
fn a_restart_that_was_owed_before_is_not_news() {
    let report = owing(runs_new(trial("confirmed", "")));
    let mut attempt = attempt(DeployGoal::Switch);
    let text = on_a_terminal(0, &report, &[], &attempt);
    assert!(text.contains("restart    needed: kernel changed"), "{text}");
    attempt.owed_before = report.restart.clone();
    let text = on_a_terminal(0, &report, &[], &attempt);
    assert!(
        text.contains("restart    still needed, nothing new: kernel changed"),
        "{text}"
    );
    // One more reason is news.
    attempt.owed_before =
        Some(serde_json::from_str(r#"{"needed":true,"reasons":[{"kind":"initrd"}]}"#).unwrap());
    let text = on_a_terminal(0, &report, &[], &attempt);
    assert!(text.contains("restart    needed: kernel"), "{text}");
}

#[test]
fn going_back_names_the_generation_that_was_asked_for() {
    let mut attempt = attempt(DeployGoal::Switch);
    attempt.back_to = Some(1);
    let report = runs_new(trial("confirmed", ""));
    let text = on_a_terminal(0, &report, &[], &attempt);
    assert!(
        text.starts_with("* went back to generation 1, now also generation 2 · no restart needed"),
        "{text}"
    );
    assert!(text.contains("return     belay rollback"), "{text}");
}

#[test]
fn a_system_that_could_not_be_kept_promises_nothing_about_a_restart() {
    let report = runs_new(trial("confirmed", r#","message":"/boot is full""#));
    let text = on_a_terminal(4, &report, &[], &attempt(DeployGoal::Switch));
    assert!(!text.contains("no restart needed"), "{text}");
    assert!(text.contains("why        /boot is full"), "{text}");
}

#[test]
fn a_rollback_on_a_terminal_starts_with_the_cause() {
    let report = trial(
        "rolled-back",
        r#","rollback":{"clean":true},"message":"activation exited with status 4""#,
    );
    let lines = [
        "warning: the following units failed: api.service",
        "× api.service - The API",
        "Dec 28 15:53:49 desk api[12]: unknown key",
    ];
    assert_eq!(
        on_a_terminal(1, &report, &lines, &attempt(DeployGoal::Switch)),
        format!(
            "* rolled back: generation 1 runs again\n    \
                 why             activation exited with status 4\n    \
                 api             unknown key\n    \
                 full log        sudo journalctl -u belay-trial-T -u belay-rollback-T\n    \
                 without belay   {WAY_OUT}"
        )
    );
    // It rolled back by itself before the Ctrl-C.
    let late = on_a_terminal(130, &report, &lines, &attempt(DeployGoal::Switch));
    assert!(late.starts_with("* rolled back:"), "{late}");
    assert!(late.contains("api        unknown key"), "{late}");
    // Ctrl-C was the user's own wish, so there is nothing to explain.
    let report = trial("rolled-back", r#","rollback":{"clean":true}"#);
    assert_eq!(
        on_a_terminal(130, &report, &lines, &attempt(DeployGoal::Switch)),
        "* stopped: generation 1 runs again"
    );
}

/// Rolled back for `cause`, with a check that had not passed.
fn rolled_back_for(cause: &str, extra: &str) -> Report {
    trial(
        "rolled-back",
        &format!(
            r#","rollback":{{"clean":true,"cause":"{cause}"}},"checks":[{{"name":"api","unit":"a",
               "state":"pending","message":"HTTP 503"}}]{extra}"#
        ),
    )
}

#[test]
fn a_rollback_that_someone_asked_for_has_no_other_cause() {
    // The activation did not get to its end, which is no failure then.
    let lines = ["activating the configuration..."];
    let asked = rolled_back_for("request", "");
    let ending = |code| on_a_terminal(code, &asked, &lines, &attempt(DeployGoal::Switch));
    assert_eq!(ending(130), "* stopped: generation 1 runs again");
    let log = "full log        sudo journalctl -u belay-trial-T -u belay-rollback-T";
    // From another terminal.
    assert_eq!(
        ending(1),
        format!(
            "* rolled back: generation 1 runs again\n    \
                 why             someone asked for it, for example with `belay rollback`\n    \
                 {log}\n    \
                 without belay   {WAY_OUT}"
        )
    );
    let undone = rolled_back(0, asked.trial.as_ref().unwrap(), None, &profile(), true);
    assert_eq!(
        undone.log,
        ["rolled back: generation 1 (NixOS 26.11) runs again"]
    );
    let mut unclean = asked.clone();
    let back = unclean.trial.as_mut().unwrap().rollback.as_mut().unwrap();
    back.clean = false;
    let text = on_a_terminal(4, &unclean, &lines, &attempt(DeployGoal::Switch));
    assert!(text.contains("did not finish cleanly"), "{text}");
    assert!(text.contains("someone asked for it"), "{text}");
}

#[test]
fn a_time_limit_is_the_cause_whoever_pressed_ctrl_c_after_it() {
    let late = rolled_back_for(
        "time-limit",
        r#","message":"the checks did not pass in time""#,
    );
    for code in [1, 130] {
        let text = on_a_terminal(code, &late, &[], &attempt(DeployGoal::Switch));
        assert!(text.starts_with("* rolled back: generation 1"), "{text}");
        assert!(
            text.contains("the checks did not pass in time; api: HTTP 503"),
            "{text}"
        );
    }
}

#[test]
fn an_engine_that_names_no_cause_leaves_it_open() {
    let report = trial(
        "rolled-back",
        r#","rollback":{"clean":true},"checks":[{"name":"api","unit":"a","state":"pending",
           "message":"HTTP 503"}]"#,
    );
    let expected = "* rolled back: generation 1 runs again\n    \
                        not passing   api: HTTP 503\n    \
                        full log      sudo journalctl -u belay-trial-T -u belay-rollback-T";
    // The time was up before the Ctrl-C, or the Ctrl-C ended the checks.
    let lines = ["finished switching to system configuration /new"];
    assert_eq!(
        on_a_terminal(130, &report, &lines, &attempt(DeployGoal::Switch)),
        expected
    );
    // `belay rollback` of a switch that still runs.
    let undone = rolled_back(0, report.trial.as_ref().unwrap(), None, &profile(), true);
    assert_eq!(shown(&undone), expected);
    assert_eq!(
        undone.log.join("\n"),
        "rolled back: generation 1 (NixOS 26.11) runs again\nnot passing: api: HTTP 503"
    );
}

#[test]
fn a_system_for_the_next_boot_says_how_to_get_there() {
    let mut late = report(r#","boot":{"protection":"kexec","armed":false,"staged":"/new"}"#);
    late.running = "/old".into();
    let text = on_a_terminal(100, &late, &[], &attempt(DeployGoal::Switch));
    assert!(
        text.starts_with(
            "* kept for the next boot: generation 2 cannot replace the running system\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("when ready   sudo belay-host restart"),
        "{text}"
    );
    late.boot = None;
    let text = on_a_terminal(100, &late, &[], &attempt(DeployGoal::Switch));
    assert!(text.contains("when ready   systemctl reboot"), "{text}");
}

#[test]
fn what_the_helper_said_is_the_reason_without_a_report() {
    let mut activation = Activation::default();
    activation.take(&Entry {
        from: From::Helper,
        text: "belay: /new has no belay engine (belay.enable)".into(),
    });
    let ran = Ran {
        code: 3,
        activation: Some(activation),
        ..Ran::default()
    };
    let error = without_report(&ran);
    assert_eq!(error.exit, 3);
    assert_eq!(
        error.to_string(),
        "/new has no belay engine (belay.enable)\n  nothing changed"
    );
    assert_eq!(
        without_report(&Ran {
            code: 3,
            ..Ran::default()
        })
        .to_string(),
        "nothing changed"
    );
}

#[test]
fn kept_says_whether_a_restart_is_needed() {
    let (text, code) = told(0, &trial("confirmed", ""), DeployGoal::Switch);
    assert_eq!(
        (text.as_str(), code),
        (
            "switched to /new\nno restart needed\nto go back: belay rollback",
            0
        )
    );
    let (text, _) = told(0, &owing(trial("confirmed", "")), DeployGoal::Switch);
    assert!(
        text.contains("\nrestart needed: kernel changed\n"),
        "{text}"
    );
}

#[test]
fn a_rollback_names_the_reason_and_the_way_out() {
    let report = trial(
        "rolled-back",
        r#","rollback":{"clean":true},"message":"the activation exited with status 4""#,
    );
    let (text, code) = told(1, &report, DeployGoal::Switch);
    assert_eq!(code, 1);
    assert_eq!(
        text,
        format!(
            "rolled back: /old runs again\nwhy: the activation exited with status 4\nto switch \
             anyway, without belay:\n  {WAY_OUT}"
        )
    );
    // Ctrl-C was the user's own wish.
    let (text, code) = told(130, &report, DeployGoal::Switch);
    assert_eq!(code, 130);
    assert!(!text.contains(WAY_OUT), "{text}");
}

#[test]
fn a_rollback_that_was_not_clean_says_so() {
    let report = trial(
        "rolled-back",
        r#","rollback":{"clean":false,"failed_units":["a.service"]}"#,
    );
    let (text, code) = told(4, &report, DeployGoal::Switch);
    assert_eq!(code, 4);
    assert!(
        text.contains("did not finish cleanly; failed units: a.service"),
        "{text}"
    );
    assert!(
        text.contains("\nit should run /old\nlook: belay status -v"),
        "{text}"
    );
}

#[test]
fn a_switch_kept_in_the_moment_of_ctrl_c_names_the_rollback() {
    let (text, code) = told(130, &trial("confirmed", ""), DeployGoal::Switch);
    assert_eq!(code, 130);
    assert!(
        text.contains("too late to stop: switched to /new"),
        "{text}"
    );
    assert!(text.contains("to go back: belay rollback"), "{text}");
}

#[test]
fn a_refusal_changed_nothing() {
    let refused = report(r#","refusal":{"reason":"inhibitors","output":"dbus changed\n"}"#);
    let (text, code) = told(3, &refused, DeployGoal::Switch);
    assert_eq!(code, 3);
    assert!(text.contains("nothing changed: dbus changed"), "{text}");
    assert!(text.contains("--goal boot"), "{text}");
}

#[test]
fn without_a_trial() {
    let starts = |code| told(code, &report(""), DeployGoal::Boot);
    assert_eq!(starts(0), ("/new starts at the next boot".to_string(), 0));
    let (text, code) = starts(130);
    assert!(text.contains("`belay rollback` takes it back"), "{text}");
    assert_eq!(code, 130);
    assert!(starts(4).0.contains("did not finish"));
    let (text, code) = told(100, &report(""), DeployGoal::Switch);
    assert!(text.contains("starts at the next boot"), "{text}");
    assert_eq!(code, 100);
    let mut unchanged = report("");
    unchanged.result = ResultKind::Unchanged;
    assert!(
        told(0, &unchanged, DeployGoal::Switch)
            .0
            .ends_with("nothing to do")
    );
}

#[test]
fn a_restart_found_late_is_not_a_refusal() {
    let late = report(r#","refusal":{"reason":"init-interface","output":"differs"}"#);
    let (text, code) = told(100, &late, DeployGoal::Switch);
    assert!(text.contains("starts at the next boot"), "{text}");
    assert_eq!(code, 100);
}

#[test]
fn undoing_a_running_switch_is_a_success() {
    let undone = |code, clean: Option<bool>| {
        let ran = Ran {
            code,
            report: clean.map(|clean| {
                trial(
                    "rolled-back",
                    &format!(r#","rollback":{{"clean":{clean}}}"#),
                )
            }),
            ..Ran::default()
        };
        tell_undone(&ran, &Profile::default(), Palette::plain())
    };
    assert_eq!(undone(1, Some(true)).unwrap(), 0);
    assert_eq!(undone(4, Some(false)).unwrap(), 4);
    assert_eq!(undone(3, None).unwrap_err().exit, 3);
}
