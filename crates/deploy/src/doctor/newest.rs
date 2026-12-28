//! Whether this belay is the one that the flake locks, and that one the newest of its source.

use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::checks::{Advice, Check, Finding, Level};
use crate::child::{self, Limits, Stderr};
use crate::inventory::nix_string;
use crate::source::LockedInput;

/// The source of this belay (`source-id.nix`); none when it was not built by `nix/package.nix`.
pub const INSTALLED: Option<&str> = option_env!("BELAY_SOURCE");

const LOOK_UP: Duration = Duration::from_secs(30);

/// What is known about this belay and the flake's.
#[derive(Debug)]
pub struct Known<'a> {
    pub installed: Option<&'a str>,
    /// The source of the command that the flake installs.
    pub locked: Option<&'a str>,
    pub newest: Newest,
}

/// What is known about the source of the flake's belay. The times are those of commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Newest {
    /// No flake input named `belay` with a source of its own.
    NoInput,
    /// The input names one commit.
    Pinned {
        locked: i64,
    },
    NotFound(String),
    Found {
        locked: i64,
        newest: i64,
    },
}

/// What to run about it.
#[derive(Debug)]
pub struct Remedies {
    /// Locks the newest belay.
    pub update: Vec<Advice>,
    /// Installs the locked one, on a machine that belay switches.
    pub switch: Option<String>,
}

/// How dates are written.
#[derive(Debug, Clone)]
pub struct Calendar {
    pub now: Timestamp,
    pub zone: TimeZone,
}

impl Calendar {
    pub fn here() -> Calendar {
        Calendar {
            now: Timestamp::now(),
            zone: TimeZone::system(),
        }
    }

    /// `26 Dec`, with the year when it is not this one, and with the time to tell it from `other`.
    fn date(&self, made: i64, other: Option<i64>) -> String {
        let at = |seconds: i64| {
            let time = Timestamp::from_second(seconds).ok()?;
            Some(time.to_zoned_datetime(self.zone.clone()))
        };
        let Some(day) = at(made) else {
            return "an unknown day".to_string();
        };
        let mut format = "%-d %b".to_string();
        if day.year() != self.now.to_zoned_datetime(self.zone.clone()).year() {
            format.push_str(" %Y");
        }
        if other
            .and_then(at)
            .is_some_and(|other| other.date() == day.date())
        {
            format.push_str(" %H:%M");
        }
        day.strftime(&format).to_string()
    }
}

pub fn compare(known: &Known, remedies: Remedies, calendar: &Calendar) -> Finding {
    let same = known
        .installed
        .zip(known.locked)
        .map(|(installed, locked)| installed == locked);
    let switch = |label| {
        let switch = remedies
            .switch
            .map(|command| Advice::command(label, command));
        switch.into_iter()
    };
    // What there is to say when both belays are the same, and its level.
    let (level, age) = match &known.newest {
        Newest::Found { locked, newest } if locked < newest => {
            let from = calendar.date(*locked, Some(*newest));
            let to = calendar.date(*newest, Some(*locked));
            let mut advice = remedies.update;
            advice.extend(switch("then"));
            let text = match same {
                Some(true) => {
                    format!("is from {from}, the one your flake locks; the newest is from {to}")
                }
                Some(false) => format!(
                    "is not the one your flake locks, which is from {from}; the newest is from {to}"
                ),
                None => {
                    format!(
                        "may be old: your flake locks the one from {from}; the newest is from {to}"
                    )
                }
            };
            return finding(Level::Warning, text, advice);
        }
        Newest::Found { newest, .. } => (
            Level::Fine,
            format!("the newest is from {}", calendar.date(*newest, None)),
        ),
        Newest::Pinned { locked } => (
            Level::Unknown,
            format!(
                "your flake pins belay to a commit from {}, so a newer one was not looked up",
                calendar.date(*locked, None)
            ),
        ),
        Newest::NotFound(why) => (
            Level::Unknown,
            format!("could not look up the newest one: {why}"),
        ),
        Newest::NoInput => (
            Level::Fine,
            "a newer one was not looked up, without a flake input `belay` that names its source"
                .to_string(),
        ),
    };
    if same == Some(false) {
        let mut text = "is not the one your flake locks".to_string();
        if level == Level::Unknown {
            text.push_str(&format!("; {age}"));
        }
        return finding(Level::Warning, text, switch("fix").collect());
    }
    if level == Level::Unknown {
        return finding(level, age, Vec::new());
    }
    let compared = match (known.installed, known.locked) {
        (Some(_), Some(_)) => "the one your flake locks",
        (None, _) => "not built by Nix, so not compared with the one your flake locks",
        (_, None) => "not compared, because the flake does not say which belay it installs",
    };
    finding(level, format!("{compared}; {age}"), Vec::new())
}

fn finding(level: Level, text: String, advice: Vec<Advice>) -> Finding {
    Finding {
        check: Check::Newest,
        level,
        text,
        advice,
    }
}

/// Looks up the newest commit of the input's source, unless the input names one commit. Asks nothing on the terminal, where the hosts'
/// logins may ask at the same time.
/// Ends once `stop` is set.
pub fn look_up(input: &LockedInput, stop: &AtomicBool) -> Newest {
    let locked = input.made;
    if input.original.get("rev").is_some() {
        return Newest::Pinned { locked };
    }
    match newest_commit(&input.original, stop) {
        Ok(newest) => Newest::Found { locked, newest },
        Err(why) => Newest::NotFound(why),
    }
}

fn newest_commit(original: &serde_json::Value, stop: &AtomicBool) -> Result<i64, String> {
    let expression = format!(
        "(builtins.fetchTree (removeAttrs (builtins.fromJSON {}) [ \"dir\" ])).lastModified",
        nix_string(&original.to_string())
    );
    let mut command = Command::new("nix");
    command
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["eval", "--json", "--impure", "--refresh"])
        .args(["--option", "download-attempts", "1"])
        .args(["--expr", &expression])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("SSH_ASKPASS_REQUIRE", "never");
    // Without a terminal, ssh cannot ask on it.
    // SAFETY: only `setsid`, which is async-signal-safe, runs between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let limits = Limits {
        until: Some(Instant::now() + LOOK_UP),
        stop: Some(stop),
        ..Limits::default()
    };
    let output = child::capture_within(command, "nix eval", None, Stderr::Capture, limits)
        .map_err(|error| error.to_string())?;
    if !output.success() {
        return Err(reason(&output.stderr).unwrap_or_else(|| output.status()));
    }
    let made = output.stdout.trim();
    made.parse()
        .map_err(|error| format!("`nix eval` printed `{made}`: {error}"))
}

/// Nix's last error, which is the cause of those before it. What a server answered may follow it.
fn reason(stderr: &str) -> Option<String> {
    let lines = || stderr.lines().map(str::trim);
    let cause = lines()
        .filter_map(|line| line.strip_prefix("error: "))
        .next_back();
    cause
        .or_else(|| lines().rfind(|line| !line.is_empty()))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEC_26: i64 = 1_798_280_220; // 10:17 UTC

    fn calendar() -> Calendar {
        Calendar {
            now: Timestamp::from_second(DEC_26 + 3 * 86_400).unwrap(),
            zone: TimeZone::UTC,
        }
    }

    fn said(installed: Option<&str>, newest: Newest) -> (Level, String) {
        let known = Known {
            installed,
            locked: Some("a"),
            newest,
        };
        let remedies = Remedies {
            update: vec![Advice::command("fix", "UPDATE".into())],
            switch: Some("SWITCH".into()),
        };
        let finding = compare(&known, remedies, &calendar());
        let advice = finding
            .advice
            .iter()
            .map(|advice| format!(" | {}", advice.plain()));
        (finding.level, finding.text + &advice.collect::<String>())
    }

    #[test]
    fn says_which_belay_is_behind_and_how_to_get_the_newest() {
        use Level::{Fine, Unknown, Warning};
        const LATER: i64 = DEC_26 + 2 * 86_400;
        let found = |locked, newest| Newest::Found { locked, newest };
        let failed = || Newest::NotFound("offline".to_string());
        for (installed, newest, level, text) in [
            (
                Some("a"),
                found(DEC_26, LATER),
                Warning,
                "is from 26 Dec, the one your flake locks; the newest is from 28 Dec | fix: UPDATE | then: SWITCH",
            ),
            (
                Some("b"),
                found(DEC_26, LATER),
                Warning,
                "is not the one your flake locks, which is from 26 Dec; the newest is from 28 Dec | fix: UPDATE | then: SWITCH",
            ),
            (
                None,
                found(DEC_26, LATER),
                Warning,
                "may be old: your flake locks the one from 26 Dec; the newest is from 28 Dec | fix: UPDATE | then: SWITCH",
            ),
            (
                Some("b"),
                found(DEC_26, DEC_26),
                Warning,
                "is not the one your flake locks | fix: SWITCH",
            ),
            (
                Some("b"),
                failed(),
                Warning,
                "is not the one your flake locks; could not look up the newest one: offline | fix: SWITCH",
            ),
            (
                Some("a"),
                failed(),
                Unknown,
                "could not look up the newest one: offline",
            ),
            (
                Some("a"),
                Newest::Pinned { locked: DEC_26 },
                Unknown,
                "your flake pins belay to a commit from 26 Dec, so a newer one was not looked up",
            ),
            (
                Some("a"),
                found(DEC_26, DEC_26),
                Fine,
                "the one your flake locks; the newest is from 26 Dec",
            ),
            // A lock ahead of the source's branch, such as one of another branch.
            (
                Some("a"),
                found(LATER, DEC_26),
                Fine,
                "the one your flake locks; the newest is from 26 Dec",
            ),
            (
                Some("a"),
                Newest::NoInput,
                Fine,
                "the one your flake locks; a newer one was not looked up, without a flake input `belay` that names its source",
            ),
        ] {
            assert_eq!(said(installed, newest), (level, text.to_string()));
        }
    }

    #[test]
    fn a_pinned_input_is_not_looked_up() {
        let input = LockedInput {
            made: DEC_26,
            original: serde_json::json!({"type": "github", "owner": "o", "repo": "r", "rev": "a"}),
        };
        let found = look_up(&input, &AtomicBool::new(false));
        assert_eq!(found, Newest::Pinned { locked: DEC_26 });
    }

    #[test]
    fn the_reason_is_nixs_last_error_and_not_the_servers_answer() {
        let stderr = "error:\n  … while fetching\n  error: unable to download 'x': HTTP error 404\n\n  \
                      response body:\n  {\n    \"message\": \"Not Found\"\n  }\n";
        assert_eq!(
            reason(stderr).unwrap(),
            "unable to download 'x': HTTP error 404"
        );
        assert_eq!(reason("killed\n").unwrap(), "killed");
        assert_eq!(reason(""), None);
    }

    #[test]
    fn dates_say_only_what_tells_them_apart() {
        let date = |made, other| calendar().date(made, other);
        assert_eq!(date(DEC_26, None), "26 Dec");
        assert_eq!(date(DEC_26, Some(DEC_26 + 3600)), "26 Dec 10:17");
        assert_eq!(date(DEC_26 - 365 * 86_400, None), "26 Dec 2025");
    }
}
