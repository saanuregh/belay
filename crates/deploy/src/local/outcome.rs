//! How a switch of this machine ended, in words, and belay's exit code for it.

use belay_protocol::{Phase, RefusalReason, Report, ResultKind, TrialReport, exit};

use crate::cli::DeployGoal;
use crate::drive::words::{not_passing, unclean};
use crate::engine::restart_owed;
use crate::error::{Error, Result};
use crate::interrupt;
use crate::restart::summary;
use crate::ui::{self, Palette};

use super::generations::Profile;

/// What was tried, and how to do the same without belay.
pub struct Attempt<'a> {
    pub system: &'a str,
    pub goal: DeployGoal,
    /// The command that does the same without belay.
    pub way_out: String,
    /// The command that uses the system from the next boot on.
    pub at_next_boot: String,
}

/// Says how the attempt ended, and returns the exit code.
pub fn tell(
    code: i32,
    report: Option<&Report>,
    attempt: &Attempt,
    profile: &Profile,
    palette: Palette,
) -> Result<i32> {
    let Some(report) = report else {
        return Err(without_report(code));
    };
    let (lines, code) = verdict(code, report, attempt, profile);
    print(&lines, code, palette);
    Ok(code)
}

/// Says how undoing the switch that ran ended. The old system back is what was asked for: 0.
pub fn tell_undone(
    code: i32,
    report: Option<&Report>,
    profile: &Profile,
    palette: Palette,
) -> Result<i32> {
    let Some(trial) = report.and_then(|report| report.trial.as_ref()) else {
        return Err(without_report(code));
    };
    let clean = trial.rollback.as_ref().is_some_and(|back| back.clean);
    if trial.phase == Phase::RolledBack {
        let out_code = if clean { exit::OK } else { code };
        print(&rolled_back(trial, profile), out_code, palette);
        return Ok(out_code);
    }
    print(
        &[format!(
            "too late to undo it: {} runs; `belay rollback` again goes back",
            profile.name(&trial.new)
        )],
        code,
        palette,
    );
    Ok(code)
}

/// The first line says how it ended, and the others belong to it.
fn print(lines: &[String], code: i32, palette: Palette) {
    let mark = match code {
        exit::OK => palette.check_mark(),
        exit::REFUSED | exit::NEEDS_REBOOT | exit::PENDING => palette.warn_mark(),
        _ => palette.cross_mark(),
    };
    for (index, line) in lines.iter().enumerate() {
        let line = match (palette.styled, index) {
            (false, _) => format!("belay: {line}"),
            (true, 0) => format!("{mark} {}", palette.bold(line)),
            (true, _) => format!("  {}", line.replace('\n', "\n  ")),
        };
        ui::println_out(&line);
    }
}

/// The helper has said why on stderr, except when something ended it.
fn without_report(code: i32) -> Error {
    if code == exit::PENDING && interrupt::interrupted() {
        // Left at a second Ctrl-C.
        return Error::new(
            exit::INTERRUPTED,
            "stopped at once; the rollback goes on by itself; see `belay status`",
        );
    }
    Error::new(
        code,
        match code {
            exit::REFUSED | exit::INTERRUPTED => "nothing changed",
            exit::PENDING => GOES_ON,
            _ => "the switch ended without a report; see `belay status`",
        },
    )
}

const GOES_ON: &str = "the switch goes on by itself; see `belay status`";

/// `code` is the helper's exit status: the engine's, 100 when the system waits for a restart, or
/// 130 after a Ctrl-C.
fn verdict(code: i32, report: &Report, attempt: &Attempt, profile: &Profile) -> (Vec<String>, i32) {
    let mut lines = Vec::new();
    if code == exit::NEEDS_REBOOT {
        lines.push(
            "the new system cannot replace the running one; it starts at the next boot".into(),
        );
        return (lines, code);
    }
    if let Some(refusal) = &report.refusal {
        let output = refusal.output.trim();
        lines.push(if output.is_empty() {
            "refused; nothing changed".to_string()
        } else {
            format!("refused; nothing changed: {output}")
        });
        if refusal.reason == RefusalReason::Inhibitors {
            lines.push(format!(
                "to use the system from the next boot on:\n  {}",
                attempt.at_next_boot
            ));
        }
        return (lines, exit::REFUSED);
    }
    let Some(trial) = &report.trial else {
        let system = profile.name(attempt.system);
        let runs = report.running == attempt.system;
        lines.push(match code {
            exit::OK if report.result == ResultKind::Unchanged => {
                format!("{system} already runs and boots next; nothing to do")
            }
            exit::OK if runs => format!("{system} runs, and boots next again"),
            exit::OK => format!("{system} starts at the next boot"),
            // Installing the boot loader is never cut short.
            exit::INTERRUPTED => {
                format!("too late to stop: {system} starts at the next boot; `belay rollback` takes it back")
            }
            _ => "the switch did not finish; see `belay status`".to_string(),
        });
        return (lines, code);
    };
    match trial.phase {
        Phase::Confirmed => {
            let new = profile.name(&trial.new);
            lines.push(if code == exit::INTERRUPTED {
                format!("too late to stop: switched to {new}")
            } else {
                format!("switched to {new}")
            });
            lines.extend(trial.message.clone());
            lines.push(owed(report));
            let staged = report.boot.as_ref().and_then(|boot| boot.staged.as_deref());
            lines.push(match profile.before(&report.running, staged) {
                Some(number) => format!("to go back to generation {number}: belay rollback"),
                None => "to go back: belay rollback".to_string(),
            });
        }
        Phase::RolledBack => {
            lines.extend(rolled_back(trial, profile));
            if code != exit::INTERRUPTED {
                lines.push(format!(
                    "to switch anyway, without belay:\n  {}",
                    attempt.way_out
                ));
            }
        }
        _ => lines.push(GOES_ON.into()),
    }
    (lines, code)
}

fn rolled_back(trial: &TrialReport, profile: &Profile) -> Vec<String> {
    let old = profile.name(&trial.old);
    let clean = trial.rollback.as_ref().is_some_and(|back| back.clean);
    let mut lines = if clean {
        vec![format!("rolled back: {old} runs again")]
    } else {
        vec![
            format!("needs a human: {}", unclean(trial.rollback.as_ref())),
            format!("it should run {old}"),
            "look: belay status -v".to_string(),
        ]
    };
    let mut why: Vec<String> = trial.message.clone().into_iter().collect();
    why.extend(not_passing(&trial.checks));
    if !why.is_empty() {
        lines.insert(1, format!("why: {}", why.join("; ")));
    }
    lines
}

fn owed(report: &Report) -> String {
    match restart_owed(report) {
        Some(owed) => format!("restart needed: {}", summary(owed)),
        None => "no restart needed".into(),
    }
}

#[cfg(test)]
mod tests {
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

    fn told(code: i32, report: &Report, goal: DeployGoal) -> (String, i32) {
        let attempt = Attempt {
            system: "/new",
            goal,
            way_out: WAY_OUT.into(),
            at_next_boot: "belay switch --goal boot".into(),
        };
        let (lines, code) = verdict(code, report, &attempt, &Profile::default());
        (lines.join("\n"), code)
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
        let mut owing = trial("confirmed", "");
        owing.restart =
            Some(serde_json::from_str(r#"{"needed":true,"reasons":[{"kind":"kernel"}]}"#).unwrap());
        let (text, _) = told(0, &owing, DeployGoal::Switch);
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
        assert!(text.contains("rolled back: /old runs again"), "{text}");
        assert!(
            text.contains("the activation exited with status 4"),
            "{text}"
        );
        assert!(text.contains(WAY_OUT), "{text}");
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
        let back = |clean: bool| {
            trial(
                "rolled-back",
                &format!(r#","rollback":{{"clean":{clean}}}"#),
            )
        };
        assert_eq!(
            tell_undone(1, Some(&back(true)), &Profile::default(), Palette::plain()).unwrap(),
            0
        );
        assert_eq!(
            tell_undone(4, Some(&back(false)), &Profile::default(), Palette::plain()).unwrap(),
            4
        );
        assert_eq!(
            tell_undone(3, None, &Profile::default(), Palette::plain())
                .unwrap_err()
                .exit,
            3
        );
    }
}
