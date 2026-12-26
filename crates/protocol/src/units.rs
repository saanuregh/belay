//! Names of the systemd units of one trial. A trial ID is the UTC start time, e.g.
//! `20261221T101500Z`.

/// Every pending trial has a timer whose name starts with this prefix. This is a contract between
/// engine versions: an engine finds a trial started by another version through it, so it never
/// changes.
pub const ROLLBACK_PREFIX: &str = "belay-rollback-";

/// Armed first; fires when the `beforeTrial` hooks, or then the activation, take too long.
pub fn rollback_activation_timer(id: &str) -> String {
    format!("{ROLLBACK_PREFIX}{id}-activation.timer")
}

/// Armed when activation ends; fires when nobody confirmed within `timeout`.
pub fn rollback_confirm_timer(id: &str) -> String {
    format!("{ROLLBACK_PREFIX}{id}-confirm.timer")
}

/// The rollback both timers start.
pub fn rollback_service(id: &str) -> String {
    format!("{ROLLBACK_PREFIX}{id}.service")
}

/// The worker that activates the new system and runs the checks.
pub fn trial_service(id: &str) -> String {
    format!("belay-trial-{id}.service")
}

/// The unit that confirms a trial.
pub fn confirm_service(id: &str) -> String {
    format!("belay-confirm-{id}.service")
}

/// A trial or run ID: the UTC time `unix_seconds` as `YYYYMMDDTHHMMSSZ`.
pub fn utc_stamp(unix_seconds: u64) -> String {
    let days = unix_seconds / 86_400;
    let seconds = unix_seconds % 86_400;
    // Days to a civil date (Howard Hinnant's algorithm), for dates from 1970 on.
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// Whether `unit` is a rollback timer of any trial, from any engine version.
pub fn is_rollback_timer(unit: &str) -> bool {
    unit.starts_with(ROLLBACK_PREFIX) && unit.ends_with(".timer")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "20261221T101500Z";

    #[test]
    fn names_of_one_trial() {
        assert_eq!(
            rollback_activation_timer(ID),
            "belay-rollback-20261221T101500Z-activation.timer"
        );
        assert_eq!(
            rollback_confirm_timer(ID),
            "belay-rollback-20261221T101500Z-confirm.timer"
        );
        assert_eq!(
            rollback_service(ID),
            "belay-rollback-20261221T101500Z.service"
        );
        assert_eq!(trial_service(ID), "belay-trial-20261221T101500Z.service");
        assert_eq!(
            confirm_service(ID),
            "belay-confirm-20261221T101500Z.service"
        );
    }

    #[test]
    fn trial_ids_are_utc_times() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(1_766_312_100), "20251221T101500Z");
        // 2028-02-29, a leap day, one second before midnight.
        assert_eq!(utc_stamp(1_835_481_599), "20280229T235959Z");
        assert_eq!(utc_stamp(1_835_481_600), "20280301T000000Z");
    }

    #[test]
    fn run_ids_are_utc_timestamps() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(951_782_400), "20000229T000000Z");
        assert_eq!(utc_stamp(1_797_848_100), "20261221T101500Z");
        assert_eq!(utc_stamp(4_102_444_799), "20991231T235959Z");
    }

    #[test]
    fn both_timers_are_found_by_the_cross_version_prefix() {
        assert!(is_rollback_timer(&rollback_activation_timer(ID)));
        assert!(is_rollback_timer(&rollback_confirm_timer(ID)));
        assert!(!is_rollback_timer(&rollback_service(ID)));
        assert!(!is_rollback_timer("belay-trial-x.timer"));
    }
}
