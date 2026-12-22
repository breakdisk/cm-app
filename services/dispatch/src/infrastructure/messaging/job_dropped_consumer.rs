//! Consumes JOB_DROPPED events (driver-ops) → takes the shipments off the
//! driver, puts them back in the queue, and offers them to the gig pool again.
//!
//! The driver who dropped a shipment is recorded in `dispatch.shipment_drops`,
//! which auto-selection and the offer waves both skip. If the broadcast finds
//! nobody, the row stays pending and the 90-second sweep dispatches it 1:1.

use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::JobDropped,
    retry::{Permanent, RetryPolicy},
    topics::JOB_DROPPED,
};
use logisticos_types::TenantId;
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::watch;

use crate::application::services::OfferService;
use crate::infrastructure::db::dispatch_queue_repo::PgDispatchQueueRepository;

pub async fn start_job_dropped_consumer(
    brokers: &str,
    group_id: &str,
    pool: PgPool,
    offer_service: Arc<OfferService>,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(brokers, &format!("{group_id}-job-dropped"), &[JOB_DROPPED])?
        // Safe to run again: only a drop not yet recorded moves anything, and
        // nothing after that transaction can fail the event.
        .with_retry(RetryPolicy::idempotent());
    let repo = Arc::new(PgDispatchQueueRepository::new(pool));

    super::until_shutdown(shutdown, consumer.run(move |_topic, json| {
        let (repo, offers) = (Arc::clone(&repo), Arc::clone(&offer_service));
        async move { handle_job_dropped(json, &repo, &offers).await }
    }))
    .await
}

pub async fn handle_job_dropped(
    json: serde_json::Value,
    repo: &PgDispatchQueueRepository,
    offer_service: &OfferService,
) -> anyhow::Result<()> {
    let event: Event<JobDropped> = serde_json::from_value(json).map_err(|e| Permanent(e.into()))?;
    let d = event.data;

    let requeued = repo
        .requeue_after_drop(d.tenant_id, d.driver_id, d.route_id, &d.shipment_ids, d.dropped_at)
        .await?;

    for shipment_id in requeued {
        tracing::info!(
            shipment_id = %shipment_id, dropped_by = %d.driver_id, reason = %d.reason_code,
            "Dropped shipment back in the queue"
        );
        // Best-effort: the sweep picks up anything the broadcast cannot place.
        if let Err(e) = offer_service.broadcast(TenantId::from_uuid(d.tenant_id), shipment_id).await {
            tracing::info!(
                shipment_id = %shipment_id, err = %e,
                "Re-broadcast after drop found no one — left pending for the sweep"
            );
        }
    }
    Ok(())
}
