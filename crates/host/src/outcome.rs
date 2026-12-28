//! How a trial stands, from its state file and the files its units leave beside it: the decision
//! link, the confirm record and the rollback record. Each file has one writer, so a reader never
//! sees two units race on one file.

use std::collections::BTreeMap;

use belay_protocol::{
    DecisionLink, Phase, RefusalReason, RollbackCause, RollbackReport, exit, units,
};
use serde::{Deserialize, Serialize};

use crate::state::TrialState;
use crate::units::is_login_session;

/// What the confirm unit wrote when it finished (`/run/belay/<id>/confirm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmRecord {
    /// 0 when the new system is kept as asked; 4 when it runs but could not be made the boot
    /// default.
    pub exit: i32,
    #[serde(default)]
    pub message: Option<String>,
}

impl ConfirmRecord {
    /// Stands in for the record of a confirm unit that died before it wrote one. The confirm may be
    /// run again: the decision stands, and keeping the system twice does no harm.
    pub fn cut_short(state: &TrialState) -> ConfirmRecord {
        let TrialState { id, new, .. } = state;
        ConfirmRecord {
            exit: exit::NEEDS_HUMAN,
            message: Some(format!(
                "{new} runs, but the confirm of trial {id} died before it finished keeping it; to \
                 finish, run on the host: sudo {new}/bin/belay-host confirm --id {id}"
            )),
        }
    }
}

/// The properties of a trial's unit that the functions below read.
pub const UNIT_PROPERTIES: [&str; 4] = ["LoadState", "ActiveState", "SubState", "Job"];

/// Whether a unit neither runs nor waits to start. One that stays active after its program ended
/// (`RemainAfterExit=`) has ended too.
pub fn unit_ended(properties: &BTreeMap<String, String>) -> bool {
    let ended = matches!(
        (
            property(properties, "ActiveState"),
            property(properties, "SubState")
        ),
        ("inactive" | "failed", _) | ("active", "exited")
    );
    ended && !has_job(properties)
}

/// Whether systemd still knows that an ended unit was started.
pub fn unit_ran(properties: &BTreeMap<String, String>) -> bool {
    matches!(property(properties, "ActiveState"), "active" | "failed")
}

/// Whether systemd knows no such unit, so a transient one that stays after its end never started.
pub fn unit_unknown(properties: &BTreeMap<String, String>) -> bool {
    property(properties, "LoadState") == "not-found" && !has_job(properties)
}

fn has_job(properties: &BTreeMap<String, String>) -> bool {
    !matches!(property(properties, "Job"), "" | "0")
}

fn property<'a>(properties: &'a BTreeMap<String, String>, name: &str) -> &'a str {
    properties.get(name).map_or("", String::as_str)
}

/// What the rollback unit wrote when it finished (`/run/belay/<id>/rollback`), as `key=value`
/// lines from its shell script.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RollbackRecord {
    /// The old system's `switch-to-configuration test` status; `None` when the rollback was
    /// killed or its status is not a number.
    pub exit: Option<i32>,
    /// It ran the old system's activation; false when the switch lock stayed held.
    pub lock_acquired: bool,
    /// Every `afterRollback` hook passed.
    pub hooks_ok: bool,
    /// Restoring the profile and boot default succeeded (or was not needed).
    pub boot_ok: bool,
    /// The trial's worker had ended without deciding the trial when the rollback began.
    pub worker_died: bool,
    /// The timer that started the rollback, when one did and systemd named it.
    pub trigger: Option<String>,
    /// Someone asked for the rollback before anything had begun it.
    pub asked: bool,
    pub failed_units: Vec<String>,
}

impl RollbackRecord {
    pub fn parse(text: &str) -> RollbackRecord {
        let mut record = RollbackRecord {
            boot_ok: true,
            ..RollbackRecord::default()
        };
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "exit" => record.exit = value.parse().ok(),
                "lock" => record.lock_acquired = value == "acquired",
                "hooks" => record.hooks_ok = value == "ok",
                "boot" => record.boot_ok = value == "ok",
                "worker" => record.worker_died = value == "died",
                "trigger" => record.trigger = Some(value.to_string()),
                "asked" => record.asked = value == "yes",
                "failed" if !value.is_empty() && !is_login_session(value) => {
                    record.failed_units.push(value.to_string());
                }
                _ => {}
            }
        }
        record
    }

    /// The old system was activated without a failed unit, every hook passed, and the profile and
    /// boot default were restored when needed.
    pub fn clean(&self) -> bool {
        self.exit == Some(0) && self.lock_acquired && self.hooks_ok && self.boot_ok
    }

    pub fn report(&self, state: &TrialState) -> RollbackReport {
        RollbackReport {
            clean: self.clean(),
            exit: self.exit,
            failed_units: self.failed_units.clone(),
            cause: began(state, self).map(|(cause, _)| cause),
        }
    }
}

/// The files beside a trial's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrialFiles {
    pub decision: Option<DecisionLink>,
    pub confirm: Option<ConfirmRecord>,
    pub rollback: Option<RollbackRecord>,
}

/// What began the rollback, and that in words where the worker did not say it. `None` when nothing
/// shows it: systemd names a timer only as far as it can, so a missing name proves no request.
fn began(
    state: &TrialState,
    record: &RollbackRecord,
) -> Option<(RollbackCause, Option<&'static str>)> {
    if record.worker_died {
        let died = "the process that ran the trial died before the trial was decided";
        return Some((RollbackCause::WorkerDied, Some(died)));
    }
    let started_by = |timer: String| record.trigger.as_ref() == Some(&timer);
    let late = |what| Some((RollbackCause::TimeLimit, Some(what)));
    if started_by(units::rollback_activation_timer(&state.id)) {
        late("the activation took longer than its time limit")
    } else if started_by(units::rollback_confirm_timer(&state.id)) {
        late(match state.phase {
            Phase::AwaitingConfirm => "nobody confirmed it in time",
            // It confirms itself.
            Phase::Confirming => "the confirm did not finish in time",
            _ => "the checks did not pass in time",
        })
    } else if state.phase == Phase::RollingBack {
        // Only the worker writes this phase, before it starts the rollback.
        Some((RollbackCause::Trial, None))
    } else {
        record.asked.then_some((RollbackCause::Request, None))
    }
}

/// What the report says about the trial: the confirm's words, else the worker's last ones, after the
/// worker's own death or the time limit when that is why the trial was rolled back.
pub fn message(state: &TrialState, files: &TrialFiles) -> Option<String> {
    let confirm = files
        .confirm
        .as_ref()
        .and_then(|record| record.message.clone());
    let said = confirm.or_else(|| state.message.clone());
    let rollback = files.rollback.as_ref();
    let Some(began) = rollback.and_then(|record| began(state, record)?.1) else {
        return said;
    };
    Some(said.map_or_else(|| began.to_string(), |said| format!("{began}; {said}")))
}

/// The record that a trial's units still owe before the trial settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owed {
    Confirm,
    /// Of the rollback, or of the worker's refusal; also while the trial is undecided.
    Rollback,
}

/// `None` once the trial has its last record, or when another engine decided it.
pub fn owed_record(state: &TrialState, files: &TrialFiles) -> Option<Owed> {
    match files.decision {
        Some(DecisionLink::Confirmed) => files.confirm.is_none().then_some(Owed::Confirm),
        Some(DecisionLink::RollingBack) | None => {
            (files.rollback.is_none() && state.phase != Phase::RolledBack).then_some(Owed::Rollback)
        }
        Some(_) => None,
    }
}

/// Stands in for the owed record of units that ended without it, so that the trial settles and needs
/// a human.
pub fn settle_lost(state: &mut TrialState, files: &mut TrialFiles) {
    match owed_record(state, files) {
        Some(Owed::Confirm) => files.confirm = Some(ConfirmRecord::cut_short(state)),
        Some(Owed::Rollback) => {
            // A rollback that could not create the link, because /run was full, ran without it.
            files.decision = Some(DecisionLink::RollingBack);
            files.rollback = Some(RollbackRecord::default());
            let id = &state.id;
            let lost = format!(
                "trial {id} ended without a record of how; look at what runs, and at: sudo \
                 journalctl -u belay-trial-{id} -u belay-rollback-{id}"
            );
            state.message = Some(match state.message.take() {
                Some(message) => format!("{message}; {lost}"),
                None => lost,
            });
        }
        None => {}
    }
}

/// The phase to report. The decision link outranks the worker's phase, because the worker may
/// write one more round after the confirm or the rollback claimed the trial.
pub fn phase(state: &TrialState, files: &TrialFiles) -> Phase {
    match files.decision {
        Some(DecisionLink::Confirmed) if files.confirm.is_some() => Phase::Confirmed,
        Some(DecisionLink::Confirmed) => Phase::Confirming,
        Some(DecisionLink::RollingBack)
            if files.rollback.is_some() || state.phase == Phase::RolledBack =>
        {
            Phase::RolledBack
        }
        Some(DecisionLink::RollingBack) => Phase::RollingBack,
        _ => state.phase,
    }
}

/// Whether a waiting caller can return: the trial is decided, or it waits for someone else's
/// confirm.
pub fn settled(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::AwaitingConfirm | Phase::Confirmed | Phase::RolledBack
    )
}

/// The exit status that says how the trial stands: 0 kept or awaiting its confirm, 1 rolled
/// back cleanly, 3 refused before anything was activated, 4 needs a human, 75 still running, 100
/// nothing activated because the init interface changed (the new system waits for a reboot).
pub fn exit_status(state: &TrialState, files: &TrialFiles) -> i32 {
    match phase(state, files) {
        Phase::AwaitingConfirm => exit::OK,
        Phase::Confirmed => files.confirm.as_ref().map_or(exit::OK, |c| c.exit),
        Phase::RolledBack
            if state
                .refusal
                .as_ref()
                .is_some_and(|refusal| refusal.reason == RefusalReason::InitInterface) =>
        {
            exit::NEEDS_REBOOT
        }
        Phase::RolledBack if state.refusal.is_some() => exit::REFUSED,
        Phase::RolledBack => match &files.rollback {
            Some(record) if record.clean() => exit::FAILED,
            _ => exit::NEEDS_HUMAN,
        },
        _ => exit::PENDING,
    }
}

#[cfg(test)]
mod tests;
