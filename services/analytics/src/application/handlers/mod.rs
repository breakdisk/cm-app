/// Kafka consumers — append shipment lifecycle events to the analytics event store.
///
/// Events consumed:
///   shipment.created    → ShipmentEvent{type: "created"}
///   delivery.completed  → ShipmentEvent{type: "delivered", delivery_hours, on_time}
///   delivery.failed     → ShipmentEvent{type: "failed"}
///   shipment.cancelled  → ShipmentEvent{type: "cancelled"}
///   cod.collected       → update cod_amount_cents on existing delivered event
use std::sync::Arc;
use chrono::{DateTime, Utc};
use rdkafka::{
    consumer::{CommitMode, Consumer, StreamConsumer},
    Message,
};
use serde::Deserialize;
use uuid::Uuid;

use logisticos_events::topics;

use crate::domain::entities::ShipmentEvent;
use crate::infrastructure::db::AnalyticsDb;

/// The shared event envelope. A missing tenant reads as nil so it is skipped
/// the same way as an explicit nil one.
#[derive(Debug, Deserialize)]
struct Envelope {
    id:        Uuid,
    time:      DateTime<Utc>,
    #[serde(default)]
    tenant_id: Uuid,
    data:      serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct ShipmentCreated {
    shipment_id:  Uuid,
    service_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DeliveryCompleted {
    shipment_id:    Uuid,
    driver_id:      Option<Uuid>,
    #[serde(alias = "completed_at")]
    delivered_at:   Option<DateTime<Utc>>,
    /// Present if ETA was set and delivery was on time.
    on_time:        Option<bool>,
    delivery_hours: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct DeliveryFailed {
    shipment_id:  Uuid,
    driver_id:    Option<Uuid>,
    #[serde(alias = "failed_at")]
    attempted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
struct ShipmentCancelled {
    shipment_id: Uuid,
}

#[derive(Debug, Deserialize)]
struct CodCollected {
    shipment_id:  Uuid,
    amount_cents: i64,
}

pub async fn run_consumer(consumer: Arc<StreamConsumer>, db: Arc<AnalyticsDb>) {
    consumer
        .subscribe(&[
            topics::SHIPMENT_CREATED,
            topics::DELIVERY_COMPLETED,
            topics::DELIVERY_FAILED,
            topics::SHIPMENT_CANCELLED,
            topics::COD_COLLECTED,
        ])
        .expect("Analytics consumer subscription failed");

    loop {
        match consumer.recv().await {
            Ok(msg) => {
                if let Err(e) = handle(&db, msg.topic(), msg.payload().unwrap_or_default()).await {
                    tracing::warn!(
                        topic = msg.topic(),
                        offset = msg.offset(),
                        err = %e,
                        "Analytics event handler error"
                    );
                }
                consumer.commit_message(&msg, CommitMode::Async).ok();
            }
            Err(e) => {
                tracing::error!(err = %e, "Analytics Kafka recv error");
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }
    }
}

/// Records one message. Separate from the Kafka loop so it can be tested.
pub async fn handle(db: &AnalyticsDb, topic: &str, payload: &[u8]) -> anyhow::Result<()> {
    if payload.is_empty() {
        return Ok(()); // tombstone
    }
    let envelope: Envelope = serde_json::from_slice(payload)?;
    if envelope.tenant_id.is_nil() {
        tracing::warn!(topic, event_id = %envelope.id, "Event has no tenant; not recorded");
        return Ok(());
    }

    // The row takes the event's id, so a redelivery is not counted twice.
    let row = |shipment_id: Uuid, event_type: &str| ShipmentEvent {
        id:               envelope.id,
        tenant_id:        envelope.tenant_id,
        shipment_id,
        event_type:       event_type.into(),
        driver_id:        None,
        service_type:     None,
        cod_amount_cents: None,
        on_time:          None,
        delivery_hours:   None,
        occurred_at:      envelope.time,
    };
    let data = envelope.data.clone();

    let event = match topic {
        topics::SHIPMENT_CREATED => {
            let d: ShipmentCreated = serde_json::from_value(data)?;
            ShipmentEvent { service_type: d.service_type, ..row(d.shipment_id, "created") }
        }
        topics::DELIVERY_COMPLETED => {
            let d: DeliveryCompleted = serde_json::from_value(data)?;
            ShipmentEvent {
                driver_id:      d.driver_id,
                on_time:        d.on_time,
                delivery_hours: d.delivery_hours,
                occurred_at:    d.delivered_at.unwrap_or(envelope.time),
                ..row(d.shipment_id, "delivered")
            }
        }
        topics::DELIVERY_FAILED => {
            let d: DeliveryFailed = serde_json::from_value(data)?;
            ShipmentEvent {
                driver_id:   d.driver_id,
                on_time:     Some(false),
                occurred_at: d.attempted_at.unwrap_or(envelope.time),
                ..row(d.shipment_id, "failed")
            }
        }
        topics::SHIPMENT_CANCELLED => {
            let d: ShipmentCancelled = serde_json::from_value(data)?;
            row(d.shipment_id, "cancelled")
        }
        topics::COD_COLLECTED => {
            let d: CodCollected = serde_json::from_value(data)?;
            // Update the COD amount on the delivered event for this shipment.
            return db.update_cod_amount(envelope.tenant_id, d.shipment_id, d.amount_cents).await;
        }
        _ => return Ok(()),
    };

    db.insert_event(&event).await
}
