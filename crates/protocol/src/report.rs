//! The one JSON object every `belay-host … --json` call prints (protocol 1).

use serde::{Deserialize, Serialize};

/// What one engine call answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub protocol: u32,
    /// The engine's version.
    pub engine: String,
    pub result: ResultKind,
    pub boot_id: String,
    /// `/run/current-system`.
    pub running: String,
    /// `/run/booted-system`.
    pub booted: String,
    /// The system the boot loader starts by default, when the engine can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<TrialReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<BootReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_check: Option<BootCheckReport>,
    /// What `belay-host check` found, for every check of the running system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<CheckReport>>,
    /// Units in the failed state now.
    #[serde(default)]
    pub failed_units: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<RestartReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
}

impl Report {
    /// The report in what an engine call printed: the last line that is a JSON object.
    pub fn last_in(stdout: &str) -> Option<Report> {
        stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| line.starts_with('{'))
            .and_then(|line| serde_json::from_str(line).ok())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResultKind {
    Started,
    /// The new system already runs and is the boot default.
    Unchanged,
    /// The new system runs but was never confirmed as the boot default.
    Unconfirmed,
    Refused,
    Busy,
    /// Nothing was activated; the new system needs a reboot (`switch-to-configuration` exit 100).
    NeedsReboot,
    Ok,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrialReport {
    pub id: String,
    pub phase: Phase,
    pub goal: Goal,
    pub confirm: ConfirmMode,
    pub old: String,
    pub new: String,
    /// Seconds until the running rollback timer fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds_left: Option<u64>,
    /// Seconds every check has kept passing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_for: Option<u64>,
    /// Who claimed the trial's decision link, if anyone yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<DecisionLink>,
    #[serde(default)]
    pub checks: Vec<CheckReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackReport>,
    /// The confirm's exit status once it finished: 0 kept as asked, 4 kept running but not made
    /// the boot default (the message says why).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_exit: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Activating,
    Checking,
    AwaitingConfirm,
    Confirming,
    Confirmed,
    RollingBack,
    RolledBack,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Goal {
    Switch,
    Test,
    Boot,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfirmMode {
    #[serde(rename = "self")]
    SelfConfirm,
    Remote,
    #[serde(other)]
    Unknown,
}

/// The value the decision link `/run/belay/<id>/decision` points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DecisionLink {
    Confirmed,
    RollingBack,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckReport {
    pub name: String,
    pub unit: String,
    pub state: CheckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckStatus {
    Passed,
    Pending,
    Failed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RollbackReport {
    /// The old system's `switch-to-configuration test` exited 0.
    pub clean: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
    #[serde(default)]
    pub failed_units: Vec<String>,
    /// What began it; absent when the engine does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<RollbackCause>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RollbackCause {
    /// Someone asked for it: `belay rollback`, or a Ctrl-C.
    Request,
    /// The activation, the checks or the confirm took too long.
    TimeLimit,
    /// The trial itself: its activation, a check or a unit failed.
    Trial,
    /// The process that ran the trial died.
    WorkerDied,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BootReport {
    pub protection: Protection,
    /// The configured value when it differs from `protection`, e.g. `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_from: Option<Protection>,
    /// A system staged for the next boot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged: Option<String>,
    /// A one-time boot entry is armed.
    pub armed: bool,
    #[serde(default)]
    pub proof: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// How a restart into a new boot input is protected (`belay.boot.protection`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protection {
    Auto,
    Counting,
    Oneshot,
    GrubReboot,
    Kexec,
    None,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BootCheckReport {
    pub state: BootCheckState,
    #[serde(default)]
    pub checks: Vec<CheckReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BootCheckState {
    None,
    Pending,
    Passed,
    Failed,
    Skipped,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RestartReport {
    pub needed: bool,
    #[serde(default)]
    pub reasons: Vec<Reason>,
}

/// Why the running system differs from what a reboot would start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Reason {
    Kernel,
    Initrd,
    KernelModules,
    KernelParams,
    Dtbs,
    InitInterface,
    /// A `system.switch.inhibitors` entry whose value changed.
    Inhibitor {
        name: String,
    },
    Firmware,
    /// `etc/modprobe.d`.
    ModuleOptions,
    Fstab,
    Crypttab,
    /// A `belay.restart.triggers` entry whose value changed.
    Trigger {
        name: String,
    },
    /// A running service the switch does not restart, whose unit changed.
    Unit {
        name: String,
    },
    /// The next boot starts a system that was never activated: kept for the next boot only
    /// (`--goal boot`, the shim's `boot`), with no other reason.
    NotActivated,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    pub reason: RefusalReason,
    /// What the refused step printed, for the operator.
    #[serde(default)]
    pub output: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefusalReason {
    Busy,
    Locked,
    Inhibitors,
    InitInterface,
    BootSpace,
    BeforeTrialHook,
    NoEngine,
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests;
