//! The JSON protocol between the `belay` deploy command and the on-host `belay-host` engine.
//!
//! Every `belay-host … --json` call prints one [`Report`]. Within a protocol version fields are
//! only added, so readers ignore unknown fields, and every enum the deploy command reads has an
//! `Unknown` variant that absorbs values from a newer engine.
//!
//! Optional fields: an `Option` that is `None` is omitted from the output, and a list is always
//! written, possibly empty. Readers accept both a missing field and `null` for an `Option`, and a
//! missing list as empty.

mod report;
pub mod units;

pub use report::{
    BootCheckReport, BootCheckState, BootReport, CheckReport, CheckStatus, ConfirmMode,
    DecisionLink, Goal, Phase, Protection, Reason, Refusal, RefusalReason, Report, RestartReport,
    ResultKind, RollbackCause, RollbackReport, TrialReport,
};

/// The protocol version this build speaks. Fields are only added within a version.
pub const PROTOCOL: u32 = 1;

/// How a boot warning begins that only this restart has no protection, where later ones will have. The deploy
/// command then does not advise to give the protection up.
pub const NOT_PROTECTED_YET: &str = "this restart is not protected yet: ";

/// Exit codes shared by both binaries.
pub mod exit {
    pub const OK: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const REFUSED: i32 = 3;
    pub const NEEDS_HUMAN: i32 = 4;
    pub const PENDING: i32 = 75;
    pub const NEEDS_REBOOT: i32 = 100;
    pub const INTERRUPTED: i32 = 130;
}
