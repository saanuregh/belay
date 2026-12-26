//! `belay restart`: a protected restart of each selected host that owes one, one host at a time.

use std::time::Instant;

use belay_protocol::{Report, exit};
use serde_json::json;

use super::{contact, selected};
use crate::cli::{Global, RestartOptions};
use crate::drive::runs_and_boots;
use crate::engine;
use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::{self, Host, Selection};
use crate::restart::{self, Restarted};
use crate::root;
use crate::settle;
use crate::setup::OnDemand;
use crate::terminal;
use crate::ui::errln;
use crate::ui::progress::{HostJob, SessionGuard};
use crate::ui::{self, Palette};

/// How `belay restart` left one host.
struct Ended {
    status: Status,
    report: Option<Report>,
    message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    NotNeeded,
    Done,
    /// The host answers, and the engine did not restart it.
    Refused,
    /// The host could not be asked, so nothing changed on it.
    Unavailable,
    NeedsHuman,
    Interrupted,
    /// Not tried, because of an earlier host or Ctrl-C.
    Skipped,
}

impl Status {
    /// The `status` of the JSON line.
    fn name(self) -> &'static str {
        match self {
            Status::NotNeeded => "not-needed",
            Status::Done => "done",
            Status::Refused | Status::Unavailable => "refused",
            Status::NeedsHuman => "needs-human",
            Status::Interrupted => "interrupted",
            Status::Skipped => "skipped",
        }
    }

    fn code(self) -> i32 {
        match self {
            Status::NotNeeded | Status::Done | Status::Skipped => exit::OK,
            Status::Refused | Status::Unavailable => exit::REFUSED,
            Status::NeedsHuman => exit::NEEDS_HUMAN,
            Status::Interrupted => exit::INTERRUPTED,
        }
    }

    /// Whether the hosts after it stay as they are: with one host down or in doubt, restarting the
    /// next may take a whole service down.
    fn stops(self) -> bool {
        matches!(self, Status::Unavailable | Status::NeedsHuman)
    }
}

impl Ended {
    fn new(status: Status, report: Option<Report>, message: Option<String>) -> Ended {
        Ended {
            status,
            report,
            message,
        }
    }

    fn json(&self, host: &str) -> String {
        let mut line = json!({"type": "restart", "host": host, "status": self.status.name()});
        if let Some(report) = &self.report {
            line["report"] = json!(report);
        }
        // What the checks said after a restart that worked is only a warning.
        let key = if self.status == Status::Done {
            "warning"
        } else {
            "message"
        };
        if let Some(message) = &self.message {
            line[key] = json!(message);
        }
        line.to_string()
    }

    fn line(&self, host: &str, palette: Palette) -> String {
        let message = self.message.as_deref().unwrap_or_default();
        let state = self.report.as_ref().map(runs_and_boots).unwrap_or_default();
        let (mark, text) = match self.status {
            Status::NotNeeded => (palette.check_mark(), palette.dim("no restart needed")),
            Status::Done => {
                let note = if message.is_empty() {
                    String::new()
                } else {
                    format!("; {message}")
                };
                (
                    palette.check_mark(),
                    format!("{}: {state}{note}", palette.ok("restart done")),
                )
            }
            Status::Refused => (
                palette.warn_mark(),
                format!("{}; the restart is still needed", palette.warn(message)),
            ),
            Status::Unavailable => (palette.cross_mark(), palette.err(message)),
            Status::NeedsHuman => (
                palette.cross_mark(),
                format!("{}; see `belay status {host}`", palette.err(message)),
            ),
            Status::Interrupted => (
                palette.warn_mark(),
                format!("{}; see `belay status {host}`", palette.warn(message)),
            ),
            Status::Skipped => (
                palette.dim("–"),
                palette.dim(&format!("not restarted: {message}")),
            ),
        };
        if palette.styled {
            format!("{mark} {}: {text}", palette.bold(host))
        } else {
            format!("{host}: {text}")
        }
    }
}

/// `belay restart`: restarts each selected host that owes a restart, one at a time, and waits
/// for its new boot, its boot check and the checks that do not decide. An unprotected restart is
/// announced, not refused: the operator asked for it. A host that cannot be reached or did not come
/// back leaves the ones after it alone, unless `keep_going`.
pub fn restart(global: &Global, selection: &Selection, options: &RestartOptions) -> Result<i32> {
    if options.pick && (global.non_interactive || !terminal::present()) {
        return Err(Error::refused(
            "`--pick` needs an interactive terminal; pass host selectors instead",
        ));
    }
    let palette = Palette::stdout(global.color);
    let on_demand = OnDemand::new(&global.source);
    let hosts = if options.pick {
        let all = inventory::all_deployable(&global.source)?;
        terminal::pick_hosts(
            &all,
            "Select hosts to restart",
            Palette::stderr(global.color),
        )?
    } else {
        selected(global, selection)?
    };
    let mut codes = Vec::new();
    let mut stopped = None;
    for host in &hosts {
        let ended = if interrupt::interrupted() {
            Ended::new(
                Status::Skipped,
                None,
                Some("the run was interrupted".into()),
            )
        } else if let Some(earlier) = &stopped {
            let why = format!("{earlier} needs attention first (`--keep-going` goes on)");
            Ended::new(Status::Skipped, None, Some(why))
        } else {
            restart_one(global, &on_demand, host)
        };
        if ended.status.stops() && !options.keep_going {
            stopped = stopped.or(Some(host.name.clone()));
        }
        codes.push(ended.status.code());
        ui::println_out(&if global.json {
            ended.json(&host.name)
        } else {
            ended.line(&host.name, palette)
        });
    }
    Ok([exit::NEEDS_HUMAN, exit::INTERRUPTED, exit::REFUSED]
        .into_iter()
        .find(|code| codes.contains(code))
        .unwrap_or(exit::OK))
}

fn restart_one(global: &Global, on_demand: &OnDemand, host: &Host) -> Ended {
    let name = &host.name;
    let reached = contact(host, None).and_then(|(contacted, report)| {
        let (session, _) = root::session(global, on_demand, false, &[(name, &contacted)], 1)?;
        Ok((session, report))
    });
    let (session, report) = match reached {
        Ok(reached) => reached,
        Err(_) if interrupt::interrupted() => {
            return Ended::new(
                Status::Skipped,
                None,
                Some("the run was interrupted".into()),
            );
        }
        Err(error) => {
            return Ended::new(Status::Unavailable, None, Some(error.to_string()));
        }
    };
    let Some(owed) = engine::restart_owed(&report) else {
        return Ended::new(Status::NotNeeded, Some(report), None);
    };
    errln!("belay: {name}: restart needed: {}", restart::why(owed));
    if let Some(why) = restart::unprotected(report.boot.as_ref()) {
        errln!("belay: {name}: warning: {why}");
    }
    let _progress = SessionGuard::start(global.color, global.json);
    let job = HostJob::standalone(name, "restarting…");
    let ended = match restart::restart(&session, host, engine::CURRENT, &report, &job) {
        Restarted::Done(report) => {
            let warning = settle::wait(&session, host, Instant::now(), &job);
            Ended::new(Status::Done, Some(report), warning)
        }
        Restarted::Refused(why) => Ended::new(Status::Refused, None, Some(why)),
        Restarted::NeedsHuman(report, why) => Ended::new(Status::NeedsHuman, report, Some(why)),
        Restarted::Interrupted(why) => Ended::new(Status::Interrupted, None, Some(why)),
    };
    job.hide();
    ended
}
