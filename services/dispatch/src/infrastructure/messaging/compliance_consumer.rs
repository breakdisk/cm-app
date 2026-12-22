//! Consumes `compliance.status_changed` for drivers into the Redis cache the
//! assignment gate reads.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use logisticos_events::{
    consumer::KafkaConsumer,
    retry::{Permanent, RetryPolicy},
};
use tokio::sync::{watch, Mutex};
use uuid::Uuid;

use crate::infrastructure::db::ComplianceCache;

/// compliance publishes every event of its own to this one topic.
pub const TOPIC_COMPLIANCE: &str = "compliance";

#[derive(serde::Deserialize)]
struct StatusChangedPayload {
    entity_id:     Uuid,
    entity_type:   String,
    new_status:    String,
    is_assignable: bool,
}

#[derive(serde::Deserialize)]
struct StatusChanged {
    time: DateTime<Utc>,
    data: StatusChangedPayload,
}

/// Where a driver's verdict is kept.
#[async_trait]
pub trait ComplianceStatusStore: Send + Sync {
    /// Stores a verdict unless one at least as new was stored. `false` = older.
    async fn apply(&self, driver_id: Uuid, status: &str, is_assignable: bool, at: DateTime<Utc>)
        -> anyhow::Result<bool>;
}

#[async_trait]
impl ComplianceStatusStore for Mutex<ComplianceCache> {
    async fn apply(&self, driver_id: Uuid, status: &str, is_assignable: bool, at: DateTime<Utc>)
        -> anyhow::Result<bool> {
        self.lock().await.set_status_if_newer(driver_id, status, is_assignable, at).await
    }
}

pub async fn start_compliance_consumer(
    brokers:  &str,
    group_id: &str,
    cache:    Arc<Mutex<ComplianceCache>>,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(brokers, group_id, &[TOPIC_COMPLIANCE])?
        // Safe to run again: one atomic write that refuses an older verdict.
        .with_retry(RetryPolicy::idempotent());

    super::until_shutdown(shutdown, consumer.run(move |_topic, json| {
        let cache = Arc::clone(&cache);
        async move { handle_compliance_event(json, cache.as_ref()).await }
    }))
    .await
}

pub async fn handle_compliance_event(
    json: serde_json::Value,
    store: &dyn ComplianceStatusStore,
) -> anyhow::Result<()> {
    let Some(event_type) = json["event_type"].as_str() else {
        return Err(Permanent(anyhow::anyhow!("compliance event without an event_type")).into());
    };
    // The other event types on this topic have other shapes and are not ours.
    let other_entity = json["data"]["entity_type"].as_str().is_some_and(|t| t != "driver");
    if event_type != "compliance.status_changed" || other_entity {
        return Ok(());
    }
    let event: StatusChanged = serde_json::from_value(json).map_err(|e| Permanent(e.into()))?;
    let d = event.data;
    if d.entity_type == "driver"
        && !store.apply(d.entity_id, &d.new_status, d.is_assignable, event.time).await?
    {
        tracing::info!(entity_id = %d.entity_id, "compliance status older than the cached one — ignored");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use logisticos_events::envelope::Event;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct Fake {
        down_once: AtomicBool,
        writes: Mutex<Vec<String>>,
        at: Mutex<HashMap<Uuid, DateTime<Utc>>>,
    }

    #[async_trait]
    impl ComplianceStatusStore for Fake {
        async fn apply(&self, id: Uuid, status: &str, _: bool, at: DateTime<Utc>) -> anyhow::Result<bool> {
            if self.down_once.swap(false, Ordering::SeqCst) {
                anyhow::bail!("redis down");
            }
            let mut seen = self.at.lock().await;
            if seen.get(&id).is_some_and(|have| *have >= at) {
                return Ok(false);
            }
            seen.insert(id, at);
            self.writes.lock().await.push(status.to_owned());
            Ok(true)
        }
    }

    fn event(driver: Uuid, status: &str) -> serde_json::Value {
        // As compliance publishes it.
        let data = serde_json::json!({
            "entity_id": driver, "entity_type": "driver", "old_status": "x",
            "new_status": status, "is_assignable": status == "compliant",
        });
        serde_json::to_value(Event::new("logisticos/compliance", "compliance.status_changed", Uuid::new_v4(), data))
            .expect("event")
    }

    #[tokio::test]
    async fn a_failed_cache_write_is_retried_and_applied_once() {
        let store = Fake::default();
        store.down_once.store(true, Ordering::SeqCst);
        let e = event(Uuid::new_v4(), "suspended");

        let err = handle_compliance_event(e.clone(), &store).await.expect_err("down");
        assert!(!Permanent::is(&err));
        handle_compliance_event(e.clone(), &store).await.expect("retry");
        handle_compliance_event(e, &store).await.expect("again");

        assert_eq!(*store.writes.lock().await, ["suspended"]);
    }

    #[tokio::test]
    async fn a_replayed_older_verdict_does_not_replace_a_newer_one() {
        let store = Fake::default();
        let driver = Uuid::new_v4();
        let older = event(driver, "compliant");
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        handle_compliance_event(event(driver, "suspended"), &store).await.expect("newer");
        handle_compliance_event(older, &store).await.expect("older");
        assert_eq!(*store.writes.lock().await, ["suspended"]);
    }

    #[tokio::test]
    async fn other_events_are_skipped_and_a_broken_one_is_permanent() {
        let store = Fake::default();
        for json in [
            serde_json::json!({"event_type": "compliance.expiry_warning", "data": {"entity_id": Uuid::new_v4()}}),
            serde_json::json!({"event_type": "compliance.status_changed", "data": {"entity_type": "vehicle"}}),
        ] {
            handle_compliance_event(json, &store).await.expect("skipped");
        }
        for json in [
            serde_json::json!({}),
            serde_json::json!({"event_type": "compliance.status_changed", "data": {"entity_type": "driver"}}),
        ] {
            let err = handle_compliance_event(json, &store).await.expect_err("broken");
            assert!(Permanent::is(&err));
        }
        assert!(store.writes.lock().await.is_empty());
    }
}
