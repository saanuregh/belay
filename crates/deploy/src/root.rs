//! Root on hosts outside a deploy, for the commands that make engine calls or run programs on them.

use crate::cli::Global;
use crate::error::Result;
use crate::reach::Probe;
use crate::session::Session;
use crate::setup::{OnDemand, Setup};
use crate::ssh::Target;
use crate::sudo::{self, Login};

/// Opens a session on the contacted hosts, by name, with root on each. The settings are loaded only
/// for a login that needs sudo, or when the command `runs_programs` of the operator's.
pub fn session<'a>(
    global: &Global,
    on_demand: &'a OnDemand,
    runs_programs: bool,
    contacted: &[(&str, &(Target, Probe))],
    at_once: usize,
) -> Result<(Session, &'a Setup)> {
    let session = Session::default();
    let logins: Vec<Login> = contacted
        .iter()
        .map(|(name, (target, probe))| {
            session.reached(name, target.clone());
            Login {
                name,
                target,
                root: probe.uid == 0,
            }
        })
        .collect();
    let setup = on_demand.get(runs_programs || logins.iter().any(|login| !login.root))?;
    session.set_credentials(sudo::collect(
        &logins,
        at_once,
        setup.settings.sudo.password_command.as_deref(),
        &setup.programs,
        !global.non_interactive,
    )?);
    Ok((session, setup))
}
