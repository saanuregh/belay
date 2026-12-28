//! `belay restart`: a protected restart of each selected host that owes one, one host at a time.

use std::time::Instant;

use belay_protocol::{Report, exit};
use serde_json::json;

use super::{contact, selected};
use crate::cli::{Global, RestartOptions};
use crate::drive::words;
use crate::engine;
use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::{self, Host, Selection};
use crate::left::{self, Standing};
use crate::report::ending::Ending;
use crate::report::next::Typed;
use crate::restart::{self, Restarted};
use crate::root;
use crate::settle;
use crate::setup::OnDemand;
use crate::terminal;
use crate::ui::progress::{self, HostJob};
use crate::ui::{self, Palette};
use crate::ui::{errln, notice};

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
        let state = self
            .report
            .as_ref()
            .map(|report| format!("; {}", words::state(report)))
            .unwrap_or_default();
        let look = Typed::now().status(&[host]);
        let (mark, text) = match self.status {
            Status::NotNeeded => (palette.check_mark(), "no restart needed".to_string()),
            Status::Done => {
                let note = if message.is_empty() {
                    String::new()
                } else {
                    format!("; {message}")
                };
                (palette.check_mark(), format!("restarted{state}{note}"))
            }
            Status::Refused => (palette.warn_mark(), format!("restart needed; {message}")),
            Status::Unavailable => (palette.warn_mark(), format!("refused; {message}")),
            Status::NeedsHuman => (
                palette.cross_mark(),
                format!("needs a human; {message}{state}; look: {look}"),
            ),
            Status::Interrupted => (
                palette.warn_mark(),
                format!("interrupted; {message}; look: {look}"),
            ),
            Status::Skipped => (palette.idle_mark(), format!("skipped; {message}")),
        };
        ui::host_line(palette, &mark, host, &text)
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
        terminal::pick_hosts(&all, "Restart which hosts?")?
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
        let ending = match ended.status {
            // The host is still to come back.
            Status::Interrupted => continue,
            Status::NeedsHuman => Ending::NeedsHuman,
            _ => Ending::Switched,
        };
        left::set(&host.name, Standing::Decided(ending));
        left::reported(&host.name);
    }
    Ok([exit::NEEDS_HUMAN, exit::INTERRUPTED, exit::REFUSED]
        .into_iter()
        .find(|code| codes.contains(code))
        .unwrap_or(exit::OK))
}

fn restart_one(global: &Global, on_demand: &OnDemand, host: &Host) -> Ended {
    let name = &host.name;
    let reached = contact(host, None).and_then(|contacted| {
        let (session, _) = root::session(global, on_demand, false, &[(name, &contacted.found)], 1)?;
        Ok((session, contacted.report, contacted.asks))
    });
    let (session, report, asks) = match reached {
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
    let palette = progress::marks();
    if palette.styled {
        let mark = palette.warn_mark();
        let block = restart::block(palette, &mark, name, "needs a restart", &report);
        errln!("{block}");
    } else {
        notice!(
            Info,
            Some(name),
            "restart needed: {}",
            restart::summary(owed)
        );
        if let Some(why) = restart::unprotected(report.boot.as_ref()) {
            notice!(Warning, Some(name), "warning: {why}");
        }
    }
    let job = HostJob::alone(name, "restarting", !asks);
    let ended = match restart::restart(&session, host, engine::CURRENT, &report, &job) {
        Restarted::Done(report) => {
            // It is back, and the checks that are waited for now do not decide.
            left::set(name, Standing::Decided(Ending::Switched));
            left::reported(name);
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
