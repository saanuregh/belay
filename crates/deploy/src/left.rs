//! Where each host stands whose change this run started, for a run that a second Ctrl-C ends before the
//! hosts are decided.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use belay_protocol::{TrialReport, exit};

use crate::drive::rollback_at;
use crate::error::Error;
use crate::report::ending::Ending;
use crate::report::next::Typed;
use crate::ui::{counted, format_seconds};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// Its trial was asked for, but the answer is not in.
    Starting,
    /// It was asked to keep the new system for the next boot, which nothing undoes.
    KeepingForNextBoot,
    /// Its timer rolls the trial back at this moment, when the engine said so.
    OnTrial(Option<Instant>),
    ToldToRollBack(Option<Instant>),
    ToldToKeep,
    Restarting,
    Decided(Ending),
}

static HOSTS: Mutex<BTreeMap<String, Standing>> = Mutex::new(BTreeMap::new());

fn hosts() -> MutexGuard<'static, BTreeMap<String, Standing>> {
    HOSTS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn set(host: &str, standing: Standing) {
    hosts().insert(host.to_string(), standing);
}

/// The host is told to roll back. After a confirm that no longer decides.
pub fn told_to_roll_back(host: &str) {
    let mut hosts = hosts();
    let timer = match hosts.get(host) {
        Some(Standing::ToldToKeep) => return,
        Some(Standing::OnTrial(timer)) => *timer,
        _ => None,
    };
    hosts.insert(host.to_string(), Standing::ToldToRollBack(timer));
}

/// How the host ended is printed, so nothing about it is left to say, unless somebody has to look at it.
pub fn reported(host: &str) {
    let mut hosts = hosts();
    if let Some(Standing::Decided(ending)) = hosts.get(host)
        && *ending != Ending::NeedsHuman
    {
        hosts.remove(host);
    }
}

/// The error that ends a run at a second Ctrl-C.
pub fn error() -> Error {
    render(&hosts(), Instant::now(), &Typed::now())
}

fn render(hosts: &BTreeMap<String, Standing>, now: Instant, typed: &Typed) -> Error {
    let open: Vec<&str> = hosts
        .iter()
        .filter(|(_, standing)| !matches!(standing, Standing::Decided(_)))
        .map(|(host, _)| host.as_str())
        .collect();
    let mut message = match open.len() {
        0 => "stopped at once".to_string(),
        1 => "stopped at once; 1 host is not decided yet".to_string(),
        count => format!(
            "stopped at once; {} are not decided yet",
            counted(count, "host")
        ),
    };
    for (host, standing) in hosts {
        message.push_str(&format!("\n  {host}: {}", standing.words(now)));
    }
    let needs_human = hosts
        .values()
        .any(|standing| *standing == Standing::Decided(Ending::NeedsHuman));
    let code = if needs_human {
        exit::NEEDS_HUMAN
    } else {
        exit::INTERRUPTED
    };
    let error = Error::new(code, message);
    if open.is_empty() {
        return error;
    }
    error.with_see(typed.status(&open))
}

impl Standing {
    pub fn told_to_roll_back(trial: &TrialReport) -> Standing {
        let left = trial.seconds_left;
        Standing::ToldToRollBack(left.map(|left| rollback_at(Some(left))))
    }

    fn words(self, now: Instant) -> String {
        let when = |timer: Option<Instant>| {
            timer.map_or_else(String::new, |timer| {
                let left = timer.saturating_duration_since(now).as_secs();
                format!(" in about {}", format_seconds(left))
            })
        };
        match self {
            Standing::Starting => "may run a trial, which its own timer undoes".to_string(),
            Standing::KeepingForNextBoot => {
                "may keep the new system for the next boot; no timer undoes this".to_string()
            }
            Standing::OnTrial(timer) => format!(
                "not told to roll back yet; its own timer undoes the trial{}",
                when(timer)
            ),
            Standing::ToldToRollBack(timer) => format!(
                "told to roll back; if that did not reach it, its own timer does{}",
                when(timer)
            ),
            Standing::ToldToKeep => {
                "told to keep the new system; if that did not reach it, its own timer undoes the trial"
                    .to_string()
            }
            Standing::Restarting => {
                "told to restart; belay did not see how that ended".to_string()
            }
            Standing::Decided(Ending::Interrupted) => {
                "interrupted; its trial has ended".to_string()
            }
            Standing::Decided(ending) => ending.word().to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::ui::Palette;

    fn told(hosts: &[(&str, Standing)], now: Instant) -> Error {
        let hosts = hosts
            .iter()
            .map(|(host, standing)| (host.to_string(), *standing))
            .collect();
        render(&hosts, now, &Typed::default())
    }

    #[test]
    fn a_run_that_is_left_says_where_each_host_stands() {
        let now = Instant::now();
        let timer = Some(now + Duration::from_secs(80));
        let error = told(
            &[
                ("canary", Standing::Decided(Ending::Switched)),
                ("gw", Standing::ToldToRollBack(None)),
                ("web-1", Standing::OnTrial(timer)),
            ],
            now,
        );
        assert_eq!(error.exit, exit::INTERRUPTED);
        assert_eq!(
            error.render(Palette::plain()),
            "belay: stopped at once; 2 hosts are not decided yet\n  \
             canary: switched\n  \
             gw: told to roll back; if that did not reach it, its own timer does\n  \
             web-1: not told to roll back yet; its own timer undoes the trial in about 1m 20s\n  \
             see: belay status gw web-1 -v\n"
        );
    }

    #[test]
    fn a_host_that_needs_a_human_still_does() {
        let now = Instant::now();
        let error = told(&[("gw", Standing::Decided(Ending::NeedsHuman))], now);
        assert_eq!(error.exit, exit::NEEDS_HUMAN);
        assert_eq!(error.to_string(), "stopped at once\n  gw: needs a human");
        assert_eq!(told(&[], now).to_string(), "stopped at once");
    }
}
