//! Ignores an event that arrives twice, by the id in its envelope.
//!
//! A producer must give each distinct event on a topic its own id. An event
//! with no usable id is handled every time it arrives.

use std::{future::Future, sync::Arc, time::Duration};

use serde_json::Value;
use tracing::{info, warn};
use uuid::Uuid;

use crate::infrastructure::db::NotificationDb;

const PRUNE_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

fn event_id(payload: &Value) -> Option<Uuid> {
    payload["id"]
        .as_str()
        .and_then(|s| s.parse::<Uuid>().ok())
        .filter(|id| !id.is_nil())
}

/// Runs `handle` unless this topic has already handled the event.
///
/// The id is recorded after handling, so a crash in between may repeat a
/// message but never loses one. A repeat has the same key and therefore the
/// same partition, so no two consumers handle one event at once.
pub async fn handle_once(
    db: &NotificationDb,
    topic: &str,
    payload: &Value,
    handle: impl Future<Output = ()>,
) {
    let id = event_id(payload);

    if let Some(id) = id {
        match db.was_processed(topic, id).await {
            Ok(true) => {
                info!(topic, event_id = %id, "event already handled — ignoring the repeat");
                return;
            }
            Ok(false) => {}
            Err(e) => warn!(topic, event_id = %id, err = %e,
                "could not check for a repeat — handling the event"),
        }
    }

    handle.await;

    if let Some(id) = id {
        if let Err(e) = db.record_processed(topic, id).await {
            warn!(topic, event_id = %id, err = %e,
                "could not record the event — a repeat would be handled again");
        }
    }
}

/// Prunes old event ids at start and once a day, until shutdown.
pub async fn prune_daily(db: Arc<NotificationDb>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut tick = tokio::time::interval(PRUNE_EVERY);
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow_and_update() {
                    break;
                }
            }
            _ = tick.tick() => {
                match db.prune_processed().await {
                    Ok(removed) => info!(removed, "pruned old processed events"),
                    Err(e) => warn!(err = %e, "could not prune processed events"),
                }
            }
        }
    }
}
