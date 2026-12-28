//! The one live row of a switch of this machine, from sudo's password to the ending.

use belay_protocol::{Phase, TrialReport};

use crate::drive::words;
use crate::ui::{format_seconds, visible_len};

use super::activation::Activation;
use super::generations::Profile;

/// What belay waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// A trial, which Ctrl-C undoes, unless the new system ran before it.
    Trial { undoes: bool },
    /// The boot loader, which nothing cuts short.
    NextBoot,
    /// The rollback of a trial that ran already.
    Undo,
}

/// Columns below which the start of a detail says nothing.
const LEAST_DETAIL: usize = 12;

/// What the row knows so far.
#[derive(Debug)]
pub struct Live {
    pub wait: Wait,
    /// Names the systems.
    pub profile: Profile,
    /// The system that runs before. A trial may go back to another one, and says so once it is known.
    pub runs: String,
    pub activation: Activation,
    pub trial: Option<TrialReport>,
}

impl Live {
    pub fn new(wait: Wait, runs: String) -> Live {
        Live {
            wait,
            profile: Profile::now(),
            runs,
            activation: Activation::default(),
            trial: None,
        }
    }

    /// The row after `seconds`, for a terminal of `width` columns. Where it does not fit, first what a step
    /// says about itself is cut or left out, then the name in what Ctrl-C does.
    pub fn row(&self, seconds: u64, interrupted: bool, width: usize) -> String {
        let took = format_seconds(seconds);
        let old = self.trial.as_ref().map_or(&self.runs, |trial| &trial.old);
        let old = self.profile.short(old);
        let undoes = match self.wait {
            Wait::NextBoot => return format!("installing it for the next boot · {took}"),
            Wait::Undo => return format!("going back to {old} · {took}"),
            Wait::Trial { undoes } => undoes,
        };
        let phase = self.trial.as_ref().map(|trial| trial.phase);
        let kept = matches!(phase, Some(Phase::Confirming | Phase::Confirmed));
        let rolls_back = matches!(phase, Some(Phase::RollingBack | Phase::RolledBack));
        let undecided = !kept && !rolls_back;
        let going_back = rolls_back || (undecided && interrupted && undoes);
        let (step, detail, mut rest) = if going_back {
            (format!("going back to {old}"), None, vec![took])
        } else if kept {
            ("keeping it for the next boot".to_string(), None, vec![took])
        } else {
            match &self.trial {
                Some(trial) if matches!(trial.phase, Phase::Checking | Phase::AwaitingConfirm) => {
                    let detail = words::not_passing(&trial.checks).join("; ");
                    let left = trial.seconds_left.map(words::rolls_back_in);
                    (
                        words::step(trial),
                        (!detail.is_empty()).then(|| detail.replace('\n', " ")),
                        vec![left.unwrap_or(took)],
                    )
                }
                _ => match self.activation.now() {
                    Some(now) => ("activating".to_string(), Some(now.to_string()), vec![took]),
                    None => ("starting the switch".to_string(), None, vec![took]),
                },
            }
        };
        let short = rest.join(" · ");
        if undoes && interrupted {
            rest.push("Ctrl-C again leaves at once".to_string());
        } else if undoes && undecided {
            rest.push(format!("Ctrl-C goes back to {old}"));
        }
        let rest = rest.join(" · ");
        // The spinner, a separator and the last column.
        let left = width.saturating_sub(visible_len(&step) + visible_len(&rest) + 6);
        // With a separator of its own.
        let room = left.saturating_sub(3);
        match detail {
            Some(detail) if room >= LEAST_DETAIL => {
                let detail = console::truncate_str(&detail, room, "…");
                format!("{step} · {detail} · {rest}")
            }
            _ if left == 0 && undoes && undecided && !interrupted => {
                format!("{step} · {short} · Ctrl-C goes back")
            }
            _ => format!("{step} · {rest}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::super::activation::{Entry, From};
    use super::super::generations::Generation;
    use super::*;

    fn live() -> Live {
        let generation = |number, system: &str| Generation {
            number,
            system: system.to_string(),
            made: UNIX_EPOCH,
            nixos_version: None,
            kernel: None,
            has_engine: true,
        };
        Live {
            wait: Wait::Trial { undoes: true },
            profile: Profile::with(
                vec![generation(360, "/default"), generation(361, "/o")],
                361,
            ),
            runs: "/o".to_string(),
            activation: Activation::default(),
            trial: None,
        }
    }

    fn at(phase: &str) -> Live {
        let trial = format!(
            r#"{{"id":"T","phase":"{phase}","goal":"switch","confirm":"self","old":"/o","new":"/n",
                "seconds_left":161,"checks":[{{"name":"web","unit":"w","state":"passed"}},
                {{"name":"api","unit":"a","state":"pending","message":"HTTP 503\nfrom the upstream"}}]}}"#
        );
        Live {
            trial: Some(serde_json::from_str(&trial).unwrap()),
            ..live()
        }
    }

    #[test]
    fn a_switch_step_by_step() {
        let mut starting = live();
        assert_eq!(
            starting.row(0, false, 100),
            "starting the switch · 0s · Ctrl-C goes back to generation 361"
        );
        starting.activation.take(&Entry {
            from: From::Activation,
            text: "restarting the following units: web.service".to_string(),
        });
        assert_eq!(
            starting.row(2, false, 100),
            "activating · restarting web · 2s · Ctrl-C goes back to generation 361"
        );
        assert_eq!(
            at("checking").row(9, false, 110),
            "checking 1/2 · api: HTTP 503 from the upstream · rolls back in 2m 41s · Ctrl-C goes back to \
             generation 361"
        );
        assert_eq!(
            at("confirming").row(5, false, 100),
            "keeping it for the next boot · 5s"
        );
        assert_eq!(
            at("rolling-back").row(3, false, 100),
            "going back to generation 361 · 3s"
        );
    }

    #[test]
    fn a_trial_may_go_back_to_another_system_than_the_one_that_runs() {
        let mut back = at("rolling-back");
        back.trial.as_mut().unwrap().old = "/default".to_string();
        assert_eq!(back.row(3, false, 100), "going back to generation 360 · 3s");
    }

    #[test]
    fn a_long_message_gives_way_to_what_ctrl_c_does() {
        let row = at("checking").row(9, false, 90);
        assert!(row.ends_with("Ctrl-C goes back to generation 361"), "{row}");
        assert!(
            row.contains("api: HTTP…") || row.contains("api: HTTP 5"),
            "{row}"
        );
        assert!(visible_len(&row) <= 90, "{row}");
        assert_eq!(
            at("checking").row(9, false, 80),
            "checking 1/2 · rolls back in 2m 41s · Ctrl-C goes back to generation 361"
        );
        assert_eq!(
            at("checking").row(9, false, 60),
            "checking 1/2 · rolls back in 2m 41s · Ctrl-C goes back"
        );
    }

    #[test]
    fn ctrl_c_says_what_it_does_only_while_it_does() {
        let back = "going back to generation 361 · 3s · Ctrl-C again leaves at once";
        assert_eq!(live().row(3, true, 100), back);
        assert_eq!(at("activating").row(3, true, 100), back);
        assert_eq!(at("rolling-back").row(3, true, 100), back);
        // Decided before it: the new system stays.
        assert_eq!(
            at("confirming").row(3, true, 100),
            "keeping it for the next boot · 3s · Ctrl-C again leaves at once"
        );
        // It ran before, so there is nothing to undo.
        let waits = |wait| Live { wait, ..live() };
        let ran = waits(Wait::Trial { undoes: false });
        assert_eq!(ran.row(1, false, 100), "starting the switch · 1s");
        assert_eq!(
            waits(Wait::NextBoot).row(1, true, 100),
            "installing it for the next boot · 1s"
        );
        assert_eq!(
            waits(Wait::Undo).row(1, false, 100),
            "going back to generation 361 · 1s"
        );
    }
}
