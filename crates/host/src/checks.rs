//! Health checks: how a check unit is judged, and one round of judging from its sampled systemd
//! properties. Sampling (`systemctl show`, re-running a oneshot) happens in the binary.

use std::collections::BTreeMap;

use belay_protocol::{CheckReport, CheckStatus};

/// How a check unit is judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckKind {
    /// Must stay active, without restarts, for the whole stability window.
    LongRunning,
    /// A oneshot without `RemainAfterExit`: started again every round; a failed round only means
    /// "not yet".
    Rerun,
    /// The unit is not loaded (not found, masked, or invalid).
    Missing,
}

/// One check's verdict in one round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckState {
    Passed,
    Pending(String),
    Failed(String),
}

/// One check in one round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckSample {
    pub name: String,
    pub unit: String,
    pub kind: CheckKind,
    pub state: CheckState,
    /// `NRestarts`.
    pub n_restarts: u32,
    /// `ActiveEnterTimestampMonotonic`, in microseconds.
    pub active_enter_mono: u64,
}

/// The properties `systemctl show` must be asked for.
pub const PROPERTIES: &[&str] = &[
    "Type",
    "RemainAfterExit",
    "LoadState",
    "ActiveState",
    "SubState",
    "Result",
    "NRestarts",
    "ActiveEnterTimestampMonotonic",
];

/// `unit_type` is the service's `Type=` (empty for other unit kinds).
pub fn classify(unit_type: &str, remain_after_exit: bool, load_state: &str) -> CheckKind {
    if load_state != "loaded" {
        CheckKind::Missing
    } else if unit_type == "oneshot" && !remain_after_exit {
        CheckKind::Rerun
    } else {
        CheckKind::LongRunning
    }
}

/// How the check unit with these `systemctl show` properties is judged.
pub fn kind(properties: &BTreeMap<String, String>) -> CheckKind {
    classify(
        properties.get("Type").map_or("", String::as_str),
        properties.get("RemainAfterExit").map(String::as_str) == Some("yes"),
        properties.get("LoadState").map_or("", String::as_str),
    )
}

/// Parses `systemctl show` output (`Key=value` lines) into a map.
pub fn parse_show(output: &str) -> BTreeMap<String, String> {
    output
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// Judges one check from its unit's properties ([`PROPERTIES`]), sampled after a `Rerun` unit's
/// start finished. A property missing or malformed is an error naming the unit.
pub fn sample(
    name: &str,
    unit: &str,
    properties: &BTreeMap<String, String>,
) -> Result<CheckSample, String> {
    let get = |key: &str| {
        properties
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("{unit}: systemctl show did not report {key}"))
    };
    let number = |key: &str| {
        let value = get(key)?;
        value
            .parse::<u64>()
            .map_err(|error| format!("{unit}: {key}={value}: {error}"))
    };
    let load_state = get("LoadState")?;
    let kind = kind(properties);
    let (n_restarts, active_enter_mono) = if kind == CheckKind::Missing {
        (0, 0)
    } else {
        let restarts = match properties.get("NRestarts") {
            Some(value) => {
                let value = value
                    .parse::<u64>()
                    .map_err(|error| format!("{unit}: NRestarts={value}: {error}"))?;
                u32::try_from(value)
                    .map_err(|error| format!("{unit}: NRestarts={value}: {error}"))?
            }
            // Non-service units (.socket, .target, .mount, ...) have no NRestarts property.
            None => 0,
        };
        (restarts, number("ActiveEnterTimestampMonotonic")?)
    };
    let state = match kind {
        CheckKind::Missing => CheckState::Failed(format!("{unit} is {load_state}")),
        CheckKind::LongRunning => long_running_state(unit, get("ActiveState")?, get("SubState")?),
        CheckKind::Rerun => rerun_state(unit, get("ActiveState")?, get("Result")?),
    };
    Ok(CheckSample {
        name: name.to_string(),
        unit: unit.to_string(),
        kind,
        state,
        n_restarts,
        active_enter_mono,
    })
}

// `activating` covers a restart in progress (`auto-restart`) and a slow start, `reloading` a
// running service; both keep the stability window from starting instead of failing the trial.
fn long_running_state(unit: &str, active: &str, sub: &str) -> CheckState {
    match active {
        "active" => CheckState::Passed,
        "activating" | "reloading" | "refreshing" => {
            CheckState::Pending(format!("{unit} is {active} ({sub})"))
        }
        _ => CheckState::Failed(format!("{unit} is {active} ({sub})")),
    }
}

fn rerun_state(unit: &str, active: &str, result: &str) -> CheckState {
    match (active, result) {
        ("activating", _) => CheckState::Pending(format!("{unit} is still running")),
        (_, "success") => CheckState::Passed,
        _ => CheckState::Failed(format!("{unit} ended with {result}")),
    }
}

impl CheckSample {
    pub fn passed(&self) -> bool {
        self.state == CheckState::Passed
    }

    /// The check as reported. A rerun check that failed this round is `pending`, because only the
    /// timer ends a trial over it.
    pub fn report(&self) -> CheckReport {
        let (state, message) = match &self.state {
            CheckState::Passed => (CheckStatus::Passed, None),
            CheckState::Pending(message) => (CheckStatus::Pending, Some(message.clone())),
            CheckState::Failed(message) if self.kind == CheckKind::Rerun => {
                (CheckStatus::Pending, Some(message.clone()))
            }
            CheckState::Failed(message) => (CheckStatus::Failed, Some(message.clone())),
        };
        CheckReport {
            name: self.name.clone(),
            unit: self.unit.clone(),
            state,
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_by_type_and_load_state() {
        use CheckKind::*;
        assert_eq!(classify("simple", false, "loaded"), LongRunning);
        assert_eq!(classify("notify", false, "loaded"), LongRunning);
        assert_eq!(classify("oneshot", true, "loaded"), LongRunning);
        assert_eq!(classify("oneshot", false, "loaded"), Rerun);
        assert_eq!(classify("", false, "loaded"), LongRunning);
        for state in ["not-found", "masked", "error", "bad-setting"] {
            assert_eq!(classify("oneshot", false, state), Missing, "{state}");
        }
    }

    fn show(lines: &str) -> BTreeMap<String, String> {
        parse_show(lines)
    }

    const ACTIVE: &str = "Type=notify\nRemainAfterExit=no\nLoadState=loaded\nActiveState=active\nSubState=running\nResult=success\nNRestarts=2\nActiveEnterTimestampMonotonic=123456789\nStatusText=a=b\n";

    #[test]
    fn parse_show_keeps_equals_signs_in_values() {
        assert_eq!(show(ACTIVE)["StatusText"], "a=b");
    }

    #[test]
    fn an_active_long_running_unit_passes_with_its_counters() {
        let sample = sample("app", "app.service", &show(ACTIVE)).expect("sample");
        assert_eq!(
            sample,
            CheckSample {
                name: "app".into(),
                unit: "app.service".into(),
                kind: CheckKind::LongRunning,
                state: CheckState::Passed,
                n_restarts: 2,
                active_enter_mono: 123456789,
            }
        );
        assert_eq!(
            sample.report(),
            CheckReport {
                name: "app".into(),
                unit: "app.service".into(),
                state: CheckStatus::Passed,
                message: None
            }
        );
    }

    #[test]
    fn long_running_states() {
        let state = |active: &str, sub: &str| {
            let text = ACTIVE
                .replace("ActiveState=active", &format!("ActiveState={active}"))
                .replace("SubState=running", &format!("SubState={sub}"));
            sample("app", "app.service", &show(&text)).unwrap().state
        };
        assert_eq!(
            state("activating", "auto-restart"),
            CheckState::Pending("app.service is activating (auto-restart)".into())
        );
        assert_eq!(
            state("failed", "failed"),
            CheckState::Failed("app.service is failed (failed)".into())
        );
        assert!(matches!(state("inactive", "dead"), CheckState::Failed(_)));
        assert!(matches!(
            state("deactivating", "stop-sigterm"),
            CheckState::Failed(_)
        ));
    }

    #[test]
    fn rerun_results() {
        let oneshot = |active: &str, result: &str| {
            let text = format!(
                "Type=oneshot\nRemainAfterExit=no\nLoadState=loaded\nActiveState={active}\nSubState=dead\nResult={result}\nNRestarts=0\nActiveEnterTimestampMonotonic=0\n"
            );
            sample("router", "router-health.service", &show(&text)).unwrap()
        };
        let passed = oneshot("inactive", "success");
        assert_eq!(passed.kind, CheckKind::Rerun);
        assert_eq!(passed.state, CheckState::Passed);
        let failed = oneshot("failed", "exit-code");
        assert_eq!(
            failed.state,
            CheckState::Failed("router-health.service ended with exit-code".into())
        );
        assert_eq!(failed.report().state, CheckStatus::Pending);
        assert!(matches!(
            oneshot("activating", "success").state,
            CheckState::Pending(_)
        ));
    }

    #[test]
    fn a_missing_unit_fails_without_counters() {
        let sample = sample(
            "gone",
            "gone.service",
            &show("LoadState=not-found\nActiveState=inactive\n"),
        )
        .unwrap();
        assert_eq!(sample.kind, CheckKind::Missing);
        assert_eq!(
            sample.state,
            CheckState::Failed("gone.service is not-found".into())
        );
    }

    #[test]
    fn non_service_units_without_n_restarts_pass() {
        let target = "LoadState=loaded\nActiveState=active\nSubState=active\nActiveEnterTimestampMonotonic=32584565\n";
        let sampled = sample("net", "network-online.target", &show(target)).expect("sample");
        assert_eq!(sampled.kind, CheckKind::LongRunning);
        assert_eq!(sampled.state, CheckState::Passed);
        assert_eq!(sampled.n_restarts, 0);
        assert_eq!(sampled.active_enter_mono, 32584565);
    }

    #[test]
    fn missing_or_malformed_properties_are_errors() {
        assert_eq!(
            sample("app", "app.service", &show("Type=simple\n")).unwrap_err(),
            "app.service: systemctl show did not report LoadState"
        );
        let bad = ACTIVE.replace("NRestarts=2", "NRestarts=many");
        assert!(
            sample("app", "app.service", &show(&bad))
                .unwrap_err()
                .starts_with("app.service: NRestarts=many: ")
        );
    }
}
