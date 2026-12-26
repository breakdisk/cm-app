//! The day a place is in, for days a customer chooses.

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveTime, TimeZone, Utc};

/// The offset of the day a place is in: the UAE +4, elsewhere +8.
pub fn offset_for(country_code: &str) -> FixedOffset {
    let hours = if country_code.trim().eq_ignore_ascii_case("AE") { 4 } else { 8 };
    FixedOffset::east_opt(hours * 3600).expect("a whole-hour offset under a day")
}

/// Midnight there, in UTC.
pub fn day_start(day: NaiveDate, country_code: &str) -> DateTime<Utc> {
    let offset = offset_for(country_code);
    offset.from_utc_datetime(&(day.and_time(NaiveTime::MIN) - offset)).with_timezone(&Utc)
}

/// The day whose midnight, there or in UTC, this instant is. For messages
/// where the country is no longer known; right for any offset up to 12 hours.
pub fn day_begun_at(start: DateTime<Utc>) -> NaiveDate {
    (start + chrono::Duration::hours(12)).date_naive()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_day_starts_at_its_own_midnight() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 26).unwrap();
        let utc = |d, h| Utc.with_ymd_and_hms(2026, 12, d, h, 0, 0).unwrap();
        assert_eq!(day_start(day, "AE"), utc(25, 20));
        assert_eq!(day_start(day, "ae "), utc(25, 20));
        assert_eq!(day_start(day, "PH"), utc(25, 16));
        for start in [day_start(day, "AE"), day_start(day, "PH"), utc(26, 0)] {
            assert_eq!(day_begun_at(start), day);
        }
    }
}
