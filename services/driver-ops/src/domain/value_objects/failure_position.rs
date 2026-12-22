//! Where and when a delivery failed. Dispatch pays a store's failed-attempt
//! fee only for a report with a position near the address.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use super::STALE_LOCATION_THRESHOLD_MINUTES;

/// How far ahead of the server a phone's clock may run.
const CLOCK_SKEW_MINUTES: i64 = 2;

/// A position that is finite and on the map, or nothing.
pub fn on_the_map(lat: Option<f64>, lng: Option<f64>) -> Option<(f64, f64)> {
    let (lat, lng) = lat.zip(lng)?;
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lng)).then_some((lat, lng))
}

/// The app's timestamp. An unreadable or future one is dropped, never refused.
pub fn device_time(raw: Option<&Value>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let at = DateTime::parse_from_rfc3339(raw?.as_str()?).ok()?.with_timezone(&Utc);
    (at <= now + Duration::minutes(CLOCK_SKEW_MINUTES)).then_some(at)
}

/// The driver's last fix, if it can stand for where they were at `failed_at`:
/// under five minutes old, and taken within five minutes of the failure.
pub fn usable_fix(
    fix: Option<(f64, f64, DateTime<Utc>)>,
    failed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> Option<(f64, f64)> {
    let (lat, lng, fixed_at) = fix?;
    let limit = Duration::minutes(STALE_LOCATION_THRESHOLD_MINUTES);
    let stale = now - fixed_at > limit;
    let elsewhen = failed_at.is_some_and(|at| (fixed_at - at).abs() > limit);
    (!stale && !elsewhen).then_some((lat, lng))
}
