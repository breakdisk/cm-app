//! Publishes the two order moments a customer is waiting on.
//!
//! Before this, a customer placed an order and heard nothing: no confirmation,
//! no delivery notice. The order status was visible to anyone who kept the
//! tracking screen open and invisible to everyone else.
//!
//! Deliberately only two events, not one per transition. `collecting` and
//! `delivering` are progress a tracking screen shows well and a push
//! notification shows badly — a phone buzzing four times for one dinner is
//! worse than silence. The bookends are what a customer actually needs told.
//!
//! Engagement consumes these through its generic branch, which resolves the
//! recipient from `customer_id`, so that field is required rather than
//! best-effort.

use std::sync::Arc;

use async_trait::async_trait;
use logisticos_events::topics;
use uuid::Uuid;

use crate::domain::entities::Order;

/// What omnideliv tells the rest of the platform about an order.
///
/// A trait so the checkout and milestone paths depend on the intent rather than
/// on Kafka, and so a broker outage is a no-op rather than a compile-time
/// coupling — see `NoopOrderEvents`.
#[async_trait]
pub trait OrderEvents: Send + Sync {
    async fn order_placed(&self, order: &Order) -> anyhow::Result<()>;
    async fn order_delivered(&self, order: &Order) -> anyhow::Result<()>;
    /// Ops (or the no-courier sweep) cancelled the order before delivery.
    /// `reason` is free text for the audit trail, not for the customer.
    async fn order_cancelled(&self, order: &Order, reason: &str) -> anyhow::Result<()>;
    /// Ops closed a courier exception as a failed delivery. The reason is on
    /// `order.failure_reason`.
    async fn order_failed(&self, order: &Order) -> anyhow::Result<()>;
    /// Payments confirmed the customer's refund. The amount is on
    /// `order.refunded_cents`.
    async fn order_refunded(&self, order: &Order) -> anyhow::Result<()>;
    /// A mesh run finished proposing a basket. `needs_review` is how many lines
    /// still await the customer's decision. Keyed by basket.
    async fn basket_proposed(
        &self, tenant_id: Uuid, basket_id: Uuid, customer_id: Uuid, needs_review: usize,
    ) -> anyhow::Result<()>;
    /// A courier collected a vendor's leg and the vendor ledger was credited.
    /// `payout_cents` is the net credit (goods less commission). Keyed by vendor.
    async fn vendor_leg_picked_up(
        &self, tenant_id: Uuid, order_id: Uuid, vendor_id: Uuid, payout_cents: i64,
    ) -> anyhow::Result<()>;
    /// The vendor's ledger for `period` (ISO week, e.g. `2026-W32`) accrued
    /// `amount_cents` -- the delta, not the running balance, so a consumer can
    /// sum events. Keyed by vendor.
    async fn vendor_payout_accrued(
        &self, tenant_id: Uuid, vendor_id: Uuid, period: &str, amount_cents: i64,
    ) -> anyhow::Result<()>;
}

pub struct KafkaOrderEvents {
    producer: Arc<logisticos_events::producer::KafkaProducer>,
}

impl KafkaOrderEvents {
    pub fn new(producer: Arc<logisticos_events::producer::KafkaProducer>) -> Self {
        Self { producer }
    }

    fn payload(order: &Order) -> serde_json::Value {
        serde_json::json!({
            "customer_id":       order.customer_id,
            "tenant_id":         order.tenant_id,
            "order_id":          order.id,
            "grand_total_cents": order.grand_total_cents,
            "stops":             order.legs.len(),
        })
    }

    /// The ending events carry what their message needs on top of the base
    /// payload: why, and (for a refund) how much. Null rather than absent when
    /// unknown, so a consumer's `data["reason"]` is always safe to read.
    fn ending_payload(order: &Order, reason: Option<&str>) -> serde_json::Value {
        let mut p = Self::payload(order);
        p["reason"] = serde_json::json!(reason);
        p["refunded_cents"] = serde_json::json!(order.refunded_cents);
        p["payment_status"] = serde_json::json!(order.payment_status.as_str());
        p
    }

    async fn emit(&self, topic: &str, order: &Order) -> anyhow::Result<()> {
        self.emit_payload(topic, order, Self::payload(order)).await
    }

    async fn emit_payload(
        &self,
        topic: &str,
        order: &Order,
        mut payload: serde_json::Value,
    ) -> anyhow::Result<()> {
        // Engagement ignores an event it has already handled, by this id. Each
        // of these happens to an order once, so order and topic name the event:
        // publishing it again (a redelivery, two writers racing) repeats the id.
        payload["id"] = serde_json::json!(Uuid::new_v5(&order.id, topic.as_bytes()));
        // Keyed on the order, not the tenant: every event about one order lands
        // on one partition and therefore in order, which is what stops a
        // "delivered" push arriving before its "placed".
        self.producer
            .publish_raw(topic, &order.id.to_string(), &serde_json::to_string(&payload)?)
            .await
    }

    async fn emit_keyed(&self, topic: &str, key: Uuid, payload: serde_json::Value) -> anyhow::Result<()> {
        self.producer
            .publish_raw(topic, &key.to_string(), &serde_json::to_string(&payload)?)
            .await
    }

    pub(crate) fn basket_proposed_payload(
        tenant_id: Uuid, basket_id: Uuid, customer_id: Uuid, needs_review: usize,
    ) -> serde_json::Value {
        serde_json::json!({
            "tenant_id": tenant_id, "basket_id": basket_id,
            "customer_id": customer_id, "needs_review": needs_review,
        })
    }

    pub(crate) fn vendor_leg_picked_up_payload(
        tenant_id: Uuid, order_id: Uuid, vendor_id: Uuid, payout_cents: i64,
    ) -> serde_json::Value {
        serde_json::json!({
            "tenant_id": tenant_id, "order_id": order_id,
            "vendor_id": vendor_id, "payout_cents": payout_cents,
        })
    }

    pub(crate) fn vendor_payout_accrued_payload(
        tenant_id: Uuid, vendor_id: Uuid, period: &str, amount_cents: i64,
    ) -> serde_json::Value {
        serde_json::json!({
            "tenant_id": tenant_id, "vendor_id": vendor_id,
            "period": period, "amount_cents": amount_cents,
        })
    }
}

#[async_trait]
impl OrderEvents for KafkaOrderEvents {
    async fn order_placed(&self, order: &Order) -> anyhow::Result<()> {
        self.emit(topics::OMNIDELIV_ORDER_PLACED, order).await
    }

    async fn order_delivered(&self, order: &Order) -> anyhow::Result<()> {
        self.emit(topics::OMNIDELIV_ORDER_DELIVERED, order).await
    }

    async fn order_cancelled(&self, order: &Order, reason: &str) -> anyhow::Result<()> {
        self.emit_payload(topics::OMNIDELIV_ORDER_CANCELLED, order,
                          Self::ending_payload(order, Some(reason))).await
    }

    async fn order_failed(&self, order: &Order) -> anyhow::Result<()> {
        self.emit_payload(topics::OMNIDELIV_ORDER_FAILED, order,
                          Self::ending_payload(order, order.failure_reason.as_deref())).await
    }

    async fn order_refunded(&self, order: &Order) -> anyhow::Result<()> {
        self.emit_payload(topics::OMNIDELIV_ORDER_REFUNDED, order,
                          Self::ending_payload(order, order.failure_reason.as_deref())).await
    }

    async fn basket_proposed(
        &self, tenant_id: Uuid, basket_id: Uuid, customer_id: Uuid, needs_review: usize,
    ) -> anyhow::Result<()> {
        self.emit_keyed(topics::OMNIDELIV_BASKET_PROPOSED, basket_id,
            Self::basket_proposed_payload(tenant_id, basket_id, customer_id, needs_review)).await
    }

    async fn vendor_leg_picked_up(
        &self, tenant_id: Uuid, order_id: Uuid, vendor_id: Uuid, payout_cents: i64,
    ) -> anyhow::Result<()> {
        // Vendor-keyed (ADR-0017): one vendor's events stay ordered.
        self.emit_keyed(topics::OMNIDELIV_VENDOR_LEG_PICKED_UP, vendor_id,
            Self::vendor_leg_picked_up_payload(tenant_id, order_id, vendor_id, payout_cents)).await
    }

    async fn vendor_payout_accrued(
        &self, tenant_id: Uuid, vendor_id: Uuid, period: &str, amount_cents: i64,
    ) -> anyhow::Result<()> {
        self.emit_keyed(topics::OMNIDELIV_VENDOR_PAYOUT_ACCRUED, vendor_id,
            Self::vendor_payout_accrued_payload(tenant_id, vendor_id, period, amount_cents)).await
    }
}

/// Used when the broker is unreachable at startup. Orders still place and
/// deliver; only the notifications are lost, which is the right trade — a
/// customer who cannot order is worse off than one who is not messaged.
pub struct NoopOrderEvents;

#[async_trait]
impl OrderEvents for NoopOrderEvents {
    async fn order_placed(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
    async fn order_delivered(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
    async fn order_cancelled(&self, _: &Order, _: &str) -> anyhow::Result<()> { Ok(()) }
    async fn order_failed(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
    async fn order_refunded(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
    async fn basket_proposed(&self, _: Uuid, _: Uuid, _: Uuid, _: usize) -> anyhow::Result<()> { Ok(()) }
    async fn vendor_leg_picked_up(&self, _: Uuid, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<()> { Ok(()) }
    async fn vendor_payout_accrued(&self, _: Uuid, _: Uuid, _: &str, _: i64) -> anyhow::Result<()> { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::VendorLeg;
    use uuid::Uuid;

    fn order() -> Order {
        Order::place(
            Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![VendorLeg::settle(Uuid::new_v4(), Uuid::new_v4(), 34_000, 1500)],
            4_900, 0, 3_500, 14.5995, 120.9842,
        )
    }

    /// Engagement's generic branch resolves the recipient from `customer_id`
    /// and skips the notification entirely without it. A payload missing this
    /// field is a message nobody receives, with a warning in a log nobody reads.
    #[test]
    fn the_payload_carries_the_recipient() {
        let o = order();
        let p = KafkaOrderEvents::payload(&o);

        assert_eq!(p["customer_id"], serde_json::json!(o.customer_id));
        assert!(!p["customer_id"].is_null());
    }

    /// The ending events keep everything the base payload has (engagement
    /// resolves the recipient from `customer_id`) and add why and how much.
    #[test]
    fn an_ending_payload_extends_the_base_payload() {
        let mut o = order();
        o.failure_reason = Some("customer_unreachable".into());
        o.refunded_cents = Some(38_900);
        let p = KafkaOrderEvents::ending_payload(&o, o.failure_reason.as_deref());

        assert_eq!(p["customer_id"], serde_json::json!(o.customer_id));
        assert_eq!(p["order_id"], serde_json::json!(o.id));
        assert_eq!(p["reason"], serde_json::json!("customer_unreachable"));
        assert_eq!(p["refunded_cents"], serde_json::json!(38_900));

        let unknown = KafkaOrderEvents::ending_payload(&order(), None);
        assert!(unknown["reason"].is_null() && unknown["refunded_cents"].is_null());
    }

    #[test]
    fn the_new_payloads_carry_the_documented_fields() {
        let (t, a, b) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let p = KafkaOrderEvents::basket_proposed_payload(t, a, b, 2);
        assert_eq!((p["basket_id"].clone(), p["customer_id"].clone(), p["needs_review"].clone()),
                   (serde_json::json!(a), serde_json::json!(b), serde_json::json!(2)));
        let p = KafkaOrderEvents::vendor_leg_picked_up_payload(t, a, b, 31_000);
        assert_eq!((p["order_id"].clone(), p["vendor_id"].clone(), p["payout_cents"].clone()),
                   (serde_json::json!(a), serde_json::json!(b), serde_json::json!(31_000)));
        let p = KafkaOrderEvents::vendor_payout_accrued_payload(t, b, "2026-W48", 31_000);
        assert_eq!((p["period"].clone(), p["amount_cents"].clone()),
                   (serde_json::json!("2026-W48"), serde_json::json!(31_000)));
    }

    use super::super::test_broker::{id_of, without_id, Broker};

    /// The one event about `order` on `topic`.
    fn sent(broker: &Broker, topic: &str, order: &Order) -> Vec<serde_json::Value> {
        broker.read(topic).into_iter()
            .filter(|e| e["order_id"] == serde_json::json!(order.id))
            .collect()
    }

    /// Engagement ignores an event it has already handled, by its envelope id.
    #[tokio::test]
    async fn every_order_event_carries_an_id_of_its_own() {
        let broker = Broker::new();
        let events = KafkaOrderEvents::new(broker.producer());
        let o = order();

        events.order_placed(&o).await.unwrap();
        events.order_delivered(&o).await.unwrap();
        events.order_cancelled(&o, "ops").await.unwrap();
        events.order_failed(&o).await.unwrap();
        events.order_refunded(&o).await.unwrap();

        let ids: std::collections::HashSet<Uuid> = [
            topics::OMNIDELIV_ORDER_PLACED,
            topics::OMNIDELIV_ORDER_DELIVERED,
            topics::OMNIDELIV_ORDER_CANCELLED,
            topics::OMNIDELIV_ORDER_FAILED,
            topics::OMNIDELIV_ORDER_REFUNDED,
        ]
        .iter()
        .map(|t| id_of(&sent(&broker, t, &o)[0]))
        .collect();
        assert_eq!(ids.len(), 5, "five different events, five ids");
    }

    /// A consumer redelivery publishes the same event again, from a reloaded
    /// order. It must be recognisable as the same one.
    #[tokio::test]
    async fn a_resend_keeps_its_id_and_another_order_gets_another() {
        let broker = Broker::new();
        let events = KafkaOrderEvents::new(broker.producer());
        let (o, other) = (order(), order());

        events.order_delivered(&o).await.unwrap();
        events.order_delivered(&o.clone()).await.unwrap();
        events.order_delivered(&other).await.unwrap();

        let first = sent(&broker, topics::OMNIDELIV_ORDER_DELIVERED, &o);
        assert_eq!(first.len(), 2);
        assert_eq!(id_of(&first[0]), id_of(&first[1]));
        let second = sent(&broker, topics::OMNIDELIV_ORDER_DELIVERED, &other);
        assert_ne!(id_of(&first[0]), id_of(&second[0]));
    }

    #[tokio::test]
    async fn the_id_is_the_only_thing_added_to_an_event() {
        let broker = Broker::new();
        let events = KafkaOrderEvents::new(broker.producer());
        let o = order();

        events.order_placed(&o).await.unwrap();
        events.order_cancelled(&o, "ops").await.unwrap();

        let placed = sent(&broker, topics::OMNIDELIV_ORDER_PLACED, &o).remove(0);
        assert_eq!(without_id(placed), KafkaOrderEvents::payload(&o));
        let cancelled = sent(&broker, topics::OMNIDELIV_ORDER_CANCELLED, &o).remove(0);
        assert_eq!(without_id(cancelled), KafkaOrderEvents::ending_payload(&o, Some("ops")));
    }

    #[test]
    fn the_payload_carries_what_the_message_needs_to_say() {
        let o = order();
        let p = KafkaOrderEvents::payload(&o);

        assert_eq!(p["order_id"], serde_json::json!(o.id));
        assert_eq!(p["grand_total_cents"], serde_json::json!(38_900));
        assert_eq!(p["stops"], serde_json::json!(1));
    }
}
