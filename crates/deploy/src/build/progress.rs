//! The live row of the builds, here and on the hosts: Nix's own lines would push everything else off the
//! screen. A warning still shows at once, and a build that fails shows all that Nix said.

use std::sync::{Mutex, PoisonError};

use crate::child::Stderr;
use crate::nix_ui::store_name;
use crate::ui::errln;
use crate::ui::progress::{self, Step};

/// What one `nix build` has done so far.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Work {
    /// The host it builds on; none for this machine.
    host: Option<String>,
    building: usize,
    fetching: usize,
    /// What it started last.
    newest: String,
    /// How it ended, or what follows it.
    ended: Option<String>,
}

impl Work {
    fn note(&mut self, line: &str) {
        let line = line.trim_start();
        let counted = if line.starts_with("building '") {
            &mut self.building
        } else if line.starts_with("copying path '") {
            &mut self.fetching
        } else {
            return;
        };
        *counted += 1;
        if let Some(name) = line.split('\'').nth(1).and_then(store_name) {
            self.newest = name.to_string();
        }
    }

    fn place(&self) -> &str {
        self.host.as_deref().unwrap_or("this machine")
    }

    fn done_so_far(&self) -> String {
        if let Some(ended) = &self.ended {
            return ended.clone();
        }
        let counts: Vec<String> = [(self.building, "started"), (self.fetching, "fetched")]
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, what)| format!("{count} {what}"))
            .collect();
        if counts.is_empty() {
            "starting".to_string()
        } else {
            counts.join(", ")
        }
    }
}

fn row(works: &[Work]) -> String {
    match works {
        [only] => {
            let mut text = format!("building on {} · {}", only.place(), only.done_so_far());
            if !only.newest.is_empty() && only.ended.is_none() {
                text.push_str(&format!(" · {}", only.newest));
            }
            text
        }
        several => {
            let each = several
                .iter()
                .map(|work| format!("{}: {}", work.place(), work.done_so_far()));
            format!("building · {}", each.collect::<Vec<_>>().join(" · "))
        }
    }
}

/// The row, while builds run.
pub struct Builds {
    step: Step,
    works: Mutex<Vec<Work>>,
    /// With `-v` every line shows as well.
    all_lines: bool,
}

impl Builds {
    /// A row for `places`, where `None` is this machine; none where no row may be drawn.
    pub fn start(places: Vec<Option<String>>, all_lines: bool) -> Option<Builds> {
        if places.is_empty() || !progress::allowed() {
            return None;
        }
        let works: Vec<Work> = places
            .into_iter()
            .map(|host| Work {
                host,
                ..Work::default()
            })
            .collect();
        Some(Builds {
            step: Step::start(row(&works)),
            works: Mutex::new(works),
            all_lines,
        })
    }

    fn update(&self, host: Option<&str>, change: impl FnOnce(&mut Work)) {
        let mut works = self.works.lock().unwrap_or_else(PoisonError::into_inner);
        let known = works.iter().position(|work| work.host.as_deref() == host);
        // A host that refused the copy of a system built here builds it after all.
        let index = known.unwrap_or_else(|| {
            works.push(Work {
                host: host.map(str::to_string),
                ..Work::default()
            });
            works.len() - 1
        });
        change(&mut works[index]);
        self.step.say(row(&works));
    }

    pub fn ended(&self, host: Option<&str>, how: impl Into<String>) {
        self.update(host, |work| work.ended = Some(how.into()));
    }

    fn shows(&self, line: &str) -> bool {
        self.all_lines || line.trim_start().starts_with("warning:")
    }

    /// Runs a `nix build` whose lines go into the row.
    pub fn watch<T>(&self, host: Option<&str>, run: impl FnOnce(Stderr) -> T) -> T {
        run(Stderr::Lines(&|line| {
            if self.shows(line) {
                say(host, line);
            }
            self.update(host, |work| work.note(line));
        }))
    }

    /// Shows what a failed build said, except the lines that were shown.
    pub fn explain(&self, host: Option<&str>, stderr: &str) {
        for line in stderr.lines().filter(|line| !self.shows(line)) {
            say(host, line);
        }
    }
}

fn say(host: Option<&str>, line: &str) {
    match host {
        Some(host) => errln!("{host} | {line}"),
        None => errln!("{line}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_row_counts_what_nix_started() {
        let mut work = Work {
            host: Some("web-1".to_string()),
            ..Work::default()
        };
        assert_eq!(row(&[work.clone()]), "building on web-1 · starting");
        for line in [
            "these 2 derivations will be built:",
            "  /nix/store/hash-etc.drv",
            "copying path '/nix/store/hash-curl-8.1' from 'https://cache.example.net'...",
            "building '/nix/store/hash-unit-a.service.drv'...",
            "building '/nix/store/hash-etc.drv'...",
        ] {
            work.note(line);
        }
        assert_eq!(
            row(&[work.clone()]),
            "building on web-1 · 2 started, 1 fetched · etc"
        );
        let here = Work {
            ended: Some("done".to_string()),
            ..Work::default()
        };
        assert_eq!(
            row(&[here, work]),
            "building · this machine: done · web-1: 2 started, 1 fetched"
        );
    }
}
