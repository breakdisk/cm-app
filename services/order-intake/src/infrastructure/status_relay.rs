//! Announces status changes from the timeline (ADR-0023), and with a
//! cancellation its `shipment.cancelled`.
//!
//! A row is marked only once the broker has it, so delivery is at least once:
//! a crash in between sends it again under the same id and version.

use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use logisticos_events::{payloads::ShipmentStatusChanged, topics, Event};
use sqlx::PgPool;
use uuid::Uuid;

use crate::application::services::shipment_service::EventPublisher;

const BATCH: usize = 100;

#[derive(sqlx::FromRow)]
struct Row {
    id:          Uuid,
    seq:         i64,
    tenant_id:   Uuid,
    shipment_id: Uuid,
    awb:         String,
    from_status: Option<String>,
    to_status:   String,
    reason:      Option<String>,
    created_at:  DateTime<Utc>,
    /// The `shipment.cancelled` envelope of a cancellation.
    cancel_event: Option<serde_json::Value>,
}

/// Sends what is waiting, oldest first, and stops at the first failure so one
/// shipment's changes stay in order. One relay sends at a time.
pub async fn relay(pool: &PgPool, publisher: &dyn EventPublisher) -> anyhow::Result<usize> {
    let mut sent = 0;
    while sent < BATCH {
        let mut tx = pool.begin().await?;
        let mine: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtext('order_intake.status_relay'))")
                .fetch_one(&mut *tx)
                .await?;
        if !mine {
            break;
        }
        let row: Option<Row> = sqlx::query_as(
            "SELECT e.id, e.seq, e.tenant_id, e.shipment_id, s.awb, e.from_status, e.to_status,
                    e.metadata->>'reason_code' AS reason, e.created_at, e.cancel_event
               FROM order_intake.shipment_events e
               JOIN order_intake.shipments s ON s.id = e.shipment_id
              WHERE e.published_at IS NULL AND e.from_status IS DISTINCT FROM e.to_status
                AND e.to_status IS NOT NULL
              ORDER BY e.seq LIMIT 1
                FOR UPDATE OF e",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else { break };

        // Stored whole, so a repeat has the same event id. Sent first: money
        // and drivers act on it.
        if let Some(cancelled) = &row.cancel_event {
            if let Err(e) = publisher
                .publish(topics::SHIPMENT_CANCELLED, &row.shipment_id.to_string(), &cancelled.to_string())
                .await
            {
                tracing::warn!(seq = row.seq, shipment_id = %row.shipment_id, err = %e, "status relay: publish failed, will retry");
                break;
            }
        }
        let event = Event::with_id(
            row.id,
            "logisticos/order-intake",
            "shipment.status_changed",
            row.tenant_id,
            ShipmentStatusChanged {
                shipment_id: row.shipment_id,
                awb:         row.awb,
                from_status: row.from_status,
                to_status:   row.to_status,
                reason:      row.reason,
                version:     row.seq,
                occurred_at: row.created_at,
            },
        );
        let payload = serde_json::to_string(&event)?;
        if let Err(e) = publisher
            .publish(topics::SHIPMENT_STATUS_CHANGED, &row.shipment_id.to_string(), &payload)
            .await
        {
            tracing::warn!(seq = row.seq, shipment_id = %row.shipment_id, err = %e, "status relay: publish failed, will retry");
            break;
        }
        sqlx::query("UPDATE order_intake.shipment_events SET published_at = NOW() WHERE id = $1")
            .bind(row.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        sent += 1;
    }
    Ok(sent)
}

pub async fn run(pool: PgPool, publisher: Arc<dyn EventPublisher>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(e) = relay(&pool, publisher.as_ref()).await {
            tracing::warn!(err = %e, "status relay failed");
        }
    }
}
