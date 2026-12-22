//! A courier handing collected cash back, and how a confirmed amount is spread
//! over their weekly ledgers.

use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandinStatus { Pending, Confirmed, Rejected }

impl HandinStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            HandinStatus::Pending   => "pending",
            HandinStatus::Confirmed => "confirmed",
            HandinStatus::Rejected  => "rejected",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [HandinStatus::Pending, HandinStatus::Confirmed, HandinStatus::Rejected]
            .into_iter()
            .find(|v| v.as_str() == s)
    }
}

/// Cash on one ledger: what it holds, or the part of a hand-in applied to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerCash {
    pub ledger_id:  Uuid,
    pub held_cents: i64,
}

/// Spread `amount_cents` over `oldest_first`, never more than each holds.
/// `None` when the amount is not positive or exceeds the total held.
pub fn allocate_oldest_first(oldest_first: &[LedgerCash], amount_cents: i64)
    -> Option<Vec<LedgerCash>> {
    let total: i64 = oldest_first.iter().map(|c| c.held_cents).sum();
    if amount_cents <= 0 || amount_cents > total {
        return None;
    }
    let mut left = amount_cents;
    let mut parts = Vec::new();
    for c in oldest_first {
        let take = c.held_cents.min(left);
        if take > 0 {
            parts.push(LedgerCash { ledger_id: c.ledger_id, held_cents: take });
            left -= take;
        }
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cash(n: u128, held_cents: i64) -> LedgerCash {
        LedgerCash { ledger_id: Uuid::from_u128(n), held_cents }
    }

    #[test]
    fn fills_the_oldest_ledger_first_and_stops_at_each_ledgers_cash() {
        let held = [cash(1, 100), cash(2, 50)];
        assert_eq!(allocate_oldest_first(&held, 60), Some(vec![cash(1, 60)]));
        assert_eq!(allocate_oldest_first(&held, 120), Some(vec![cash(1, 100), cash(2, 20)]));
        assert_eq!(allocate_oldest_first(&held, 151), None);
        assert_eq!(allocate_oldest_first(&held, 0), None);
    }
}
