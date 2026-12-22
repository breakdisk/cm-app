//! Consumes SHIPMENT_RESCHEDULED (order-intake) → puts the shipment back in the
//! queue for the date the customer asked for. Before this, order-intake set the
//! shipment back to `confirmed` and nobody was assigned again.

use std::sync::Arc;

use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    retry::{Permanent, RetryPolicy},
    topics::SHIPMENT_RESCHEDULED,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::application::services::OfferService;
use crate::infrastructure::db::dispatch_queue_repo::{PgDispatchQueueRepository, RescheduleOutcome};

/// A date this far gone is a backlog being read, not a request still wanted.
const MAX_DAYS_PAST: i64 = 7;

/// The part of order-intake's `shipment.rescheduled` dispatch reads.
#[derive(Debug, Serialize, Deserialize)]
struct ShipmentRescheduledData {
    shipment_id:    Uuid,
    preferred_date: chrono::NaiveDate,
}

pub async fn start_shipment_rescheduled_consumer(
    brokers: &str,
    group_id: &str,
    pool: PgPool,
    offer_service: Arc<OfferService>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(
        brokers,
        &format!("{group_id}-shipment-rescheduled"),
        &[SHIPMENT_RESCHEDULED],
    )?
    // Safe to run again: the event id is recorded in the same transaction as
    // the requeue.
    .with_retry(RetryPolicy::idempotent());
    let repo = Arc::new(PgDispatchQueueRepository::new(pool));

    consumer
        .run(move |_topic, json| {
            let repo = Arc::clone(&repo);
            let offers = Arc::clone(&offer_service);
            async move {
                let tenant_id = json["tenant_id"].as_str().and_then(|s| s.parse::<Uuid>().ok());
                let shipment_id = json["data"]["shipment_id"].as_str().and_then(|s| s.parse::<Uuid>().ok());
                let outcome = handle_shipment_rescheduled(&repo, json).await?;
                tracing::info!(?shipment_id, ?outcome, "shipment.rescheduled handled");
                if let (RescheduleOutcome::Requeued { offers: closed }, Some(t), Some(s)) =
                    (outcome, tenant_id, shipment_id)
                {
                    offers.announce_cancelled(t, s, &closed).await;
                }
                Ok(())
            }
        })
        .await
}

pub async fn handle_shipment_rescheduled(
    repo: &PgDispatchQueueRepository,
    json: serde_json::Value,
) -> anyhow::Result<RescheduleOutcome> {
    let event: Event<ShipmentRescheduledData> =
        serde_json::from_value(json).map_err(|e| Permanent(e.into()))?;
    let (tenant_id, shipment_id) = (event.tenant_id, event.data.shipment_id);
    let date = event.data.preferred_date;

    if (chrono::Utc::now().date_naive() - date).num_days() > MAX_DAYS_PAST {
        tracing::warn!(%shipment_id, %date, "shipment.rescheduled for a date long past — skipped");
        return Ok(RescheduleOutcome::Superseded);
    }
    // Start of the day in UTC: for every zone east of it, that is already the
    // requested date locally. The time slot is not applied — dispatch holds no
    // tenant timezone.
    let not_before = date.and_time(chrono::NaiveTime::MIN).and_utc();

    let outcome = repo
        .requeue_rescheduled(tenant_id, event.id, event.time, shipment_id, not_before)
        .await?;
    if outcome == RescheduleOutcome::NotQueued {
        // The event carries no addresses or contacts, so no row can be made.
        tracing::warn!(%shipment_id, "rescheduled shipment has no dispatch queue row — assign it by hand");
    }
    Ok(outcome)
}
