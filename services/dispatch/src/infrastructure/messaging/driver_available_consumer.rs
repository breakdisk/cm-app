//! Consumes DRIVER_AVAILABLE events → retries all pending dispatch_queue rows
//! for the driver's tenant.
//!
//! When auto-dispatch fails at booking time (no driver available), the shipment
//! sits with status='pending' in dispatch_queue. This consumer fires whenever a
//! driver goes online and sweeps those rows, attempting quick_dispatch for each.
//! Failures are still non-fatal — the row stays pending for manual ops intervention.

use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::DriverAvailable,
    retry::{Permanent, RetryPolicy},
    topics::DRIVER_AVAILABLE,
};
use logisticos_types::TenantId;
use std::sync::Arc;
use tokio::sync::watch;

use crate::application::commands::QuickDispatchCommand;
use crate::application::services::DriverAssignmentService;
use crate::infrastructure::db::dispatch_queue_repo::{DispatchQueueRepository, PgDispatchQueueRepository};
use sqlx::PgPool;

pub async fn start_driver_available_consumer(
    brokers: &str,
    group_id: &str,
    pool: PgPool,
    dispatch_service: Arc<DriverAssignmentService>,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    // The shared consumer starts a partition with no committed offset from the
    // earliest event. Old events are harmless: each sweeps what is pending now.
    let consumer =
        KafkaConsumer::new(brokers, &format!("{group_id}-driver-available"), &[DRIVER_AVAILABLE])?
            // Safe to run again: only reading the queue can fail the event, and
            // only a pending row can be dispatched.
            .with_retry(RetryPolicy::idempotent());
    let repo = Arc::new(PgDispatchQueueRepository::new(pool));

    super::until_shutdown(shutdown, consumer.run(move |_topic, json| {
        let (repo, dispatch) = (Arc::clone(&repo), Arc::clone(&dispatch_service));
        async move { handle_driver_available(json, &*repo, &dispatch).await }
    }))
    .await
}

pub async fn handle_driver_available(
    json: serde_json::Value,
    repo: &dyn DispatchQueueRepository,
    dispatch_service: &DriverAssignmentService,
) -> anyhow::Result<()> {
    let event: Event<DriverAvailable> =
        serde_json::from_value(json).map_err(|e| Permanent(e.into()))?;
    let tenant_id = event.tenant_id;
    let driver_id = event.data.driver_id;

    let pending = repo.list_pending(tenant_id).await?;
    if pending.is_empty() {
        return Ok(());
    }

    tracing::info!(
        driver_id = %driver_id,
        tenant_id = %tenant_id,
        count     = pending.len(),
        "Driver came online — retrying pending dispatch queue"
    );

    for row in pending {
        let shipment_id = row.shipment_id;
        let cmd = QuickDispatchCommand {
            shipment_id,
            preferred_driver_id: None,
        };
        match dispatch_service
            .quick_dispatch(TenantId::from_uuid(tenant_id), cmd)
            .await
        {
            Ok(assignment) => {
                tracing::info!(
                    shipment_id = %shipment_id,
                    driver_id   = %assignment.driver_id.inner(),
                    triggered_by_driver = %driver_id,
                    "Pending shipment auto-dispatched on driver-available"
                );
            }
            Err(e) => {
                tracing::warn!(
                    shipment_id = %shipment_id,
                    err         = %e,
                    "Retry dispatch failed — shipment remains in queue"
                );
                if let Err(record_err) = repo
                    .record_failed_attempt(shipment_id, &e.to_string())
                    .await
                {
                    tracing::error!(
                        shipment_id = %shipment_id,
                        err         = %record_err,
                        "Failed to record retry attempt on dispatch_queue"
                    );
                }
            }
        }
    }

    Ok(())
}
