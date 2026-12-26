//! Runs `systemctl`, `systemd-run`, `journalctl` and other programs, and reads the clock and the
//! boot ID. The programs come from the wrapper's PATH (the system's systemd and Nix).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use belay_host::Error;
use belay_host::checks::parse_show;
use belay_host::restart::UnitLiveness;
use belay_host::units::is_login_session;

/// A finished command: its status code (`None` when a signal killed it) and output.
pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// stdout and stderr together, trimmed, for a report.
    pub fn output(&self) -> String {
        let mut text = self.stdout.trim().to_string();
        if !self.stderr.trim().is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(self.stderr.trim());
        }
        text
    }
}

fn describe<S: AsRef<str>>(program: &str, args: &[S]) -> String {
    std::iter::once(program)
        .chain(args.iter().map(AsRef::as_ref))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs a program with its output captured; only a failure to start it is an error.
pub fn capture(command: &mut Command) -> Result<Ran, Error> {
    let program = command.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let output: Output =
        command
            .stdin(Stdio::null())
            .output()
            .map_err(|source| Error::Command {
                command: describe(&program, &args),
                message: format!("cannot run: {source}"),
            })?;
    Ok(Ran {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Runs a program and fails unless it exits 0; the error carries its output.
pub fn run<S: AsRef<str>>(program: &str, args: &[S]) -> Result<Ran, Error> {
    let ran = capture(Command::new(program).args(args.iter().map(AsRef::as_ref)))?;
    if ran.success() {
        Ok(ran)
    } else {
        Err(exited(describe(program, args), &ran))
    }
}

/// The error of a command that ran and failed, with its output.
pub fn exited(command: String, ran: &Ran) -> Error {
    Error::Command {
        command,
        message: format!("exited with {}: {}", status_text(ran.code), ran.output()),
    }
}

pub fn status_text(code: Option<i32>) -> String {
    code.map_or_else(|| "a signal".to_string(), |code| format!("status {code}"))
}

pub fn systemctl(args: &[&str]) -> Result<Ran, Error> {
    run("systemctl", args)
}

/// `systemctl show` of the given properties.
pub fn show(unit: &str, properties: &[&str]) -> Result<BTreeMap<String, String>, Error> {
    let property = format!("--property={}", properties.join(","));
    let ran = systemctl(&["show", &property, "--", unit])?;
    Ok(parse_show(&ran.stdout))
}

pub fn active_state(unit: &str) -> Result<String, Error> {
    Ok(show(unit, &["ActiveState"])?
        .remove("ActiveState")
        .unwrap_or_default())
}

/// Units in the failed state, by name, without login sessions.
pub fn failed_units() -> Result<Vec<String>, Error> {
    let ran = systemctl(&[
        "list-units",
        "--state=failed",
        "--plain",
        "--no-legend",
        "--full",
    ])?;
    Ok(ran
        .stdout
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|unit| !is_login_session(unit))
        .map(String::from)
        .collect())
}

/// Starts a unit and waits for its job, for up to `limit`; the unit runs on after that. Returns
/// whether the job ended in time; how it ended is for the unit's properties to say.
pub fn start_and_wait(unit: &str, limit: Option<Duration>) -> Result<bool, Error> {
    let failed = |source: std::io::Error| Error::Command {
        command: format!("systemctl start {unit}"),
        message: format!("cannot run: {source}"),
    };
    let since = Instant::now();
    let mut client = Command::new("systemctl")
        .args(["start", "--", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(failed)?;
    while client.try_wait().map_err(failed)?.is_none() {
        if limit.is_some_and(|limit| since.elapsed() >= limit) {
            client.kill().map_err(failed)?;
            client.wait().map_err(failed)?;
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(true)
}

/// What makes a trial pending, from any engine version: an active `belay-rollback-*.timer`, or a
/// job on any `belay-*` unit (a worker, rollback, confirm or hook still running). A check's own
/// job is not one: a trial has its worker's too, and a round of `belay-host check` decides
/// nothing.
pub fn pending() -> Result<Vec<String>, Error> {
    let timers = systemctl(&[
        "list-units",
        "--state=active",
        "--plain",
        "--no-legend",
        "--full",
        &format!("{}*.timer", belay_protocol::units::ROLLBACK_PREFIX),
    ])?;
    let jobs = systemctl(&["list-jobs", "--plain", "--no-legend", "--full", "belay-*"])?;
    Ok(timers
        .stdout
        .lines()
        .chain(jobs.stdout.lines().filter(|line| !is_check_job(line)))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect())
}

/// Whether a `list-jobs` line (`JOB UNIT TYPE STATE`) is about a generated check unit.
fn is_check_job(line: &str) -> bool {
    line.split_whitespace()
        .nth(1)
        .is_some_and(|unit| unit.starts_with("belay-check-"))
}

/// Whether a unit runs now with a live process; when systemd does not answer, `Running`, so a
/// held-back unit is listed rather than missed.
pub fn liveness(unit: &str) -> UnitLiveness {
    match show(unit, &["SubState"]) {
        Ok(properties) if properties.get("SubState").map(String::as_str) != Some("running") => {
            UnitLiveness::NotRunning
        }
        _ => UnitLiveness::Running,
    }
}

/// Seconds until an active timer fires.
pub fn seconds_left(timer: &str) -> Option<u64> {
    let properties = show(timer, &["ActiveState", "NextElapseUSecMonotonic"]).ok()?;
    if properties.get("ActiveState").map(String::as_str) != Some("active") {
        return None;
    }
    let next = parse_timespan_usec(properties.get("NextElapseUSecMonotonic")?)?;
    let now = u64::try_from(monotonic_now().as_micros()).ok()?;
    Some(next.saturating_sub(now).div_ceil(1_000_000))
}

/// `systemctl show` prints monotonic times as a timespan, e.g. `1w 2d 3h 4min 5.500s`.
fn parse_timespan_usec(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(usec) = text.parse() {
        return Some(usec);
    }
    let mut total = 0f64;
    let mut parts = 0usize;
    for part in text.split_whitespace() {
        let split = part.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let (number, unit) = part.split_at(split);
        let number: f64 = number.parse().ok()?;
        if !number.is_finite() || number < 0.0 {
            return None;
        }
        // Exact systemd `format_timespan` constants (USEC_PER_YEAR, USEC_PER_MONTH, ...).
        let factor = match unit {
            "y" => 31_557_600e6,
            "month" => 2_629_800e6,
            "w" => 604_800e6,
            "d" => 86_400e6,
            "h" => 3_600e6,
            "min" => 60e6,
            "s" => 1e6,
            "ms" => 1e3,
            "us" | "μs" => 1.0,
            _ => return None,
        };
        total += number * factor;
        parts += 1;
    }
    (parts > 0 && total.is_finite() && total >= 0.0).then_some(total as u64)
}

/// CLOCK_MONOTONIC, the clock of systemd's `…Monotonic` timestamps.
pub fn monotonic_now() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid timespec for clock_gettime to fill.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    Duration::new(
        u64::try_from(now.tv_sec).unwrap_or(0),
        u32::try_from(now.tv_nsec).unwrap_or(0),
    )
}

/// Seconds since the Unix epoch.
pub fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

pub fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

pub fn boot_id() -> Result<String, Error> {
    let path = Path::new("/proc/sys/kernel/random/boot_id");
    Ok(fs::read_to_string(path)
        .map_err(Error::io("read", path))?
        .trim()
        .to_string())
}

/// Starts a unit's start job without waiting for it.
pub fn start_no_block(unit: &str) -> Result<(), Error> {
    systemctl(&["start", "--no-block", "--", unit]).map(drop)
}

/// `systemctl`'s status when a unit is not loaded.
const NOT_LOADED: i32 = 5;

/// Stops units, in order; a unit that is not loaded is already stopped. One call for each, because
/// systemd 262 stops all units of a call or, when one is not loaded, none.
pub fn stop(units: &[&str]) -> Result<(), Error> {
    let mut stopped = Ok(());
    for unit in units {
        let args = ["stop", "--", unit];
        let ran = capture(Command::new("systemctl").args(args))?;
        if !ran.success() && ran.code != Some(NOT_LOADED) {
            stopped = stopped.and(Err(exited(describe("systemctl", &args), &ran)));
        }
    }
    stopped
}

/// The journal's current position, so output written after it can be read back.
pub fn journal_cursor() -> Option<String> {
    let ran =
        capture(Command::new("journalctl").args(["--quiet", "--lines=0", "--show-cursor"])).ok()?;
    ran.stdout
        .lines()
        .find_map(|line| line.strip_prefix("-- cursor: "))
        .map(String::from)
}

/// What a unit logged after `cursor`, the last lines only.
pub fn journal_since(unit: &str, cursor: &str) -> String {
    let _ = capture(Command::new("journalctl").arg("--sync"));
    let ran = capture(Command::new("journalctl").args([
        "--quiet",
        "--output=cat",
        "--no-pager",
        &format!("--after-cursor={cursor}"),
        &format!("_SYSTEMD_UNIT={unit}"),
    ]));
    match ran {
        Ok(ran) => {
            let lines: Vec<&str> = ran.stdout.lines().collect();
            lines[lines.len().saturating_sub(20)..].join("\n")
        }
        Err(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timespans_from_systemctl_show() {
        assert_eq!(parse_timespan_usec("1234"), Some(1234));
        assert_eq!(parse_timespan_usec("1min 2.5s"), Some(62_500_000));
        assert_eq!(parse_timespan_usec("1h 1ms"), Some(3_600_001_000));
        assert_eq!(parse_timespan_usec("500μs"), Some(500));
        assert_eq!(
            parse_timespan_usec("2w 1d 5s"),
            Some((2 * 604_800 + 86_400 + 5) * 1_000_000)
        );
        assert_eq!(
            parse_timespan_usec("1y 1month"),
            Some((31_557_600 + 2_629_800) * 1_000_000)
        );
        assert_eq!(parse_timespan_usec(""), None);
        assert_eq!(parse_timespan_usec("   "), None);
        assert_eq!(parse_timespan_usec("-5s"), None);
        assert_eq!(parse_timespan_usec("infinity"), None);
        assert_eq!(parse_timespan_usec("soon"), None);
    }
}
