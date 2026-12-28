//! What reports say about the next boot: its protection, the staged system, and a failed boot trial.

use std::path::Path;

use belay_host::boot::{self, FAILED_FILE, FailedBoot, LoaderKind, PLAN_FILE, Plan};
use belay_host::config::BelayConfig;
use belay_protocol::BootReport;

use super::adapters::counted_entry;
use super::{BootPlan, booted, boots_next, default_system, facts, profile_target, staged};
use crate::trial::realpath;

/// The boot section of a report: the plan of a restart still owed, else the running system's
/// protection now; the staged system; a failed boot trial.
pub fn boot_report() -> Option<BootReport> {
    let booted = booted();
    let staged = staged();
    let failed: Option<FailedBoot> = boot::read_record(FAILED_FILE).ok().flatten();
    // Another tool may have made another system the next one, which the plan knows nothing of.
    let plan = boot::read_record(PLAN_FILE)
        .ok()
        .flatten()
        .filter(|plan: &Plan| match &staged {
            Some(staged) => staged.system == plan.system,
            None => boots_next(&plan.system, &profile_target(Path::new(&plan.system))),
        });
    let on_trial = match (staged, plan.as_ref().and_then(Plan::on_trial)) {
        (Some(staged), _) => Some((staged.system, staged.armed)),
        // Its install was cut short before the staged record, but the loader starts it.
        (None, Some(system)) => {
            // Without root the loader's files mostly look empty, which is no answer.
            let readable = matches!(default_system(LoaderKind::SystemdBoot), Ok(Some(_)));
            let no_tries = readable && matches!(counted_entry(system), Ok(None));
            Some((system.to_string(), !no_tries))
        }
        (None, None) => None,
    };
    let mut report = match plan {
        Some(plan) if plan.system != booted => plan.boot,
        _ => {
            let running = realpath("/run/current-system")?;
            let config = BelayConfig::read(Path::new(&running)).ok()?;
            let facts = facts(&running, &config.boot_loader);
            let resolved = boot::resolve_protection(config.boot_protection, &facts);
            BootPlan {
                wanted: config.boot_protection,
                resolved,
                loader: config.boot_loader,
                boot_change: false,
            }
            .report()
        }
    };
    report.armed = on_trial.as_ref().is_some_and(|(_, armed)| *armed);
    report.staged = on_trial.map(|(system, _)| system);
    if let Some(failed) = failed {
        report.warnings.push(failed.warning());
    }
    Some(report)
}
