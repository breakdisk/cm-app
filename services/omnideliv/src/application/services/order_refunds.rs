//! Giving a customer's money back when an order ends without arriving.
//!
//! Three callers need exactly the same step: the courier consumer (ops closed an
//! exception as failed), the ops cancel route, and the recovery sweep's retry.
//! One function each, here, so the three cannot drift into three subtly
//! different notions of "refund requested".
//!
//! None of these save the order. The caller owns persistence, because each
//! caller has a different ordering rule about when the save happens relative to
//! the gateway call (see the callers' own comments).

use uuid::Uuid;

use crate::application::services::order_payments::OrderPayments;
use crate::domain::entities::telemetry::event_type;
use crate::domain::entities::{Order, PaymentMethod, PaymentStatus, TelemetryEvent};
use crate::domain::repositories::TelemetryRepository;

/// What the sweep does about a refund that is owed.
///
/// Config knob `failed_delivery_refund_policy`. Only `full` exists: a
/// reason-dependent partial policy (say, a customer no-show) is a business
/// decision nobody has made, and guessing at one means refunding the wrong
/// amount on real money.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RefundPolicy {
    #[default]
    Full,
}

impl RefundPolicy {
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "full" => Ok(RefundPolicy::Full),
            other => anyhow::bail!(
                "unsupported failed_delivery_refund_policy {other:?}: only \"full\" is implemented"
            ),
        }
    }

    /// The amount to ask payments for. `None` is "everything not yet refunded".
    pub fn amount_cents(self, _order: &Order) -> Option<i64> {
        match self {
            RefundPolicy::Full => None,
        }
    }
}

/// Asks payments to refund this order's captured payment and moves it to
/// `RefundPending`.
///
/// Idempotent end to end: payments treats a repeat as a success, and the state
/// transition is a no-op on an order already `RefundPending`.
///
/// On `Err` the order is left exactly as it was (still `Captured`), so the
/// caller can persist it and let the recovery sweep retry.
pub async fn request_refund(
    order: &mut Order,
    payments: &dyn OrderPayments,
    telemetry: &dyn TelemetryRepository,
    policy: RefundPolicy,
    reason: &str,
) -> anyhow::Result<()> {
    let intent_id = order.payment_intent_id.ok_or_else(|| {
        anyhow::anyhow!("order {} has a captured payment but no payment_intent_id — cannot refund", order.id)
    })?;

    payments.refund(intent_id, policy.amount_cents(order), reason).await?;

    // Only reachable from `Captured`/`RefundPending`/`Refunded`; anything else
    // means the caller asked for a refund of money that was never taken.
    order.payment_refund_requested().map_err(|e| anyhow::anyhow!("{e}"))?;

    append(
        telemetry, order, event_type::REFUND_REQUESTED,
        serde_json::json!({ "intent_id": intent_id, "reason": reason }),
    ).await;
    Ok(())
}

/// Settles whatever money the order holds, now that it will never be delivered:
///
/// * `Captured`  -> request a refund.
/// * `Authorized` -> void the hold (the customer was never charged).
/// * anything else (COD, pending, already voided/refunded) -> nothing to do and
///   no payment call at all.
///
/// An `Err` is the payment call failing; the order's payment status is then
/// unchanged and the caller decides how to retry.
pub async fn settle_payment(
    order: &mut Order,
    payments: &dyn OrderPayments,
    telemetry: &dyn TelemetryRepository,
    policy: RefundPolicy,
    reason: &str,
) -> anyhow::Result<()> {
    if order.payment_method != PaymentMethod::Online {
        return Ok(());
    }
    match order.payment_status {
        PaymentStatus::Captured => request_refund(order, payments, telemetry, policy, reason).await,
        PaymentStatus::Authorized => {
            let intent_id: Uuid = order.payment_intent_id.ok_or_else(|| {
                anyhow::anyhow!("order {} is authorized with no payment_intent_id — cannot void", order.id)
            })?;
            payments.void(intent_id).await?;
            order.payment_voided().map_err(|e| anyhow::anyhow!("{e}"))?;
            append(
                telemetry, order, event_type::PAYMENT_VOIDED,
                serde_json::json!({ "intent_id": intent_id, "reason": reason }),
            ).await;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Best effort, like every other timeline write in this service: a lost entry is
/// bad, but refusing to refund because the timeline failed is worse.
async fn append(
    telemetry: &dyn TelemetryRepository,
    order: &Order,
    kind: &str,
    payload: serde_json::Value,
) {
    let e = TelemetryEvent::new(order.tenant_id, order.id, kind, None, None, payload);
    if let Err(err) = telemetry.append(&e).await {
        tracing::error!(err = %err, order_id = %order.id, event_type = kind, "telemetry append failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_full_policy_is_accepted() {
        assert_eq!(RefundPolicy::parse("full").unwrap(), RefundPolicy::Full);
        assert_eq!(RefundPolicy::parse(" FULL ").unwrap(), RefundPolicy::Full);
        assert!(RefundPolicy::parse("partial").is_err());
        assert!(RefundPolicy::parse("").is_err());
    }
}
