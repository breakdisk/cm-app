//! How a box order is paid, read from its shipment. No I/O.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::entities::shipment::PaymentRequirement;

/// How long a card order may wait for its payment before it ends.
pub const PAY_MINUTES: i64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaymentMethod {
    Cash,
    Card,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentState {
    /// Cash the driver has yet to collect.
    Due,
    /// The bank has not answered.
    Waiting,
    Paid,
    NotPaid,
    Refunded,
}

/// What the shipment of a packing visit or of sent boxes says about its money.
#[derive(Debug, Clone)]
pub struct PaymentFacts {
    pub shipment_id: Uuid,
    pub status: String,
    pub requirement: PaymentRequirement,
    pub fee_cents: Option<i64>,
    /// What the card is, or was, charged.
    pub charge_cents: Option<i64>,
    pub checkout_url: Option<String>,
    pub booked_at: DateTime<Utc>,
    /// The timeline shows the shipment was picked up at some point.
    pub picked_up: bool,
}

#[derive(Debug, Serialize)]
pub struct PaymentView {
    pub method: PaymentMethod,
    pub status: PaymentState,
    pub amount_cents: i64,
    pub checkout_url: Option<String>,
    pub pay_until: Option<DateTime<Utc>>,
}

/// Whether the driver has had what a cash order was owed: at delivery for a
/// packing visit, at pickup for a box.
fn collected(facts: &PaymentFacts, packing: bool) -> bool {
    let status = facts.status.as_str();
    if packing {
        return matches!(status, "delivered" | "partial_delivery");
    }
    match status {
        "pending" | "confirmed" | "pickup_assigned" | "cancelled" => false,
        // The visit that failed may be the pickup or the final delivery.
        "failed" | "returned" => facts.picked_up,
        _ => true,
    }
}

pub fn payment_state(facts: &PaymentFacts, packing: bool, order_cancelled: bool) -> PaymentState {
    let ended = order_cancelled || facts.status == "cancelled";
    match facts.requirement {
        PaymentRequirement::NotRequired if collected(facts, packing) => PaymentState::Paid,
        PaymentRequirement::NotRequired => PaymentState::Due,
        PaymentRequirement::AwaitingPayment if ended => PaymentState::NotPaid,
        PaymentRequirement::AwaitingPayment => PaymentState::Waiting,
        PaymentRequirement::Paid if ended => PaymentState::Refunded,
        PaymentRequirement::Paid => PaymentState::Paid,
        PaymentRequirement::PaymentFailed => PaymentState::NotPaid,
    }
}

/// `owner`: the customer whose order it is, the only one given the bank page.
/// `None` when the shipment has no price.
pub fn payment_view(facts: &PaymentFacts, packing: bool, order_cancelled: bool, owner: bool) -> Option<PaymentView> {
    let status = payment_state(facts, packing, order_cancelled);
    let waiting = status == PaymentState::Waiting;
    let method = if facts.requirement == PaymentRequirement::NotRequired {
        PaymentMethod::Cash
    } else {
        PaymentMethod::Card
    };
    // A price changed after the card was charged is settled apart.
    let charged = facts
        .charge_cents
        .filter(|_| method == PaymentMethod::Card && matches!(status, PaymentState::Paid | PaymentState::Refunded));
    Some(PaymentView {
        method,
        status,
        amount_cents: charged.or(facts.fee_cents).or(facts.charge_cents)?,
        checkout_url: facts.checkout_url.clone().filter(|_| waiting && owner),
        pay_until: waiting.then(|| facts.booked_at + Duration::minutes(PAY_MINUTES)),
    })
}

/// What was paid by card for a shipment not yet picked up. `None`: its price
/// cannot change now, as a card page for it is, or was, open.
pub fn paid_by_card(requirement: PaymentRequirement, charge_cents: Option<i64>) -> Option<i64> {
    match requirement {
        PaymentRequirement::NotRequired => Some(0),
        PaymentRequirement::Paid => charge_cents,
        PaymentRequirement::AwaitingPayment | PaymentRequirement::PaymentFailed => None,
    }
}

/// What the driver collects. Anything paid over goes back to the card.
pub fn due_cents(total_cents: i64, paid_cents: i64) -> i64 {
    total_cents.saturating_sub(paid_cents).max(0)
}

#[cfg(test)]
mod tests {
    use super::PaymentRequirement::{AwaitingPayment, NotRequired, Paid, PaymentFailed};
    use super::*;

    fn facts(requirement: PaymentRequirement, status: &str) -> PaymentFacts {
        PaymentFacts {
            shipment_id: Uuid::nil(),
            status: status.into(),
            requirement,
            fee_cents: Some(12_500),
            charge_cents: None,
            checkout_url: Some("https://pay.test/1".into()),
            booked_at: DateTime::UNIX_EPOCH,
            picked_up: false,
        }
    }

    #[test]
    fn status_follows_the_payment_and_how_the_shipment_ended() {
        use PaymentState::{Due, NotPaid, Refunded, Waiting};
        let paid = PaymentState::Paid;
        for (requirement, status, packing, cancelled, want) in [
            (NotRequired, "pickup_assigned", true, false, Due),
            (NotRequired, "picked_up", true, false, Due),
            (NotRequired, "delivered", true, false, paid),
            (NotRequired, "cancelled", true, false, Due),
            (NotRequired, "pickup_assigned", false, false, Due),
            (NotRequired, "failed", false, false, Due),
            (NotRequired, "returned", false, false, Due),
            (NotRequired, "picked_up", false, false, paid),
            (NotRequired, "out_for_delivery", false, false, paid),
            (AwaitingPayment, "pending", true, false, Waiting),
            (AwaitingPayment, "cancelled", false, false, NotPaid),
            (PaymentFailed, "pending", false, false, NotPaid),
            (Paid, "pending", true, false, paid),
            (Paid, "cancelled", false, false, Refunded),
            (Paid, "failed", true, false, paid),
            (Paid, "failed", true, true, Refunded),
        ] {
            let got = payment_state(&facts(requirement, status), packing, cancelled);
            assert_eq!(got, want, "{requirement:?} {status} packing={packing} cancelled={cancelled}");
        }
    }

    #[test]
    fn a_failed_visit_after_the_pickup_does_not_ask_for_the_cash_again() {
        for (status, packing, want) in [
            ("failed", false, PaymentState::Paid),
            ("returned", false, PaymentState::Paid),
            // Packing is paid for at its delivery, not when the driver takes it.
            ("failed", true, PaymentState::Due),
            ("returned", true, PaymentState::Due),
        ] {
            let collected = PaymentFacts { picked_up: true, ..facts(NotRequired, status) };
            assert_eq!(payment_state(&collected, packing, false), want, "{status} packing={packing}");
        }
    }

    #[test]
    fn a_card_payment_shows_what_was_charged_and_cash_the_current_price() {
        let repriced = |requirement| PaymentFacts { charge_cents: Some(9_000), ..facts(requirement, "pending") };
        let amount = |facts: PaymentFacts| payment_view(&facts, false, false, true).unwrap().amount_cents;
        assert_eq!(amount(repriced(Paid)), 9_000);
        assert_eq!(amount(PaymentFacts { status: "cancelled".into(), ..repriced(Paid) }), 9_000);
        assert_eq!(amount(repriced(NotRequired)), 12_500);
    }

    #[test]
    fn the_bank_page_is_for_the_owner_while_it_waits() {
        let waiting = facts(AwaitingPayment, "pending");
        let own = payment_view(&waiting, true, false, true).unwrap();
        assert_eq!(own.method, PaymentMethod::Card);
        assert_eq!(own.checkout_url.as_deref(), Some("https://pay.test/1"));
        assert_eq!(own.pay_until, Some(DateTime::UNIX_EPOCH + Duration::minutes(30)));
        assert_eq!(payment_view(&waiting, true, false, false).unwrap().checkout_url, None);
        let paid = payment_view(&facts(Paid, "pending"), true, false, true).unwrap();
        assert_eq!((paid.checkout_url, paid.pay_until), (None, None));
    }

    #[test]
    fn a_shipment_with_no_price_shows_no_payment() {
        let mut none = facts(NotRequired, "pending");
        none.fee_cents = None;
        assert!(payment_view(&none, false, false, true).is_none());
    }

    #[test]
    fn the_driver_collects_what_the_card_did_not_pay() {
        assert_eq!(due_cents(60_000, 48_500), 11_500);
        assert_eq!(due_cents(40_000, 48_500), 0);
        assert_eq!(due_cents(40_000, 0), 40_000);
        assert_eq!(paid_by_card(NotRequired, None), Some(0));
        assert_eq!(paid_by_card(Paid, Some(48_500)), Some(48_500));
        assert_eq!(paid_by_card(Paid, None), None);
        assert_eq!(paid_by_card(AwaitingPayment, Some(48_500)), None);
    }
}
