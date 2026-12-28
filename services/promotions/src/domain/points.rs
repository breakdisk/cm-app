//! Loyalty points on parcels and boxes, the rules the customer app used to
//! keep itself. The tier follows points earned in total, so spending does not
//! lower it.

use serde::Serialize;

#[derive(Debug, PartialEq, Eq)]
pub struct PointTier {
    pub name: &'static str,
    pub min_points: i64,
    pub percent: i64,
    /// What a delivered parcel earns at this tier.
    parcel_points: i64,
}

pub const TIERS: [PointTier; 4] = [
    PointTier { name: "Bronze", min_points: 0, percent: 0, parcel_points: 50 },
    PointTier { name: "Silver", min_points: 200, percent: 5, parcel_points: 60 },
    PointTier { name: "Gold", min_points: 500, percent: 10, parcel_points: 75 },
    PointTier { name: "Platinum", min_points: 1000, percent: 15, parcel_points: 100 },
];

const BOX_POINTS: i64 = 150;
const COD_BONUS: i64 = 20;
const FIRST_BONUS: i64 = 100;
pub const MIN_BALANCE_TO_REDEEM: i64 = 100;
/// What one point takes off, in the smallest unit of each currency that takes
/// points: 1 fils, 10 centavos.
pub const POINT_VALUES: [(&str, i64); 2] = [("AED", 1), ("PHP", 10)];

pub fn cents_per_point(currency: &str) -> Option<i64> {
    POINT_VALUES.iter().find(|(c, _)| *c == currency).map(|(_, value)| *value)
}

pub fn tier_of(earned_total: i64) -> &'static PointTier {
    TIERS.iter().rev().find(|t| earned_total >= t.min_points).unwrap_or(&TIERS[0])
}

pub fn next_tier_of(earned_total: i64) -> Option<&'static PointTier> {
    TIERS.iter().find(|t| t.min_points > earned_total)
}

/// What one delivery earns. `None`: this kind of booking earns no points
/// (a move, or a kind we do not know). The service type does not say which it
/// is: an air box travels as `express`, a vehicle move as `standard`.
pub fn earned_for(booking_kind: &str, cod: bool, earned_before: i64, first: bool) -> Option<i64> {
    let base = match booking_kind {
        "parcel" => tier_of(earned_before).parcel_points,
        "box" => BOX_POINTS,
        _ => return None,
    };
    Some(base + if cod { COD_BONUS } else { 0 } + if first { FIRST_BONUS } else { 0 })
}

/// What comes off a price. The internal routes answer exactly this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PointsQuote {
    pub tier: String,
    pub percent: i64,
    pub tier_off_cents: i64,
    pub points_off_cents: i64,
    pub points_spent: i64,
    pub balance: i64,
}

/// The tier percentage first, in any currency and only when `member_discount`
/// applies; then points, in a currency that takes them, for at most half of
/// what is left. `balance` in the answer is the one passed in.
pub fn quote(
    enabled: bool,
    member_discount: bool,
    gross_cents: i64,
    currency: &str,
    redeem: bool,
    earned_total: i64,
    balance: i64,
) -> PointsQuote {
    let tier = tier_of(earned_total);
    let percent = if enabled && member_discount { tier.percent } else { 0 };
    let tier_off_cents = (gross_cents * percent + 50) / 100;
    let value = cents_per_point(currency).filter(|_| enabled && redeem && balance >= MIN_BALANCE_TO_REDEEM);
    let points_spent = value.map_or(0, |v| balance.min((gross_cents - tier_off_cents) / 2 / v).max(0));
    PointsQuote {
        tier: tier.name.to_owned(),
        percent,
        tier_off_cents,
        points_off_cents: points_spent * value.unwrap_or(0),
        points_spent,
        balance,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tier_edges() {
        for (earned, name, percent) in [
            (0, "Bronze", 0), (199, "Bronze", 0), (200, "Silver", 5), (499, "Silver", 5),
            (500, "Gold", 10), (999, "Gold", 10), (1000, "Platinum", 15),
        ] {
            assert_eq!((tier_of(earned).name, tier_of(earned).percent), (name, percent), "{earned}");
        }
        assert_eq!(next_tier_of(199).map(|t| t.name), Some("Silver"));
        assert_eq!(next_tier_of(1000), None);
    }

    #[test]
    fn each_earning_rule() {
        for (earned, parcel) in [(199, 50), (200, 60), (499, 60), (500, 75), (999, 75), (1000, 100)] {
            assert_eq!(earned_for("parcel", false, earned, false), Some(parcel), "{earned}");
        }
        assert_eq!(earned_for("parcel", true, 0, false), Some(70));
        assert_eq!(earned_for("parcel", false, 0, true), Some(150));
        assert_eq!(earned_for("box", false, 1000, false), Some(150));
        assert_eq!(earned_for("box", true, 0, true), Some(270));
        assert_eq!(earned_for("move", false, 0, true), None);
        assert_eq!(earned_for("standard", false, 0, true), None, "a service type is not a kind");
    }

    #[test]
    fn redemption_has_a_floor_a_ceiling_and_a_currency() {
        assert_eq!(quote(true, true, 100_000, "PHP", true, 0, 99).points_spent, 0, "below 100 points");
        assert_eq!(quote(true, true, 100_000, "PHP", true, 0, 100).points_off_cents, 1_000);
        // Half of the price after the 5 % tier discount: 9500 / 2.
        let q = quote(true, true, 10_000, "PHP", true, 200, 10_000);
        assert_eq!((q.tier_off_cents, q.points_spent, q.points_off_cents), (500, 475, 4_750));
        let usd = quote(true, true, 10_000, "USD", true, 500, 10_000);
        assert_eq!((usd.tier_off_cents, usd.points_spent, usd.points_off_cents), (1_000, 0, 0));
        let off = quote(false, true, 10_000, "PHP", true, 500, 10_000);
        assert_eq!((off.percent, off.tier_off_cents, off.points_spent), (0, 0, 0));
    }

    #[test]
    fn a_point_is_one_fils_in_dirhams() {
        assert_eq!((cents_per_point("AED"), cents_per_point("PHP"), cents_per_point("USD")), (Some(1), Some(10), None));
        let q = quote(true, true, 30_000, "AED", true, 200, 450);
        assert_eq!((q.tier_off_cents, q.points_off_cents, q.points_spent), (1_500, 450, 450));
        assert_eq!(quote(true, true, 30_000, "AED", true, 0, 99).points_spent, 0, "below 100 points");
        let half = quote(true, true, 500, "AED", true, 0, 1_000);
        assert_eq!((half.points_spent, half.points_off_cents), (250, 250));
    }

    #[test]
    fn without_the_member_discount_points_still_count() {
        let q = quote(true, false, 30_000, "AED", true, 1_000, 450);
        assert_eq!((q.tier.as_str(), q.percent, q.tier_off_cents, q.points_spent), ("Platinum", 0, 0, 450));
        // Half of the full price, as nothing came off first.
        assert_eq!(quote(true, false, 500, "AED", true, 1_000, 1_000).points_spent, 250);
    }
}
