//! Consumes driver-ops' `logisticos.driver.pickup.completed` and
//! `logisticos.driver.delivery.completed` and turns them into marketplace
//! booking transitions.
//!
//! The topics carry every shipment's task completions; a booking is matched by
//! `shipment_id` (see `MarketplaceService::apply_driver_event`) and everything
//! else is acknowledged without a write.
//!
//! Outcomes:
//! * undecodable payload -> `Permanent` (straight to the dead-letter topic);
//! * not a marketplace shipment, already applied, or kept as evidence -> `Ok`;
//! * database error or a lost compare-and-set -> `Err`, retried by
//!   `RetryPolicy::idempotent` (a redelivered event changes nothing).
//!
//! Late evidence is never dead-lettered: it is `Ok`.

use std::sync::Arc;

use anyhow::Context;
use logisticos_events::{
    consumer::KafkaConsumer,
    payloads::TaskCompleted,
    retry::{Permanent, RetryPolicy},
    topics::{DELIVERY_COMPLETED, PICKUP_COMPLETED},
};

use crate::application::services::{DriverEventKind, MarketplaceService};

pub async fn start_booking_task_consumer(
    brokers: &str,
    group_id: &str,
    svc: Arc<MarketplaceService>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(
        brokers,
        &format!("{group_id}-booking-tasks"),
        &[PICKUP_COMPLETED, DELIVERY_COMPLETED],
    )?
    // Safe to run again: the transition is a compare-and-set on the status it
    // read, and a redelivery of an applied event is a no-op.
    .with_retry(RetryPolicy::idempotent());

    consumer
        .run(move |topic, json| {
            let svc = Arc::clone(&svc);
            async move { handle(&svc, &topic, json).await }
        })
        .await
}

pub(crate) async fn handle(
    svc: &MarketplaceService,
    topic: &str,
    json: serde_json::Value,
) -> anyhow::Result<()> {
    let kind = match topic {
        PICKUP_COMPLETED   => DriverEventKind::Pickup,
        DELIVERY_COMPLETED => DriverEventKind::Delivery,
        _ => return Ok(()),
    };
    // Events are enveloped; tolerate a bare payload.
    let data = json.get("data").cloned().unwrap_or(json);
    let ev: TaskCompleted = serde_json::from_value(data)
        .context("failed to deserialize driver task-completed event")
        .map_err(Permanent)?;

    let outcome = svc.apply_driver_event(kind, &ev).await?;
    tracing::debug!(shipment_id = %ev.shipment_id, ?kind, ?outcome, "booking driver event handled");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{noop_kafka, Market};

    fn svc() -> MarketplaceService {
        MarketplaceService::new(
            Arc::new(Market::default()), noop_kafka(), crate::test_support::open_gate(),
        )
    }

    #[tokio::test]
    async fn an_undecodable_payload_is_dead_lettered_not_retried() {
        let err = handle(&svc(), PICKUP_COMPLETED, serde_json::json!({"data": {"shipment_id": "nope"}}))
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<Permanent>().is_some(), "{err:#}");
    }

    #[tokio::test]
    async fn an_event_for_an_ordinary_shipment_is_acknowledged() {
        let data = serde_json::json!({
            "task_id": uuid::Uuid::new_v4(), "driver_id": uuid::Uuid::new_v4(),
            "shipment_id": uuid::Uuid::new_v4(), "tenant_id": uuid::Uuid::new_v4(),
            "completed_at": "2026-12-21T10:00:00Z", "customer_name": "ignored",
        });
        handle(&svc(), DELIVERY_COMPLETED, serde_json::json!({"data": data})).await.unwrap();
        handle(&svc(), PICKUP_COMPLETED, data).await.unwrap(); // bare payload also decodes
    }
}
