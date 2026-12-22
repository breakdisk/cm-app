//! Where and when a delivery failed. Dispatch pays a store's failed-attempt
//! fee only for a report with a position near the address.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use super::STALE_LOCATION_THRESHOLD_MINUTES;

/// How far ahead of the server a phone's clock may run.
const CLOCK_SKEW_MINUTES: i64 = 2;
/// How old a report may be for a task with no assignment or start time.
const MAX_REPORT_AGE_DAYS: i64 = 7;
/// Further than this from the driver's own trail, a sent position is not believed.
const MAX_TRAIL_DISTANCE_KM: f64 = 1.0;

/// A position that is finite and on the map, or nothing.
pub fn on_the_map(lat: Option<f64>, lng: Option<f64>) -> Option<(f64, f64)> {
    let (lat, lng) = lat.zip(lng)?;
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lng)).then_some((lat, lng))
}

/// The time the app claims. An unreadable or future one is dropped, never refused.
pub fn device_time(raw: Option<&Value>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let at = DateTime::parse_from_rfc3339(raw?.as_str()?).ok()?.with_timezone(&Utc);
    (at <= now + Duration::minutes(CLOCK_SKEW_MINUTES)).then_some(at)
}

/// The claimed time, unless it is from before the task could have been under
/// way. `begun_at` is the task's assignment or start, whichever is earlier.
pub fn not_before(
    claimed: DateTime<Utc>,
    begun_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let floor = begun_at.map_or_else(
        || now - Duration::days(MAX_REPORT_AGE_DAYS),
        |at| at - Duration::minutes(CLOCK_SKEW_MINUTES),
    );
    (claimed >= floor).then_some(claimed)
}

/// How far apart in time a fix may be from the failure and still speak to it.
pub fn fix_window() -> Duration {
    Duration::minutes(STALE_LOCATION_THRESHOLD_MINUTES)
}

/// Whether a fix from the time of the failure rules out the position sent.
pub fn contradicts(sent: (f64, f64), fix: (f64, f64)) -> bool {
    let at = |(lat, lng)| logisticos_types::Coordinates { lat, lng };
    at(sent).distance_km(&at(fix)) > MAX_TRAIL_DISTANCE_KM
}

/// The driver's last fix, if it can stand for where they were at `failed_at`:
/// under five minutes old, and taken within five minutes of the failure.
pub fn usable_fix(
    fix: Option<(f64, f64, DateTime<Utc>)>,
    failed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<(f64, f64)> {
    let (lat, lng, fixed_at) = fix?;
    let stale = now - fixed_at > fix_window();
    let ahead = fixed_at > now + Duration::minutes(CLOCK_SKEW_MINUTES);
    let elsewhen = (fixed_at - failed_at.unwrap_or(now)).abs() > fix_window();
    (!stale && !ahead && !elsewhen).then_some((lat, lng))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).single().unwrap_or_default()
    }

    fn secs(s: i64) -> DateTime<Utc> {
        now() + Duration::seconds(s)
    }

    #[test]
    fn a_claimed_time_may_run_two_minutes_ahead() {
        let raw = |s| json!(secs(s).to_rfc3339());
        assert_eq!(device_time(Some(&raw(120)), now()), Some(secs(120)));
        assert_eq!(device_time(Some(&raw(121)), now()), None);
    }

    #[test]
    fn a_report_is_no_older_than_its_task() {
        let begun = Some(secs(-3600));
        assert!(not_before(secs(-3720), begun, now()).is_some());
        assert!(not_before(secs(-3721), begun, now()).is_none());
        let week = 7 * 24 * 3600;
        assert!(not_before(secs(-week), None, now()).is_some());
        assert!(not_before(secs(-week - 1), None, now()).is_none());
    }

    #[test]
    fn a_fix_is_recent_not_ahead_and_near_the_failure() {
        let used = |fixed: i64, failed: Option<i64>| {
            usable_fix(Some((1.0, 2.0, secs(fixed))), failed.map(secs), now()).is_some()
        };
        assert!(used(-300, None));
        assert!(!used(-301, None));
        assert!(used(120, None));
        assert!(!used(121, None));
        assert!(used(0, Some(-300)));
        assert!(!used(0, Some(-301)));
    }

    #[test]
    fn a_kilometre_from_the_trail_is_the_limit() {
        // One degree of latitude is 111.19 km.
        let north = |km: f64| (14.0 + km / 111.195, 121.0);
        assert!(!contradicts((14.0, 121.0), north(0.99)));
        assert!(contradicts((14.0, 121.0), north(1.01)));
    }
}
