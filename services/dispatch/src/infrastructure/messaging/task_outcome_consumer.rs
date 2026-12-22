//! Consumes driver-ops task outcomes (PICKUP_COMPLETED, DELIVERY_COMPLETED,
//! DELIVERY_FAILED) and frees the rider when the route's work has ended.
//!
//! The topics carry driver-ops' `TaskCompleted` / `TaskFailed` payloads, not
//! libs/events' `DeliveryCompleted`, so a lenient local shape is read. The
//! route is resolved by task id, then shipment — never by the event's
//! `driver_id` (drivers.id vs user_id split-brain, ADR-0015).
//!
//! Writes only when `DISPATCH__CLOSE_ASSIGNMENTS` is on: an image that cannot
//! read `completed` would see the closed row as an active assignment.

use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    retry::{Permanent, RetryPolicy},
    topics::{DELIVERY_COMPLETED, DELIVERY_FAILED, PICKUP_COMPLETED},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::watch;
use uuid::Uuid;

use crate::domain::repositories::DriverAssignmentRepository;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct TaskOutcome {
    #[serde(default)]
    pub task_id: Option<Uuid>,
    #[serde(default)]
    pub shipment_id: Option<Uuid>,
}

pub async fn start_task_outcome_consumer(
    brokers: &str,
    group_id: &str,
    repo: Arc<dyn DriverAssignmentRepository>,
    enabled: bool,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(
        brokers,
        &format!("{group_id}-task-outcome"),
        &[DELIVERY_COMPLETED, DELIVERY_FAILED, PICKUP_COMPLETED],
    )?
    // Safe to run again: one statement that closes only what is still open.
    .with_retry(RetryPolicy::idempotent());

    super::until_shutdown(shutdown, consumer.run(move |_topic, json| {
        let repo = Arc::clone(&repo);
        async move {
            handle_task_outcome(json, repo.as_ref(), enabled).await?;
            Ok(())
        }
    }))
    .await
}

/// Returns `true` if an assignment or route changed.
pub async fn handle_task_outcome(
    json: serde_json::Value,
    repo: &dyn DriverAssignmentRepository,
    enabled: bool,
) -> anyhow::Result<bool> {
    if !enabled {
        return Ok(false);
    }
    let event: Event<TaskOutcome> =
        serde_json::from_value(json).map_err(|e| Permanent(e.into()))?;
    let tenant_id = event.tenant_id;
    let Some(route_id) = repo
        .find_route_for_outcome(tenant_id, event.data.task_id, event.data.shipment_id)
        .await?
    else {
        tracing::debug!(task_id = ?event.data.task_id, "task outcome matches no route — ignored");
        return Ok(false);
    };
    let changed = repo.close_if_finished(tenant_id, route_id).await?;
    if changed {
        tracing::info!(route_id = %route_id, "Work ended — assignment closed");
    }
    Ok(changed)
}
