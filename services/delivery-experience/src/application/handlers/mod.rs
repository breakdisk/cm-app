/// Kafka event consumer — projects shipment lifecycle events into the tracking
/// read model.
///
///   logisticos.order.shipment.created        → create the TrackingRecord
///   logisticos.order.shipment.status_changed → the status (ADR-0023)
///   logisticos.order.shipment.confirmed      → Confirmed, before the first announcement
///   logisticos.order.shipment.cancelled      → Cancelled, and why
///   logisticos.dispatch.driver.assigned      → the driver
///   logisticos.driver.pickup.completed       → PickedUp, before the first announcement
///   logisticos.pod.pickup.captured           → the same
///   logisticos.driver.delivery.completed     → photo and recipient
///   logisticos.driver.delivery.failed        → why the attempt failed
///   logisticos.driver.job.dropped            → unassign the driver who left
///
/// All events arrive wrapped in Event<T> (CloudEvents envelope):
///   { "id":..., "source":..., "tenant_id":..., "time":..., "data": { ...payload... } }
/// tenant_id is read from the envelope root; the producer sets no headers.
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Deserialize};
use uuid::Uuid;

use logisticos_events::{
    consumer::KafkaConsumer,
    payloads::{JobDropped, ShipmentStatusChanged},
    retry::{Permanent, RetryPolicy},
    topics,
};
use logisticos_types::TenantId;

use crate::domain::entities::TrackingRecord;
use crate::domain::repositories::TrackingRepository;

// ---------------------------------------------------------------------------
// Inbound payload shapes (deserialized from Event<T>.data)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ShipmentCreated {
    shipment_id:         Uuid,
    /// The booking user — order-intake stamps `merchant_id = claims.user_id`
    /// for every caller. Becomes the tracking record's owner.
    merchant_id:         Uuid,
    origin_address:      String,
    destination_address: String,
    /// Canonical AWB assigned by order-intake (e.g. "CM-PH1-S0001234X").
    /// Use this as the tracking number; fall back to a computed value only for
    /// events emitted before the tracking_number field existed.
    #[serde(default)]
    tracking_number:     String,
}

#[derive(Debug, Deserialize)]
struct ShipmentConfirmed {
    shipment_id: Uuid,
}

#[derive(Debug, Deserialize)]
struct ShipmentCancelled {
    shipment_id: Uuid,
    reason:      Option<String>,
}

#[derive(Debug, Deserialize)]
struct DriverAssigned {
    shipment_id:            Uuid,
    driver_id:              Uuid,
    estimated_pickup_time:  Option<String>,
}

#[derive(Debug, Deserialize)]
struct PickupCompleted {
    shipment_id: Uuid,
    #[allow(dead_code)]
    driver_id:   Uuid,
}

/// POP submission from the pod service (`PickupCaptured`). This is the
/// authoritative chain-of-custody open — it fires even when driver-ops
/// `complete_task` is rejected (task not IN_PROGRESS) or the completeTask call
/// is dropped on a flaky network, so it must also advance the tracking record
/// to PickedUp. Only `shipment_id` is needed here.
#[derive(Debug, Deserialize)]
struct PickupCaptured {
    shipment_id: Uuid,
}

/// DELIVERY_COMPLETED is published by driver-ops as TaskCompleted.
/// Field aliases bridge the driver-ops naming to the tracking domain:
///   completed_at  → delivered_at
///   customer_name → recipient_name
#[derive(Debug, Deserialize)]
struct DeliveryCompleted {
    shipment_id:    Uuid,
    /// pod_id is optional — None for pickup tasks accidentally routed here or
    /// pre-POD legacy completions. Nil UUID stored when absent.
    #[serde(default)]
    pod_id:         Option<Uuid>,
    #[allow(dead_code)]
    driver_id:      Uuid,
    /// "delivered_at" from canonical DeliveryCompleted; "completed_at" from TaskCompleted.
    #[serde(alias = "completed_at")]
    delivered_at:   Option<String>,
    /// "recipient_name" from canonical DeliveryCompleted; "customer_name" from TaskCompleted.
    #[serde(alias = "customer_name")]
    recipient_name: Option<String>,
}

/// Mirrors the canonical `delivery.failed` payload. Fields the handler does
/// not currently branch on are still declared: serde would accept the event
/// without them, and the struct is the only written record of the contract.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeliveryFailed {
    shipment_id:            Uuid,
    reason:                 String,
    /// "attempted_at" from canonical; "failed_at" from TaskFailed (driver-ops).
    #[serde(alias = "failed_at")]
    attempted_at:           Option<String>,
    #[serde(default)]
    attempt_number:         u32,
    next_attempt_scheduled: Option<String>,
}

// ---------------------------------------------------------------------------
// Consumer
// ---------------------------------------------------------------------------

/// Every handler is a locked read-modify-write that sets the same values again,
/// so a repeat is safe (ADR-0020).
pub fn consumer(brokers: &str, group_id: &str) -> anyhow::Result<KafkaConsumer> {
    Ok(KafkaConsumer::new(brokers, group_id, &[
        topics::SHIPMENT_CREATED,
        topics::SHIPMENT_STATUS_CHANGED,
        topics::SHIPMENT_CONFIRMED,
        topics::SHIPMENT_CANCELLED,
        topics::DRIVER_ASSIGNED,
        topics::PICKUP_COMPLETED,
        topics::PICKUP_CAPTURED,
        topics::DELIVERY_COMPLETED,
        topics::DELIVERY_FAILED,
        topics::JOB_DROPPED,
    ])?
    .with_retry(RetryPolicy::idempotent()))
}

pub async fn run_consumer(consumer: KafkaConsumer, repo: Arc<dyn TrackingRepository>) -> anyhow::Result<()> {
    consumer
        .run(move |topic, json| {
            let repo = Arc::clone(&repo);
            async move { handle(&topic, &json, repo.as_ref()).await }
        })
        .await
}

/// Handle one event. An error no retry can fix is [`Permanent`].
pub async fn handle(
    topic: &str,
    envelope: &serde_json::Value,
    repo: &dyn TrackingRepository,
) -> anyhow::Result<()> {
    let tenant_id = envelope["tenant_id"]
        .as_str()
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or_else(|| permanent(format!("no tenant_id in the event on topic {topic}")))?;

    // Unwrap Event<T>.data; fall back to the whole envelope for forward-compat.
    let data = envelope.get("data").unwrap_or(envelope);

    match topic {
        topics::SHIPMENT_CREATED => {
            let evt: ShipmentCreated = decode(data)?;
            // Use the canonical AWB carried in the event. Fall back to a
            // position-derived stub only for legacy events without the field.
            let tracking_number = if evt.tracking_number.is_empty() {
                format!(
                    "CM-{}",
                    evt.shipment_id.to_string().replace('-', "")[..8].to_uppercase()
                )
            } else {
                evt.tracking_number
            };
            let record = TrackingRecord::new(
                evt.shipment_id,
                TenantId::from_uuid(tenant_id),
                tracking_number,
                evt.origin_address,
                evt.destination_address,
            )
            .with_owner(evt.merchant_id);
            repo.create(&record).await?;
        }

        topics::SHIPMENT_STATUS_CHANGED => {
            let change: ShipmentStatusChanged = decode(data)?;
            repo.announce(tenant_id, &change).await?;
        }

        topics::SHIPMENT_CONFIRMED => {
            let evt: ShipmentConfirmed = decode(data)?;
            change(repo, tenant_id, evt.shipment_id, TrackingRecord::confirm).await?;
        }

        topics::SHIPMENT_CANCELLED => {
            let evt: ShipmentCancelled = decode(data)?;
            change(repo, tenant_id, evt.shipment_id, |r| r.cancel(evt.reason.clone())).await?;
        }

        topics::DRIVER_ASSIGNED => {
            let evt: DriverAssigned = decode(data)?;
            let eta = parse_time(evt.estimated_pickup_time.as_deref());
            change(repo, tenant_id, evt.shipment_id, |r| {
                r.assign_driver(evt.driver_id, "Your driver".into(), "".into(), eta);
            })
            .await?;
        }

        topics::JOB_DROPPED => {
            let evt: JobDropped = decode(data)?;
            // One unknown shipment must not leave the driver on the others.
            let mut unknown = None;
            for shipment_id in evt.shipment_ids {
                let dropped = change(repo, tenant_id, shipment_id, |r| {
                    // Only the driver who left. A redelivered or late event must
                    // not clear whoever has been assigned since.
                    if r.driver_id == Some(evt.driver_id) {
                        r.unassign_driver();
                    }
                })
                .await;
                match dropped {
                    Err(e) if Permanent::is(&e) => unknown = Some(e),
                    other => other?,
                }
            }
            if let Some(e) = unknown {
                return Err(e);
            }
        }

        // The proof of pickup is the authoritative custody-open; it arrives
        // even when driver-ops refused the task completion.
        topics::PICKUP_COMPLETED => {
            let evt: PickupCompleted = decode(data)?;
            change(repo, tenant_id, evt.shipment_id, TrackingRecord::picked_up).await?;
        }

        topics::PICKUP_CAPTURED => {
            let evt: PickupCaptured = decode(data)?;
            change(repo, tenant_id, evt.shipment_id, TrackingRecord::picked_up).await?;
        }

        topics::DELIVERY_COMPLETED => {
            let evt: DeliveryCompleted = decode(data)?;
            let delivered_at = parse_time(evt.delivered_at.as_deref());
            change(repo, tenant_id, evt.shipment_id, |r| {
                r.delivery_completed(evt.pod_id, evt.recipient_name.clone(), delivered_at);
            })
            .await?;
        }

        topics::DELIVERY_FAILED => {
            let evt: DeliveryFailed = decode(data)?;
            let next = parse_time(evt.next_attempt_scheduled.as_deref());
            change(repo, tenant_id, evt.shipment_id, |r| {
                r.mark_failed(evt.reason.clone(), evt.attempt_number, next);
            })
            .await?;
        }

        other => {
            tracing::debug!(topic = other, "Tracking consumer: unhandled topic");
        }
    }

    Ok(())
}

fn permanent(message: String) -> anyhow::Error {
    Permanent(anyhow::anyhow!(message)).into()
}

fn decode<T: DeserializeOwned>(data: &serde_json::Value) -> anyhow::Result<T> {
    T::deserialize(data).map_err(|e| Permanent(e.into()).into())
}

fn parse_time(text: Option<&str>) -> Option<DateTime<Utc>> {
    text.and_then(|s| s.parse().ok())
}

/// Change the tenant's own record. A shipment it does not have is permanent:
/// this consumer cannot create it while it waits on this event.
async fn change(
    repo: &dyn TrackingRepository,
    tenant_id: Uuid,
    shipment_id: Uuid,
    mut apply: impl FnMut(&mut TrackingRecord) + Send,
) -> anyhow::Result<()> {
    let mut ours = false;
    repo.update(shipment_id, &mut |record| {
        if record.tenant_id.inner() == tenant_id {
            ours = true;
            apply(record);
        }
    })
    .await?;
    if ours {
        Ok(())
    } else {
        Err(permanent(format!("no tracking record for shipment {shipment_id} in tenant {tenant_id}")))
    }
}
