//! Rules of a box order: packing delivered first, boxes sent later. No I/O.

use chrono::{DateTime, Days, FixedOffset, NaiveDate, Utc};
use logisticos_errors::AppError;
use uuid::Uuid;

use super::customer_price::PriceRow;

pub const PACKING_SERVICE: &str = "packing_delivery";
pub const MAX_BOXES: u32 = 20;
pub const MAX_EXTRA_QTY: u32 = 50;
const PRICE_HOLD_DAYS: u64 = 30;
const VISIT_AHEAD_DAYS: u64 = 60;
pub const CREDIT_LABEL: &str = "Packing already paid";
pub const REFUND_LABEL: &str = "Packing refund";

/// Refusals the HTTP layer answers with their own code. They travel as
/// `Conflict("CODE: message")`, as `PRICE_CHANGED` does.
pub const BOX_ALREADY_SENT: &str = "BOX_ALREADY_SENT";
pub const NOT_READY: &str = "NOT_READY";
pub const NOT_REPRICEABLE: &str = "NOT_REPRICEABLE";
pub const BAD_VISIT_DAY: &str = "BAD_VISIT_DAY";

pub fn coded(code: &str, message: &str) -> AppError {
    AppError::Conflict(format!("{code}: {message}"))
}

/// The code and message of a [`coded`] refusal.
pub fn refusal_of(error: &AppError) -> Option<(&'static str, &str)> {
    let AppError::Conflict(m) = error else { return None };
    [BOX_ALREADY_SENT, NOT_READY, NOT_REPRICEABLE, BAD_VISIT_DAY]
        .into_iter()
        .find_map(|code| Some((code, m.strip_prefix(code)?.strip_prefix(": ")?)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderState {
    PackingOrdered,
    WithCustomer,
    Shipped,
    PackingFailed,
    Cancelled,
    Closed,
}

impl OrderState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PackingOrdered => "packing_ordered",
            Self::WithCustomer => "with_customer",
            Self::Shipped => "shipped",
            Self::PackingFailed => "packing_failed",
            Self::Cancelled => "cancelled",
            Self::Closed => "closed",
        }
    }
}

/// What an order's state is read from. Never stored.
#[derive(Debug, Clone, Copy)]
pub struct StateSigns<'a> {
    pub cancelled: bool,
    pub closed: bool,
    pub open_boxes: usize,
    pub has_packing: bool,
    /// The packing shipment's status, once there is one.
    pub packing_status: Option<&'a str>,
}

/// The same rule is in SQL for listing (`infrastructure::db::box_orders`).
pub fn derive_state(s: StateSigns) -> OrderState {
    if s.cancelled {
        OrderState::Cancelled
    } else if s.closed {
        OrderState::Closed
    } else if s.open_boxes == 0 {
        OrderState::Shipped
    } else if !s.has_packing {
        OrderState::WithCustomer
    } else {
        match s.packing_status {
            Some("delivered") => OrderState::WithCustomer,
            Some("failed" | "returned") => OrderState::PackingFailed,
            Some("cancelled") => OrderState::Cancelled,
            _ => OrderState::PackingOrdered,
        }
    }
}

/// What was paid for packing, shared over the boxes; the odd cents go on the first.
pub fn split_credit(paid_cents: i64, boxes: usize) -> Vec<i64> {
    let Ok(n) = i64::try_from(boxes) else { return Vec::new() };
    if n == 0 {
        return Vec::new();
    }
    let paid = paid_cents.max(0);
    let mut out = vec![paid / n; boxes];
    out[0] += paid % n;
    out
}

/// The offset of the day a place is in: the UAE +4, elsewhere +8.
pub fn offset_for(country_code: &str) -> FixedOffset {
    let hours = if country_code.eq_ignore_ascii_case("AE") { 4 } else { 8 };
    FixedOffset::east_opt(hours * 3600).expect("a whole-hour offset under a day")
}

pub fn local_day(at: DateTime<Utc>, country_code: &str) -> NaiveDate {
    at.with_timezone(&offset_for(country_code)).date_naive()
}

/// The last day the order's saved prices apply.
pub fn price_holds_until(created_at: DateTime<Utc>, country_code: &str) -> NaiveDate {
    let day = local_day(created_at, country_code);
    day.checked_add_days(Days::new(PRICE_HOLD_DAYS)).unwrap_or(day)
}

pub fn price_held(created_at: DateTime<Utc>, country_code: &str, now: DateTime<Utc>) -> bool {
    local_day(now, country_code) <= price_holds_until(created_at, country_code)
}

/// A visit day is today or up to sixty days on, where the driver goes.
pub fn check_visit_day(day: NaiveDate, country_code: &str, now: DateTime<Utc>) -> Result<(), AppError> {
    let today = local_day(now, country_code);
    let last = today.checked_add_days(Days::new(VISIT_AHEAD_DAYS)).unwrap_or(today);
    if (today..=last).contains(&day) {
        Ok(())
    } else {
        Err(coded(BAD_VISIT_DAY, "Choose a day from today to 60 days ahead"))
    }
}

/// One thing bought for packing.
pub struct PackingLine<'a> {
    pub label: String,
    pub note: &'a str,
    pub qty: u32,
    pub unit_cents: i64,
}

/// The rows and total of a packing order: the lines, then the delivery.
/// `None` if the amounts do not add up in `i64` or one is negative.
pub fn packing_total(lines: &[PackingLine], delivery_cents: i64) -> Option<(Vec<PriceRow>, i64)> {
    let mut rows = Vec::with_capacity(lines.len() + 1);
    let mut total = 0_i64;
    for line in lines {
        if line.unit_cents < 0 {
            return None;
        }
        let amount = line.unit_cents.checked_mul(i64::from(line.qty))?;
        total = total.checked_add(amount)?;
        rows.push(PriceRow { label: line.label.clone(), note: line.note.to_owned(), amount_cents: amount });
    }
    if delivery_cents < 0 {
        return None;
    }
    if delivery_cents > 0 {
        total = total.checked_add(delivery_cents)?;
        rows.push(PriceRow { label: "Delivery of packing".into(), note: String::new(), amount_cents: delivery_cents });
    }
    Some((rows, total))
}

/// `rows` with the order's packing credit taken off, never below zero: all
/// that was paid when it comes off the shipping price, else the refund.
pub fn with_credit(mut rows: Vec<PriceRow>, credit_cents: i64, taken_off_shipping: bool) -> Vec<PriceRow> {
    let total = rows.iter().fold(0_i64, |sum, r| sum.saturating_add(r.amount_cents));
    let off = credit_cents.clamp(0, total.max(0));
    if off > 0 {
        rows.push(PriceRow { label: if taken_off_shipping { CREDIT_LABEL } else { REFUND_LABEL }.into(), note: String::new(), amount_cents: -off });
    }
    rows
}

/// The account of a customer who has no app account: the same for one phone.
pub fn account_for_phone(tenant_id: Uuid, normalized_phone: &str) -> Uuid {
    Uuid::new_v5(&tenant_id, normalized_phone.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signs() -> StateSigns<'static> {
        StateSigns { cancelled: false, closed: false, open_boxes: 2, has_packing: true, packing_status: None }
    }

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn state_follows_the_columns_then_the_boxes_then_the_packing() {
        for (status, want) in [
            (None, OrderState::PackingOrdered),
            (Some("pickup_assigned"), OrderState::PackingOrdered),
            (Some("delivered"), OrderState::WithCustomer),
            (Some("failed"), OrderState::PackingFailed),
            (Some("returned"), OrderState::PackingFailed),
            (Some("cancelled"), OrderState::Cancelled),
        ] {
            assert_eq!(derive_state(StateSigns { packing_status: status, ..signs() }), want, "{status:?}");
        }
        assert_eq!(derive_state(StateSigns { has_packing: false, ..signs() }), OrderState::WithCustomer);
        assert_eq!(derive_state(StateSigns { open_boxes: 0, ..signs() }), OrderState::Shipped);
        assert_eq!(derive_state(StateSigns { closed: true, open_boxes: 0, ..signs() }), OrderState::Closed);
        assert_eq!(derive_state(StateSigns { cancelled: true, closed: true, ..signs() }), OrderState::Cancelled);
    }

    #[test]
    fn credit_is_shared_with_the_odd_cents_on_the_first_box() {
        assert_eq!(split_credit(1_000, 3), vec![334, 333, 333]);
        assert_eq!(split_credit(900, 3), vec![300, 300, 300]);
        assert_eq!(split_credit(0, 2), vec![0, 0]);
        assert!(split_credit(5, 0).is_empty());
    }

    #[test]
    fn credit_never_takes_a_price_below_zero() {
        let row = |a| PriceRow { label: "x".into(), note: String::new(), amount_cents: a };
        let rows = with_credit(vec![row(500)], 900, true);
        assert_eq!(rows[1].amount_cents, -500);
        assert_eq!(with_credit(vec![row(500)], 0, true).len(), 1);
        assert_eq!(with_credit(vec![row(500)], 900, false)[1], PriceRow { label: REFUND_LABEL.into(), note: String::new(), amount_cents: -500 });
    }

    /// Dubai is +4: 21:00 UTC on 1 Jan is 2 Jan there.
    #[test]
    fn the_price_holds_on_day_30_and_not_on_day_31_in_the_origins_date() {
        let made = at("2026-01-01T21:00:00Z");
        assert_eq!(price_holds_until(made, "AE"), "2026-02-01".parse::<NaiveDate>().unwrap());
        assert!(price_held(made, "AE", at("2026-02-01T19:59:00Z")));
        assert!(!price_held(made, "AE", at("2026-02-01T20:00:00Z")));
        // Manila, +8: 05:00 on 2 Jan there.
        assert!(!price_held(made, "PH", at("2026-02-01T16:00:00Z")));
    }

    #[test]
    fn a_visit_is_today_to_sixty_days_on() {
        let now = at("2026-03-01T21:00:00Z"); // 2 March in Dubai
        let day = |s: &str| check_visit_day(s.parse().unwrap(), "AE", now).is_ok();
        assert!(!day("2026-03-01"));
        assert!(day("2026-03-02"));
        assert!(day("2026-05-01"));
        assert!(!day("2026-05-02"));
    }

    #[test]
    fn packing_adds_the_lines_and_delivery_and_refuses_overflow() {
        let line = |qty, unit| PackingLine { label: "Jumbo box".into(), note: "", qty, unit_cents: unit };
        let (rows, total) = packing_total(&[line(2, 500)], 100).unwrap();
        assert_eq!((rows.len(), total), (2, 1_100));
        assert_eq!(packing_total(&[line(1, 500)], 0).unwrap().0.len(), 1);
        assert!(packing_total(&[line(2, i64::MAX)], 0).is_none());
        assert!(packing_total(&[line(1, -1)], 0).is_none());
        assert!(packing_total(&[line(1, i64::MAX)], 1).is_none());
    }

    #[test]
    fn one_phone_is_one_account_in_a_company() {
        let tenant = Uuid::from_u128(1);
        assert_eq!(account_for_phone(tenant, "+971501234567"), account_for_phone(tenant, "+971501234567"));
        assert_ne!(account_for_phone(tenant, "+971501234567"), account_for_phone(Uuid::from_u128(2), "+971501234567"));
    }

    #[test]
    fn a_refusal_keeps_its_code() {
        assert_eq!(refusal_of(&coded(NOT_READY, "later")), Some((NOT_READY, "later")));
        assert_eq!(refusal_of(&AppError::Conflict("other".into())), None);
    }
}
