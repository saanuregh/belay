//! `belay deploy --ask`: the plan the operator approves, and building exactly the systems it showed.

use std::collections::BTreeMap;

use super::HostRun;
use crate::build::{self, Toplevel};
use crate::cli::Global;
use crate::error::{Error, Result};
use crate::interrupt;
use crate::nix_ui;
use crate::reach::Reached;
use crate::report::{self, Outcome};
use crate::snapshot::Pinned;
use crate::terminal;
use crate::ui::{self, Palette};

/// Previews the rollout plan and asks the operator to confirm before building or activating. Returns the
/// systems they approved.
pub(super) fn confirm_plan(
    global: &Global,
    palette: Palette,
    pinned: Option<&Pinned>,
    reached: &[Reached],
) -> Result<BTreeMap<String, Toplevel>> {
    let names: Vec<String> = reached.iter().map(|r| r.host.name.clone()).collect();
    let source = pinned.map_or_else(|| Ok(global.source.clone()), Pinned::source);
    let toplevels = build::known_or_say(source, &names);
    interrupt::check()?;
    let rows = report::plan::rows(reached, &toplevels);
    ui::print_out(&report::plan::render(&rows, 0, global.verbose > 0, palette));
    nix_ui::print_plan_diffs(reached, &toplevels, global.verbose > 0, false, palette);
    let hosts = match reached {
        [only] => only.host.name.clone(),
        several => format!("these {} hosts", several.len()),
    };
    if !terminal::yes(&format!("Deploy {hosts}?")) {
        interrupt::check()?;
        return Err(Error::declined("not deployed; nothing changed"));
    }
    Ok(toplevels)
}

/// The systems to build, from the `pinned` commit or else the source as it is now. With `approved` ones
/// they are exactly those, unless `beforeBuild` hooks ran since and changed them: then the operator is
/// asked again.
pub(super) fn systems(
    global: &Global,
    pinned: Option<&Pinned>,
    approved: Option<BTreeMap<String, Toplevel>>,
    hooks_ran: bool,
    runs: &mut [HostRun],
) -> BTreeMap<String, Result<Toplevel>> {
    let names: Vec<String> = runs
        .iter()
        .filter(|host| host.settled.is_none())
        .map(|host| host.name().to_string())
        .collect();
    if names.is_empty() {
        return BTreeMap::new();
    }
    if let Some(approved) = &approved
        && !hooks_ran
        && names.iter().all(|name| approved.contains_key(name))
    {
        return names
            .into_iter()
            .map(|name| {
                let toplevel = Ok(approved[&name].clone());
                (name, toplevel)
            })
            .collect();
    }
    let evaluated = match pinned.map_or_else(|| Ok(global.source.clone()), Pinned::source) {
        Ok(source) => build::evaluate(&source, &names),
        Err(error) => names
            .iter()
            .map(|name| (name.clone(), Err(Error::failed(error.to_string()))))
            .collect(),
    };
    let Some(approved) = approved else {
        return evaluated;
    };
    let other: Vec<&str> = evaluated
        .iter()
        .filter(|(name, toplevel)| {
            toplevel
                .as_ref()
                .is_ok_and(|toplevel| approved.get(*name) != Some(toplevel))
        })
        .map(|(name, _)| name.as_str())
        .collect();
    if other.is_empty()
        || terminal::yes(&format!(
            "The systems of {} are not the ones shown above{}. Deploy them?",
            other.join(", "),
            if hooks_ran {
                ", because beforeBuild hooks ran since"
            } else {
                ""
            }
        ))
    {
        return evaluated;
    }
    for host in runs.iter_mut().filter(|host| host.settled.is_none()) {
        host.untouched(
            Outcome::Refused,
            "refused",
            "the systems were not approved".to_string(),
        );
    }
    BTreeMap::new()
}
