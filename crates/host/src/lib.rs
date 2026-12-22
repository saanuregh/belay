//! belay's on-host engine. The modules here are pure: they read files and decide, and leave
//! running commands to the binary, so they are tested without systemd.

pub mod boot;
pub mod checks;
pub mod config;
pub mod decide;
pub mod error;
pub mod outcome;
pub mod restart;
pub mod script;
pub mod state;
pub mod units;

pub use error::Error;
