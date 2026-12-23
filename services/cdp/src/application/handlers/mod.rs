/// Kafka event handlers — consume domain events and project them into the CDP profile store.
///
/// Subscriptions:
///   logisticos.order.shipment.created       → ShipmentCreated      → upsert profile, record event
///   logisticos.driver.delivery.completed    → DeliveryCompleted    → record event, update counters
///   logisticos.driver.delivery.failed       → DeliveryFailed       → record event, update counters
///   logisticos.payments.cod.collected       → CodCollected         → record event, update COD total
///   logisticos.support.ticket.opened        → SupportTicketOpened  → record event on profile
///   logisticos.support.ticket.closed        → SupportTicketClosed  → record event on profile
use std::sync::Arc;
use chrono::{DateTime, Utc};
use rdkafka::{
    consumer::{CommitMode, Consumer, StreamConsumer},
    Message,
};
use serde::Deserialize;
use uuid::Uuid;

use logisticos_errors::AppError;
use logisticos_events::topics;
use logisticos_types::TenantId;

use crate::application::services::{ProfileService, RecordEventCommand, UpsertProfileCommand};
use crate::domain::entities::{CustomerProfile, EventType, ProfileType};
use crate::domain::repositories::ProfileFilter;

// ---------------------------------------------------------------------------
// Inbound payload shapes (mirrors libs/events/src/payloads.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ShipmentCreatedPayload {
    merchant_id:          Uuid,
    customer_id:          Uuid,
    customer_name:        String,
    customer_phone:       String,
    #[serde(default)]
    customer_email:       String,
    destination_address:  String,
    // Sender identity — populated when the merchant portal sends sender fields.
    #[serde(default)]
    sender_name:          Option<String>,
    #[serde(default)]
    sender_phone:         Option<String>,
    #[serde(default)]
    sender_email:         Option<String>,
}

#[derive(Debug, Deserialize)]
struct DeliveryCompletedPayload {
    shipment_id:  Uuid,
    #[serde(default)]
    customer_id:  Option<Uuid>,
    #[serde(default)]
    customer_phone: String,
    #[serde(default)]
    driver_id:    Option<Uuid>,
    #[serde(alias = "completed_at")]
    delivered_at: String,
}

#[derive(Debug, Deserialize)]
struct DeliveryFailedPayload {
    shipment_id:    Uuid,
    #[serde(default)]
    customer_id:    Option<Uuid>,
    #[serde(default)]
    customer_phone: String,
    #[serde(default)]
    reason:         String,
    #[serde(alias = "failed_at")]
    attempted_at:   String,
    /// driver-ops does not send one.
    #[serde(default)]
    attempt_number: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct CodCollectedPayload {
    shipment_id:    Uuid,
    #[serde(default)]
    customer_id:    Option<Uuid>,
    amount_cents:   i64,
    /// payments does not send one.
    #[serde(default)]
    collected_at:   Option<String>,
}

#[derive(Debug, Deserialize)]
struct SupportTicketPayload {
    ticket_id:   Uuid,
    customer_id: Uuid,
    #[serde(default)]
    opened_at:   Option<String>,
    #[serde(default)]
    closed_at:   Option<String>,
}

// ---------------------------------------------------------------------------
// Handler entry point — runs as a long-lived Tokio task.
// ---------------------------------------------------------------------------

pub async fn run_consumer(consumer: Arc<StreamConsumer>, svc: Arc<ProfileService>) {
    consumer
        .subscribe(&[
            topics::SHIPMENT_CREATED,
            topics::DELIVERY_COMPLETED,
            topics::DELIVERY_FAILED,
            topics::COD_COLLECTED,
            topics::SUPPORT_TICKET_OPENED,
            topics::SUPPORT_TICKET_CLOSED,
        ])
        .expect("CDP consumer subscription failed");

    loop {
        match consumer.recv().await {
            Ok(msg) => {
                if let Err(e) = handle_message(msg.topic(), msg.payload().unwrap_or_default(), &svc).await {
                    tracing::warn!(
                        topic = msg.topic(),
                        offset = msg.offset(),
                        err = %e,
                        "CDP event handler error"
                    );
                }
                // At-least-once: commit after processing (even on error to avoid poison pill).
                consumer.commit_message(&msg, CommitMode::Async).ok();
            }
            Err(e) => {
                tracing::error!(err = %e, "Kafka recv error in CDP consumer");
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }
    }
}

async fn receiver_by_phone(
    svc: &ProfileService,
    tenant_id: &TenantId,
    phone: &str,
) -> anyhow::Result<Option<CustomerProfile>> {
    if phone.is_empty() {
        return Ok(None);
    }
    let found = svc
        .list(
            tenant_id,
            ProfileFilter {
                phone: Some(phone.to_owned()),
                profile_type: Some("receiver".to_string()),
                limit: 1,
                ..Default::default()
            },
        )
        .await?;
    Ok(found.into_iter().next())
}

/// The existing profile a delivery outcome belongs to. An outcome never creates
/// one: `customer_id` is new for every shipment, so a returning customer is only
/// found by phone.
async fn outcome_profile(
    svc: &ProfileService,
    tenant_id: &TenantId,
    phone: &str,
    customer_id: Option<Uuid>,
) -> anyhow::Result<Option<CustomerProfile>> {
    if let Some(profile) = receiver_by_phone(svc, tenant_id, phone).await? {
        return Ok(Some(profile));
    }
    let Some(id) = customer_id else { return Ok(None) };
    match svc.get_by_external_id(tenant_id, id).await {
        Ok(profile) => Ok(Some(profile)),
        Err(AppError::NotFound { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A redelivered event must not move the profile's counters again.
async fn record_once(
    svc: &ProfileService,
    profile: &CustomerProfile,
    cmd: RecordEventCommand,
) -> anyhow::Result<()> {
    let seen = profile.recent_events.iter().any(|e| {
        e.event_type == cmd.event_type
            && e.shipment_id == cmd.shipment_id
            && e.occurred_at == cmd.occurred_at
    });
    if !seen {
        svc.record_event(cmd).await?;
    }
    Ok(())
}

async fn handle_message(
    topic: &str,
    payload: &[u8],
    svc: &ProfileService,
) -> anyhow::Result<()> {
    if payload.is_empty() {
        return Ok(()); // tombstone / null payload — skip
    }

    // Parse the CloudEvents-style envelope: { id, source, event_type, time, tenant_id, data: T }.
    // Publishers do NOT set rdkafka headers — tenant_id lives inside the JSON envelope.
    let raw: serde_json::Value = serde_json::from_slice(payload)?;
    let tenant_id = raw["tenant_id"]
        .as_str()
        .and_then(|s| s.parse::<Uuid>().ok())
        .map(TenantId::from_uuid)
        .ok_or_else(|| anyhow::anyhow!("Missing tenant_id in event envelope on topic {}", topic))?;
    // Inner payload is always under the "data" key; fall back to root for legacy events.
    let data_val = raw.get("data").unwrap_or(&raw);

    match topic {
        topics::SHIPMENT_CREATED => {
            let data: ShipmentCreatedPayload = serde_json::from_value(data_val.clone())?;

            // Dedup receiver by phone so the same consignee across multiple
            // bookings converges to one profile rather than creating a new
            // UUID-keyed profile per shipment.
            let receiver_external_id = receiver_by_phone(svc, &tenant_id, &data.customer_phone)
                .await?
                .map_or(data.customer_id, |p| p.external_customer_id);

            // 1. Upsert receiver profile.
            svc.upsert(
                &tenant_id,
                UpsertProfileCommand {
                    external_customer_id: receiver_external_id,
                    name:  Some(data.customer_name.clone()).filter(|s| !s.is_empty()),
                    email: Some(data.customer_email.clone()).filter(|s| !s.is_empty()),
                    phone: Some(data.customer_phone.clone()).filter(|s| !s.is_empty()),
                    profile_type: Some(ProfileType::Receiver),
                },
            )
            .await?;

            // 2. Record the shipment booking event on the deduplicated receiver profile.
            svc.record_event(RecordEventCommand {
                tenant_id: tenant_id.clone(),
                external_customer_id: receiver_external_id,
                event_type: EventType::ShipmentCreated,
                shipment_id: None,
                metadata: serde_json::json!({
                    "merchant_id": data.merchant_id,
                    "destination_address": data.destination_address,
                }),
                occurred_at: Utc::now(),
            })
            .await?;

            // 3. Upsert sender profile when sender identity is present.
            //    Dedup by phone: reuse the existing Sender profile if one exists
            //    with the same phone under this tenant, otherwise create a new one.
            if let Some(ref sender_phone) = data.sender_phone {
                if !sender_phone.is_empty() {
                    let existing = svc
                        .list(
                            &tenant_id,
                            ProfileFilter {
                                phone: Some(sender_phone.clone()),
                                profile_type: Some("sender".to_string()),
                                limit: 1,
                                ..Default::default()
                            },
                        )
                        .await?;

                    let sender_external_id = existing
                        .first()
                        .map(|s| s.external_customer_id)
                        .unwrap_or_else(Uuid::new_v4);

                    svc.upsert(
                        &tenant_id,
                        UpsertProfileCommand {
                            external_customer_id: sender_external_id,
                            name:  data.sender_name.clone().filter(|s| !s.is_empty()),
                            email: data.sender_email.clone().filter(|s| !s.is_empty()),
                            phone: Some(sender_phone.clone()),
                            profile_type: Some(ProfileType::Sender),
                        },
                    )
                    .await?;
                }
            }
        }
        topics::DELIVERY_COMPLETED => {
            let data: DeliveryCompletedPayload = serde_json::from_value(data_val.clone())?;
            let occurred_at = data
                .delivered_at
                .parse::<DateTime<Utc>>()
                .unwrap_or_else(|_| Utc::now());
            let Some(profile) =
                outcome_profile(svc, &tenant_id, &data.customer_phone, data.customer_id).await?
            else {
                tracing::debug!(topic, shipment_id = %data.shipment_id, "No profile for delivery outcome; not recorded");
                return Ok(());
            };
            record_once(svc, &profile, RecordEventCommand {
                tenant_id,
                external_customer_id: profile.external_customer_id,
                event_type: EventType::DeliveryCompleted,
                shipment_id: Some(data.shipment_id),
                metadata: serde_json::json!({
                    "driver_id": data.driver_id,
                    "delivered_at": data.delivered_at,
                }),
                occurred_at,
            })
            .await?;
        }
        topics::DELIVERY_FAILED => {
            let data: DeliveryFailedPayload = serde_json::from_value(data_val.clone())?;
            let occurred_at = data
                .attempted_at
                .parse::<DateTime<Utc>>()
                .unwrap_or_else(|_| Utc::now());
            let Some(profile) =
                outcome_profile(svc, &tenant_id, &data.customer_phone, data.customer_id).await?
            else {
                tracing::debug!(topic, shipment_id = %data.shipment_id, "No profile for delivery outcome; not recorded");
                return Ok(());
            };
            record_once(svc, &profile, RecordEventCommand {
                tenant_id,
                external_customer_id: profile.external_customer_id,
                event_type: EventType::DeliveryFailed,
                shipment_id: Some(data.shipment_id),
                metadata: serde_json::json!({
                    "reason": data.reason,
                    "attempt_number": data.attempt_number,
                }),
                occurred_at,
            })
            .await?;
        }
        topics::COD_COLLECTED => {
            let data: CodCollectedPayload = serde_json::from_value(data_val.clone())?;
            let occurred_at = data
                .collected_at
                .as_deref()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                .unwrap_or_else(Utc::now);
            let Some(external_customer_id) = data.customer_id else {
                // The shipment id as a stand-in would create a profile per shipment.
                tracing::debug!(topic, shipment_id = %data.shipment_id, "Event has no customer_id; not recorded");
                return Ok(());
            };
            svc.record_event(RecordEventCommand {
                tenant_id,
                external_customer_id,
                event_type: EventType::CodPaid,
                shipment_id: Some(data.shipment_id),
                metadata: serde_json::json!({
                    "amount_cents": data.amount_cents,
                }),
                occurred_at,
            })
            .await?;
        }
        topics::SUPPORT_TICKET_OPENED => {
            let data: SupportTicketPayload = serde_json::from_value(data_val.clone())?;
            let occurred_at = data.opened_at
                .as_deref()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                .unwrap_or_else(Utc::now);
            svc.record_event(RecordEventCommand {
                tenant_id,
                external_customer_id: data.customer_id,
                event_type: EventType::SupportTicketOpened,
                shipment_id: None,
                metadata: serde_json::json!({ "ticket_id": data.ticket_id }),
                occurred_at,
            })
            .await?;
        }
        topics::SUPPORT_TICKET_CLOSED => {
            let data: SupportTicketPayload = serde_json::from_value(data_val.clone())?;
            let occurred_at = data.closed_at
                .as_deref()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                .unwrap_or_else(Utc::now);
            svc.record_event(RecordEventCommand {
                tenant_id,
                external_customer_id: data.customer_id,
                event_type: EventType::SupportTicketClosed,
                shipment_id: None,
                metadata: serde_json::json!({ "ticket_id": data.ticket_id }),
                occurred_at,
            })
            .await?;
        }
        other => {
            tracing::debug!(topic = other, "CDP consumer: unhandled topic");
        }
    }

    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use async_trait::async_trait;

    use crate::domain::entities::CustomerId;
    use crate::domain::repositories::CustomerProfileRepository;

    const COMPLETED: &str = include_str!("../../../../../libs/events/fixtures/delivery.completed.json");
    const FAILED: &str = include_str!("../../../../../libs/events/fixtures/delivery.failed.json");

    #[derive(Default)]
    struct Profiles(Mutex<Vec<CustomerProfile>>);

    #[async_trait]
    impl CustomerProfileRepository for Profiles {
        async fn find_by_id(&self, _: &CustomerId) -> anyhow::Result<Option<CustomerProfile>> { Ok(None) }
        async fn find_by_external_id(&self, tenant: &TenantId, id: Uuid) -> anyhow::Result<Option<CustomerProfile>> {
            Ok(self.0.lock().unwrap().iter()
                .find(|p| p.tenant_id.inner() == tenant.inner() && p.external_customer_id == id)
                .cloned())
        }
        async fn find_by_email(&self, _: &TenantId, _: &str) -> anyhow::Result<Option<CustomerProfile>> { Ok(None) }
        async fn save(&self, profile: &CustomerProfile) -> anyhow::Result<()> {
            let mut all = self.0.lock().unwrap();
            match all.iter_mut().find(|p| p.id.inner() == profile.id.inner()) {
                Some(p) => *p = profile.clone(),
                None => all.push(profile.clone()),
            }
            Ok(())
        }
        async fn list(&self, tenant: &TenantId, f: &ProfileFilter) -> anyhow::Result<Vec<CustomerProfile>> {
            Ok(self.0.lock().unwrap().iter()
                .filter(|p| p.tenant_id.inner() == tenant.inner())
                .filter(|p| f.phone.is_none() || p.phone == f.phone)
                .filter(|p| f.profile_type.as_deref().is_none_or(|t| {
                    t == "receiver" && p.profile_type == ProfileType::Receiver
                }))
                .cloned()
                .collect())
        }
        async fn top_by_clv(&self, _: &TenantId, _: i64) -> anyhow::Result<Vec<CustomerProfile>> { Ok(vec![]) }
        async fn count(&self, _: &TenantId) -> anyhow::Result<i64> { Ok(0) }
    }

    const CUSTOMER: &str = "66666666-6666-4666-8666-666666666666";
    const PHONE: &str = "+630000000000";

    #[derive(Default)]
    struct Cdp(Arc<Profiles>);

    impl Cdp {
        async fn send(&self, topic: &str, payload: &[u8]) {
            let svc = ProfileService::new(self.0.clone());
            handle_message(topic, payload, &svc).await.expect("handled");
        }

        /// A shipment.created as order-intake sends it: a new customer_id per shipment.
        async fn book(&self, tenant: &str, customer_id: &str, phone: &str) {
            let payload = serde_json::to_vec(&serde_json::json!({
                "tenant_id": tenant,
                "data": {
                    "merchant_id": Uuid::new_v4(),
                    "customer_id": customer_id,
                    "customer_name": "Sample Recipient",
                    "customer_phone": phone,
                    "destination_address": "City, Province",
                },
            }))
            .unwrap();
            self.send(topics::SHIPMENT_CREATED, &payload).await;
        }

        fn profiles(&self) -> Vec<CustomerProfile> {
            self.0 .0.lock().unwrap().clone()
        }
    }

    fn outcomes(p: &CustomerProfile) -> usize {
        p.recent_events
            .iter()
            .filter(|e| matches!(e.event_type, EventType::DeliveryCompleted | EventType::DeliveryFailed))
            .count()
    }

    fn tenant_of(fixture: &str) -> String {
        let v: serde_json::Value = serde_json::from_str(fixture).unwrap();
        v["tenant_id"].as_str().unwrap().to_owned()
    }

    fn fixture_without_customer(fixture: &str) -> Vec<u8> {
        let mut v: serde_json::Value = serde_json::from_str(fixture).unwrap();
        v["data"]["customer_id"] = serde_json::Value::Null;
        serde_json::to_vec(&v).unwrap()
    }

    fn assert_recorded(profiles: &[CustomerProfile], event_type: EventType, at: &str) {
        assert_eq!(profiles.len(), 1);
        let events: Vec<_> = profiles[0]
            .recent_events
            .iter()
            .filter(|e| e.event_type == event_type)
            .collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].occurred_at, at.parse::<DateTime<Utc>>().unwrap());
    }

    #[tokio::test]
    async fn a_returning_customer_gets_the_outcome_on_the_first_profile() {
        let cdp = Cdp::default();
        let first = Uuid::new_v4().to_string();
        cdp.book(&tenant_of(COMPLETED), &first, PHONE).await;
        cdp.book(&tenant_of(COMPLETED), CUSTOMER, PHONE).await;

        cdp.send(topics::DELIVERY_COMPLETED, COMPLETED.as_bytes()).await;

        let p = cdp.profiles();
        assert_recorded(&p, EventType::DeliveryCompleted, "2026-01-15T08:30:00Z");
        assert_eq!(p[0].external_customer_id.to_string(), first);
    }

    #[tokio::test]
    async fn an_unknown_phone_falls_back_to_the_customer_id() {
        let cdp = Cdp::default();
        cdp.book(&tenant_of(FAILED), CUSTOMER, "").await;

        cdp.send(topics::DELIVERY_FAILED, FAILED.as_bytes()).await;

        assert_recorded(&cdp.profiles(), EventType::DeliveryFailed, "2026-01-15T07:10:00Z");
    }

    #[tokio::test]
    async fn a_delivery_outcome_never_creates_a_profile() {
        for (topic, fixture) in [
            (topics::DELIVERY_COMPLETED, COMPLETED),
            (topics::DELIVERY_FAILED, FAILED),
        ] {
            let cdp = Cdp::default();
            cdp.send(topic, fixture.as_bytes()).await;
            cdp.send(topic, &fixture_without_customer(fixture)).await;
            assert!(cdp.profiles().is_empty());
        }
    }

    #[tokio::test]
    async fn another_tenants_profile_with_the_same_phone_is_untouched() {
        let cdp = Cdp::default();
        cdp.book(&Uuid::new_v4().to_string(), CUSTOMER, PHONE).await;

        cdp.send(topics::DELIVERY_COMPLETED, COMPLETED.as_bytes()).await;

        let p = cdp.profiles();
        assert_eq!(p.len(), 1);
        assert_eq!(outcomes(&p[0]), 0);
    }

    #[tokio::test]
    async fn the_same_outcome_twice_counts_once() {
        let cdp = Cdp::default();
        cdp.book(&tenant_of(COMPLETED), CUSTOMER, PHONE).await;
        for _ in 0..2 {
            cdp.send(topics::DELIVERY_COMPLETED, COMPLETED.as_bytes()).await;
            cdp.send(topics::DELIVERY_FAILED, FAILED.as_bytes()).await;
        }
        let p = cdp.profiles();
        assert_eq!((p[0].successful_deliveries, p[0].failed_deliveries), (1, 1));
        assert_eq!(outcomes(&p[0]), 2);
    }

    #[tokio::test]
    async fn two_different_failed_attempts_count_twice() {
        let cdp = Cdp::default();
        cdp.book(&tenant_of(FAILED), CUSTOMER, PHONE).await;
        cdp.send(topics::DELIVERY_FAILED, FAILED.as_bytes()).await;
        let second = FAILED.replace("2026-01-15T07:10:00Z", "2026-01-15T09:45:00Z");
        cdp.send(topics::DELIVERY_FAILED, second.as_bytes()).await;
        assert_eq!(cdp.profiles()[0].failed_deliveries, 2);
    }

    #[tokio::test]
    async fn cod_collected_as_payments_sends_it_creates_no_profile() {
        let payload = serde_json::to_vec(&serde_json::json!({
            "tenant_id": Uuid::new_v4(),
            "data": {
                "cod_id": Uuid::new_v4(),
                "shipment_id": Uuid::new_v4(),
                "amount_cents": 125_000,
            },
        }))
        .unwrap();
        let cdp = Cdp::default();
        cdp.send(topics::COD_COLLECTED, &payload).await;
        assert!(cdp.profiles().is_empty());
    }
}
