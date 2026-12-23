//! What omnideliv tells a vendor about its own work.
//!
//! Keyed on `vendor_id` rather than `order_id`, which is the whole reason this
//! is a separate topic from `order.placed` instead of a wider payload on it:
//!
//! - A stall needs its own messages in order. One foodcourt order produces one
//!   message per stall, and keying on the order would put three stalls' work on
//!   one partition and interleave it.
//! - `order.placed`'s consumer resolves a *customer* from the payload. Adding a
//!   vendor recipient to it would put two audiences with two different
//!   authorization rules on one message.
//!
//! Engagement consumes `leg.received` to text the store (ADR-0017 tier 2);
//! nothing consumes the other two. The vendor queue endpoint is the record
//! either way — a dropped message costs a poll interval, never an order.

use std::sync::Arc;

use async_trait::async_trait;
use logisticos_events::topics;
use uuid::Uuid;

use crate::domain::entities::{LegStatus, Vendor, VendorLeg};
use crate::domain::repositories::VendorRepository;

/// The identifying context a vendor message carries.
///
/// Not `&VendorLeg`, because the two callers hold different things: checkout
/// has the whole leg in memory, while a transition handler has only what the
/// guarded UPDATE returned. Reading the leg back just to publish would be a
/// second read of a row another writer may have moved in between.
#[derive(Debug, Clone, Copy)]
pub struct LegRef {
    pub tenant_id:            Uuid,
    pub vendor_id:            Uuid,
    pub order_id:             Uuid,
    pub leg_id:               Uuid,
    pub goods_subtotal_cents: i64,
    pub status:               LegStatus,
}

impl LegRef {
    pub fn of(leg: &VendorLeg) -> Self {
        Self {
            tenant_id:            leg.tenant_id,
            vendor_id:            leg.vendor_id,
            order_id:             leg.order_id,
            leg_id:               leg.id,
            goods_subtotal_cents: leg.goods_subtotal_cents,
            status:               leg.status,
        }
    }
}

#[async_trait]
pub trait VendorLegEvents: Send + Sync {
    /// The first notice of a new leg.
    async fn leg_received(&self, leg: &LegRef) -> anyhow::Result<()>;
    /// `leg.received` again, on purpose, for a leg nobody has answered.
    async fn leg_realerted(&self, leg: &LegRef) -> anyhow::Result<()>;
    async fn leg_accepted(&self, leg: &LegRef, ready_in_minutes: i32) -> anyhow::Result<()>;
    async fn leg_rejected(&self, leg: &LegRef, reason: &str) -> anyhow::Result<()>;
}

pub struct KafkaVendorLegEvents {
    producer: Arc<logisticos_events::producer::KafkaProducer>,
    /// Read when a leg is published rather than carried on `LegRef`: three
    /// callers publish `leg_received`, none of them holds the vendor, and a
    /// re-alert minutes later should reach the number the store has *now*.
    vendors:  Arc<dyn VendorRepository>,
}

/// What `leg.received` says about the store it is for.
///
/// Engagement cannot read omnideliv's tables, so the number it texts travels on
/// the event — the store's own number, on the store's own message. An unverified
/// number is left off entirely rather than sent along flagged: nobody may use
/// it, so it has no reason to be on the broker.
///
/// `None` (the vendor could not be read) adds nothing, which is exactly the
/// message published before this existed.
fn received_extra(vendor: Option<&Vendor>) -> serde_json::Value {
    let Some(v) = vendor else { return serde_json::json!({}) };
    let mut extra = serde_json::json!({
        "vendor_name":            v.name,
        "contact_phone_verified": false,
    });
    if let Some(phone) = v.verified_contact_phone() {
        extra["contact_phone"] = serde_json::json!(phone);
        extra["contact_phone_verified"] = serde_json::json!(true);
    }
    extra
}

impl KafkaVendorLegEvents {
    pub fn new(
        producer: Arc<logisticos_events::producer::KafkaProducer>,
        vendors: Arc<dyn VendorRepository>,
    ) -> Self {
        Self { producer, vendors }
    }

    /// The store this leg is for, or `None` when it could not be read. Never an
    /// error: a failed lookup must cost the text message, not the event.
    async fn vendor_of(&self, leg: &LegRef) -> Option<Vendor> {
        match self.vendors.find_by_id(leg.tenant_id, leg.vendor_id).await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(err = %e, vendor_id = %leg.vendor_id, leg_id = %leg.leg_id,
                    "vendor lookup failed — publishing leg.received without a contact phone");
                None
            }
        }
    }

    /// Carries this vendor's leg and nothing else.
    ///
    /// Deliberately no customer, no address, and no sibling legs: a stall has no
    /// reason to hold a delivery address, and in a foodcourt the neighbouring
    /// stall has no reason to learn what this one was asked to make.
    fn payload(leg: &LegRef, extra: serde_json::Value) -> serde_json::Value {
        let mut base = serde_json::json!({
            "tenant_id":            leg.tenant_id,
            "vendor_id":            leg.vendor_id,
            "order_id":             leg.order_id,
            "leg_id":               leg.leg_id,
            "goods_subtotal_cents": leg.goods_subtotal_cents,
            "status":               leg.status.as_str(),
        });
        if let (Some(b), Some(e)) = (base.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                b.insert(k.clone(), v.clone());
            }
        }
        base
    }

    /// `event_id` is what engagement recognises a repeat by.
    async fn publish_received(&self, leg: &LegRef, event_id: Uuid) -> anyhow::Result<()> {
        let vendor = self.vendor_of(leg).await;
        let mut payload = Self::payload(leg, received_extra(vendor.as_ref()));
        payload["id"] = serde_json::json!(event_id);
        self.emit(topics::OMNIDELIV_VENDOR_LEG_RECEIVED, leg.vendor_id, payload).await
    }

    async fn emit(&self, topic: &str, key: Uuid, payload: serde_json::Value) -> anyhow::Result<()> {
        self.producer
            .publish_raw(topic, &key.to_string(), &serde_json::to_string(&payload)?)
            .await
    }
}

#[async_trait]
impl VendorLegEvents for KafkaVendorLegEvents {
    async fn leg_received(&self, leg: &LegRef) -> anyhow::Result<()> {
        // Named by the leg: a redelivered payment event announces the same leg
        // again, and that must be recognisable.
        let id = Uuid::new_v5(&leg.leg_id, topics::OMNIDELIV_VENDOR_LEG_RECEIVED.as_bytes());
        self.publish_received(leg, id).await
    }

    async fn leg_realerted(&self, leg: &LegRef) -> anyhow::Result<()> {
        // A new id each time. A reused one would be ignored as a repeat, and
        // with it the retry of a text that never went out. Engagement already
        // texts a leg only once per channel.
        self.publish_received(leg, Uuid::new_v4()).await
    }

    async fn leg_accepted(&self, leg: &LegRef, ready_in_minutes: i32) -> anyhow::Result<()> {
        self.emit(
            topics::OMNIDELIV_VENDOR_LEG_ACCEPTED,
            leg.vendor_id,
            Self::payload(leg, serde_json::json!({ "ready_in_minutes": ready_in_minutes })),
        )
        .await
    }

    async fn leg_rejected(&self, leg: &LegRef, reason: &str) -> anyhow::Result<()> {
        self.emit(
            topics::OMNIDELIV_VENDOR_LEG_REJECTED,
            leg.vendor_id,
            Self::payload(leg, serde_json::json!({ "reason": reason })),
        )
        .await
    }
}

/// Used when the broker is unreachable at startup — the same trade
/// `NoopOrderEvents` makes. A vendor whose tablet has to poll is better off than
/// a vendor who cannot be given an order at all, and the queue endpoint is the
/// record regardless of whether any message was delivered.
pub struct NoopVendorLegEvents;

#[async_trait]
impl VendorLegEvents for NoopVendorLegEvents {
    async fn leg_received(&self, _leg: &LegRef) -> anyhow::Result<()> {
        Ok(())
    }
    async fn leg_realerted(&self, _leg: &LegRef) -> anyhow::Result<()> {
        Ok(())
    }
    async fn leg_accepted(&self, _leg: &LegRef, _ready_in_minutes: i32) -> anyhow::Result<()> {
        Ok(())
    }
    async fn leg_rejected(&self, _leg: &LegRef, _reason: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::Vertical;

    fn leg_ref() -> LegRef {
        let mut l = VendorLeg::settle(Uuid::new_v4(), Uuid::new_v4(), 12_500, 1_500);
        l.order_id = Uuid::new_v4();
        LegRef::of(&l)
    }

    #[test]
    fn the_payload_carries_the_recipient() {
        // The vendor is who this message is for. Without it the message is
        // undeliverable and the partition key is meaningless.
        let l = leg_ref();
        let p = KafkaVendorLegEvents::payload(&l, serde_json::json!({}));

        assert_eq!(p["vendor_id"], serde_json::json!(l.vendor_id));
        assert!(!p["vendor_id"].is_null());
    }

    #[test]
    fn the_payload_carries_what_the_store_needs_to_act() {
        let l = leg_ref();
        let p = KafkaVendorLegEvents::payload(&l, serde_json::json!({}));

        assert_eq!(p["leg_id"], serde_json::json!(l.leg_id));
        assert_eq!(p["order_id"], serde_json::json!(l.order_id));
        assert_eq!(p["goods_subtotal_cents"], serde_json::json!(12_500));
        assert_eq!(p["status"], serde_json::json!("pending"));
    }

    #[test]
    fn the_payload_discloses_nothing_about_the_customer_or_the_money_split() {
        // A stall is told what it must make, not who ordered it, where it is
        // going, or what the platform's cut was.
        let l = leg_ref();
        let p = KafkaVendorLegEvents::payload(&l, serde_json::json!({}));

        for leaked in [
            "customer_id", "customer_name", "customer_phone",
            "delivery_lat", "delivery_lng", "delivery_note",
            "commission_cents", "payout_cents", "grand_total_cents",
        ] {
            assert!(p.get(leaked).is_none(), "payload leaked {leaked}");
        }
    }

    use super::super::test_broker::{id_of, without_id, Broker};

    /// A publisher whose vendor lookup fails, which must not cost the event.
    fn publisher(broker: &Broker) -> KafkaVendorLegEvents {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(100))
            .connect_lazy("postgres://nobody:nobody@127.0.0.1:1/none")
            .expect("lazy pool");
        KafkaVendorLegEvents::new(
            broker.producer(),
            Arc::new(crate::infrastructure::db::PgVendorRepository::new(pool)),
        )
    }

    fn sent(broker: &Broker, leg: &LegRef) -> Vec<serde_json::Value> {
        broker.read(topics::OMNIDELIV_VENDOR_LEG_RECEIVED).into_iter()
            .filter(|e| e["leg_id"] == serde_json::json!(leg.leg_id))
            .collect()
    }

    /// Checkout and a redelivered payment event both announce a new leg.
    #[tokio::test]
    async fn a_resent_leg_keeps_its_id_and_another_leg_gets_another() {
        let broker = Broker::new();
        let events = publisher(&broker);
        let (l, other) = (leg_ref(), leg_ref());

        events.leg_received(&l).await.unwrap();
        events.leg_received(&l).await.unwrap();
        events.leg_received(&other).await.unwrap();

        let first = sent(&broker, &l);
        assert_eq!(first.len(), 2);
        assert_eq!(id_of(&first[0]), id_of(&first[1]));
        assert_ne!(id_of(&first[0]), id_of(&sent(&broker, &other)[0]));
        assert_eq!(
            without_id(first[0].clone()),
            KafkaVendorLegEvents::payload(&l, serde_json::json!({})),
            "only the id is added",
        );
    }

    /// The sweep reminds on purpose. Engagement would drop a reminder that
    /// reused an id, and with it the retry of a text that never went out.
    #[tokio::test]
    async fn every_realert_is_an_event_of_its_own() {
        let broker = Broker::new();
        let events = publisher(&broker);
        let l = leg_ref();

        events.leg_received(&l).await.unwrap();
        events.leg_realerted(&l).await.unwrap();
        events.leg_realerted(&l).await.unwrap();

        let ids: std::collections::HashSet<Uuid> = sent(&broker, &l).iter().map(id_of).collect();
        assert_eq!(ids.len(), 3);
    }

    fn vendor(phone: Option<&str>, verified: bool) -> Vendor {
        let mut v = Vendor::new(
            Uuid::new_v4(), Vertical::Restaurant, "Kanto Freestyle".into(),
            "123 Mabini St".into(), 14.5995, 120.9842,
        );
        v.contact_phone = phone.map(str::to_owned);
        v.contact_phone_verified_at = verified.then(chrono::Utc::now);
        v
    }

    #[test]
    fn a_verified_phone_travels_with_the_received_event() {
        // Engagement may not read omnideliv's tables, so the number it alerts
        // has to be on the event.
        let e = received_extra(Some(&vendor(Some("+639171234567"), true)));

        assert_eq!(e["contact_phone"], serde_json::json!("+639171234567"));
        assert_eq!(e["contact_phone_verified"], serde_json::json!(true));
        assert_eq!(e["vendor_name"], serde_json::json!("Kanto Freestyle"));
    }

    #[test]
    fn an_unverified_phone_never_leaves_the_service() {
        // Not merely flagged unverified: a number nobody may send to has no
        // reason to be on the broker at all.
        let e = received_extra(Some(&vendor(Some("+639171234567"), false)));

        assert!(e.get("contact_phone").is_none(), "leaked an unverified phone: {e}");
        assert_eq!(e["contact_phone_verified"], serde_json::json!(false));
    }

    #[test]
    fn a_store_with_no_phone_still_gets_its_event() {
        let e = received_extra(Some(&vendor(None, false)));

        assert!(e.get("contact_phone").is_none());
        assert_eq!(e["contact_phone_verified"], serde_json::json!(false));
    }

    #[test]
    fn a_vendor_that_could_not_be_read_yields_the_event_as_it_was_before_0033() {
        // The queue is the record; losing the phone lookup must cost the text
        // message, never the event.
        assert_eq!(received_extra(None), serde_json::json!({}));
    }

    #[test]
    fn extra_fields_are_merged_without_displacing_the_base() {
        let l = leg_ref();
        let p = KafkaVendorLegEvents::payload(&l, serde_json::json!({ "ready_in_minutes": 20 }));

        assert_eq!(p["ready_in_minutes"], serde_json::json!(20));
        assert_eq!(p["leg_id"], serde_json::json!(l.leg_id), "base field survived the merge");
    }

    #[test]
    fn the_status_travels_with_the_leg_rather_than_being_implied_by_the_topic() {
        // A consumer that inferred status from the topic name would be wrong
        // the moment a message is redelivered out of order.
        let mut l = leg_ref();
        l.status = LegStatus::Accepted;
        let p = KafkaVendorLegEvents::payload(&l, serde_json::json!({}));

        assert_eq!(p["status"], serde_json::json!("accepted"));
    }

    #[test]
    fn a_leg_ref_preserves_the_legs_identity() {
        let mut l = VendorLeg::settle(Uuid::new_v4(), Uuid::new_v4(), 900, 1_000);
        l.order_id = Uuid::new_v4();
        let r = LegRef::of(&l);

        assert_eq!(r.leg_id, l.id);
        assert_eq!(r.order_id, l.order_id);
        assert_eq!(r.tenant_id, l.tenant_id);
        assert_eq!(r.vendor_id, l.vendor_id);
        assert_eq!(r.goods_subtotal_cents, 900);
    }
}
