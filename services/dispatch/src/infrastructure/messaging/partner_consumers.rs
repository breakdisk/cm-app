//! Consumers behind store delivery jobs: the store projection, custody scans
//! and how each rider's delivery ended. Each is safe to run again.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::{PartnerStoreUpdated, StoreParcelChanged},
    retry::{Permanent, RetryPolicy},
    topics::{
        DELIVERY_ATTEMPTED, DELIVERY_COMPLETED, DELIVERY_FAILED, PARTNER_STORE_UPDATED,
        STORE_PARCEL_CHANGED,
    },
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::sync::watch;
use uuid::Uuid;

use crate::application::services::PartnerDelivery;
use crate::infrastructure::db::{DeliveryOutcome, FailedAttempt, PgPartnerJobRepository};

const PARCEL_STATUSES: [&str; 10] = [
    "assigned", "in_transit", "received", "with_rider", "delivered", "failed", "return_pending",
    "returned", "missing", "damaged",
];

fn event<T: DeserializeOwned + Serialize>(json: serde_json::Value) -> anyhow::Result<Event<T>> {
    serde_json::from_value(json).map_err(|e| Permanent(e.into()).into())
}

pub async fn handle_store_updated(json: serde_json::Value, jobs: &PgPartnerJobRepository) -> anyhow::Result<()> {
    let e: Event<PartnerStoreUpdated> = event(json)?;
    if !jobs.upsert_store(&e.data).await? {
        tracing::debug!(carrier_id = %e.data.carrier_id, version = e.data.version, "older store update ignored");
    }
    Ok(())
}

pub async fn handle_parcel_changed(json: serde_json::Value, jobs: &PgPartnerJobRepository) -> anyhow::Result<()> {
    let e: Event<StoreParcelChanged> = event(json)?;
    if !PARCEL_STATUSES.contains(&e.data.status.as_str()) {
        return Err(Permanent(anyhow::anyhow!("unknown store parcel status {:?}", e.data.status)).into());
    }
    jobs.apply_parcel(&e.data).await?;
    Ok(())
}

/// What dispatch reads of a driver-ops outcome. A missing GPS fix is normal.
#[derive(Debug, Serialize, Deserialize)]
struct OutcomeData {
    #[serde(default)]
    task_id: Option<Uuid>,
    #[serde(default)]
    driver_id: Option<Uuid>,
    #[serde(default, alias = "reason_code")]
    reason: Option<String>,
    #[serde(default, alias = "gps_lat")]
    lat: Option<f64>,
    #[serde(default, alias = "gps_lng")]
    lng: Option<f64>,
    #[serde(default)]
    device_timestamp: Option<DateTime<Utc>>,
    #[serde(default)]
    failed_at: Option<DateTime<Utc>>,
}

pub async fn handle_delivery_outcome(
    topic: &str,
    json: serde_json::Value,
    jobs: &PgPartnerJobRepository,
) -> anyhow::Result<()> {
    let e: Event<OutcomeData> = event(json)?;
    let d = e.data;
    let (Some(task_id), Some(driver_id)) = (d.task_id, d.driver_id) else { return Ok(()) };
    let failure = (topic != DELIVERY_COMPLETED).then(|| FailedAttempt {
        reason: d.reason,
        gps: d.lat.zip(d.lng),
        at: d.device_timestamp.or(d.failed_at).unwrap_or(e.time),
    });
    jobs.apply_outcome(&DeliveryOutcome { tenant_id: e.tenant_id, task_id, driver_id, failure }).await?;
    Ok(())
}

/// One group per concern, so a stuck event in one does not hold the others.
pub async fn start_partner_consumer(
    brokers: &str,
    group: &str,
    topics: &[&str],
    delivery: Arc<PartnerDelivery>,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    // Safe to run again: versions, expected states and the cleared task id.
    let consumer = KafkaConsumer::new(brokers, group, topics)?.with_retry(RetryPolicy::idempotent());
    super::until_shutdown(shutdown, consumer.run(move |topic, json| {
        let delivery = Arc::clone(&delivery);
        async move {
            match topic.as_str() {
                PARTNER_STORE_UPDATED => handle_store_updated(json, &delivery.jobs).await?,
                STORE_PARCEL_CHANGED => handle_parcel_changed(json, &delivery.jobs).await?,
                DELIVERY_COMPLETED | DELIVERY_FAILED | DELIVERY_ATTEMPTED => {
                    handle_delivery_outcome(&topic, json, &delivery.jobs).await?;
                }
                other => return Err(Permanent(anyhow::anyhow!("unexpected topic {other}")).into()),
            }
            delivery.flush().await;
            Ok(())
        }
    }))
    .await
}
