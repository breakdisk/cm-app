//! Keeps the store projection, and ends the first driver's delivery leg when
//! the hub scans the parcel in (`hub.piece.scanned_inbound`).
//!
//! Both handlers are safe to repeat (ADR-0020): a store update applies only if
//! newer, and a leg that is already ended is not touched again.

use std::sync::Arc;

use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::{PartnerStoreUpdated, PieceScannedInbound},
    retry::{Permanent, RetryPolicy},
    topics,
};
use chrono::{DateTime, Duration, Utc};
use serde::{de::DeserializeOwned, Serialize};
use tokio::sync::watch;

use crate::infrastructure::db::PgHubDropStore;
use crate::infrastructure::external::FcmClient;

fn decode<T: Serialize + DeserializeOwned>(json: serde_json::Value) -> anyhow::Result<Event<T>> {
    serde_json::from_value(json).map_err(|e| Permanent(e.into()).into())
}

pub async fn handle_store_updated(json: serde_json::Value, store: &PgHubDropStore) -> anyhow::Result<()> {
    let event: Event<PartnerStoreUpdated> = decode(json)?;
    let s = event.data;
    if event.tenant_id.is_nil() || event.tenant_id != s.tenant_id {
        tracing::warn!(carrier_id = %s.carrier_id, "store update without a matching tenant - skipped");
        return Ok(());
    }
    store.upsert_store(s.tenant_id, s.carrier_id, &s.status, s.version, s.updated_at).await
}

/// When the parcel was scanned: the scanner's clock, unless it runs ahead of the
/// publish time or is over a week behind it.
fn scanned_at(published: DateTime<Utc>, device: Option<&str>) -> DateTime<Utc> {
    device
        .and_then(|d| DateTime::parse_from_rfc3339(d).ok())
        .map(|d| d.with_timezone(&Utc))
        .filter(|d| *d <= published && *d >= published - Duration::days(7))
        .unwrap_or(published)
}

pub async fn handle_hub_scan(
    json: serde_json::Value,
    store: &PgHubDropStore,
    fcm: Option<&Arc<FcmClient>>,
) -> anyhow::Result<()> {
    let event: Event<PieceScannedInbound> = decode(json)?;
    let (tenant_id, shipment_id) = (event.tenant_id, event.data.shipment_id);
    if tenant_id.is_nil() {
        tracing::warn!(%shipment_id, "hub scan without a tenant - skipped");
        return Ok(());
    }
    let at = scanned_at(event.time, event.data.device_timestamp.as_deref());
    store.record_scan(tenant_id, shipment_id, at).await?;
    for task in store.close(tenant_id, shipment_id).await? {
        tracing::info!(task_id = %task.task_id, %shipment_id, "Delivery leg handed to the hub");
        if let Some(fcm) = fcm {
            // `dispatch_message` makes the app refresh its task list.
            let what = task.tracking_number.filter(|t| !t.is_empty()).unwrap_or_else(|| "The parcel".into());
            let data = serde_json::json!({
                "type":  "dispatch_message",
                "title": "Parcel received at the hub",
                "body":  format!("{what} is at the hub. Its delivery is off your list."),
            });
            let fcm = Arc::clone(fcm);
            let user = task.driver_user_id;
            tokio::spawn(async move { fcm.notify_data(user, &data).await });
        }
    }
    Ok(())
}

pub async fn start_hub_drop_consumer(
    brokers: &str,
    group_id: &str,
    store: PgHubDropStore,
    fcm: Option<Arc<FcmClient>>,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(
        brokers,
        &format!("{group_id}-hub-drop"),
        &[topics::PARTNER_STORE_UPDATED, topics::HUB_PIECE_SCANNED_INBOUND],
    )?
    .with_retry(RetryPolicy::idempotent());

    let run = consumer.run(move |topic, json| {
        let store = store.clone();
        let fcm = fcm.clone();
        async move {
            if topic == topics::PARTNER_STORE_UPDATED {
                handle_store_updated(json, &store).await
            } else {
                handle_hub_scan(json, &store, fcm.as_ref()).await
            }
        }
    });

    // An event cut off here is uncommitted, and safe to run again.
    tokio::select! {
        r = run => r,
        _ = shutdown.wait_for(|stop| *stop) => Ok(()),
    }
}
