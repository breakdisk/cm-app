//! PARTNER_STORE_UPDATED and PARTNER_JOB_CHANGED. Both handlers are safe to run
//! again: each write is guarded by the version it has already seen.

use std::sync::Arc;

use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::{PartnerJobChanged, PartnerStoreUpdated},
    retry::{Permanent, RetryPolicy},
    topics,
};
use serde::{de::DeserializeOwned, Serialize};

use super::StoreParcels;

fn parse<T: Serialize + DeserializeOwned>(json: serde_json::Value) -> anyhow::Result<Event<T>> {
    Ok(serde_json::from_value(json).map_err(|e| Permanent(e.into()))?)
}

pub async fn store_updated(stores: &StoreParcels, json: serde_json::Value) -> anyhow::Result<()> {
    let event: Event<PartnerStoreUpdated> = parse(json)?;
    anyhow::ensure!(event.tenant_id == event.data.tenant_id, Permanent(anyhow::anyhow!("tenant mismatch")));
    stores.apply_store_updated(&event.data).await
}

pub async fn job_changed(stores: &StoreParcels, json: serde_json::Value) -> anyhow::Result<()> {
    let event: Event<PartnerJobChanged> = parse(json)?;
    anyhow::ensure!(event.tenant_id == event.data.tenant_id, Permanent(anyhow::anyhow!("tenant mismatch")));
    stores.apply_job_changed(&event.data).await
}

/// Start both consumers and the sweeper for unpublished custody events.
pub fn spawn(brokers: &str, group_id: &str, stores: &Arc<StoreParcels>) -> anyhow::Result<()> {
    let consumer = |name: &str, topic: &str| {
        KafkaConsumer::new(brokers, &format!("{group_id}-{name}"), &[topic])
            .map(|c| c.with_retry(RetryPolicy::idempotent()))
    };

    let store_consumer = consumer("partner-store", topics::PARTNER_STORE_UPDATED)?;
    let s = Arc::clone(stores);
    tokio::spawn(async move {
        let run = store_consumer.run(move |_, json| {
            let s = Arc::clone(&s);
            async move { store_updated(&s, json).await }
        });
        if let Err(e) = run.await {
            tracing::error!("partner store consumer stopped: {e:#}");
        }
    });

    let job_consumer = consumer("partner-job", topics::PARTNER_JOB_CHANGED)?;
    let s = Arc::clone(stores);
    tokio::spawn(async move {
        let run = job_consumer.run(move |_, json| {
            let s = Arc::clone(&s);
            async move { job_changed(&s, json).await }
        });
        if let Err(e) = run.await {
            tracing::error!("partner job consumer stopped: {e:#}");
        }
    });

    let s = Arc::clone(stores);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            tick.tick().await;
            if let Err(e) = s.publish_pending(std::time::Duration::from_secs(5)).await {
                tracing::warn!("unpublished store parcel events remain: {e:#}");
            }
            if let Err(e) = s.purge_job_inbox().await {
                tracing::warn!("store job inbox not purged: {e:#}");
            }
        }
    });
    Ok(())
}
