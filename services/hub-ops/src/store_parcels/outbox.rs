//! STORE_PARCEL_CHANGED is written with the change and deleted once the broker
//! has it, so a failed publish is sent again rather than lost. Delivery is at
//! least once; consumers order by the parcel's version.

use std::time::Duration;

use logisticos_events::{envelope::Event, payloads::StoreParcelChanged, producer::KafkaProducer, topics};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Longest a request waits on the broker before leaving the rest to the sweeper.
const INLINE_BUDGET: Duration = Duration::from_secs(2);
/// Failures in a row that mean the broker, not one parcel's events.
const GIVE_UP_AFTER: u32 = 3;

#[async_trait::async_trait]
pub trait ParcelEvents: Send + Sync {
    /// Publish one STORE_PARCEL_CHANGED envelope under `key`.
    async fn publish(&self, key: &str, body: &str) -> anyhow::Result<()>;
}

#[async_trait::async_trait]
impl ParcelEvents for KafkaProducer {
    async fn publish(&self, key: &str, body: &str) -> anyhow::Result<()> {
        self.publish_raw(topics::STORE_PARCEL_CHANGED, key, body).await
    }
}

/// Call inside the transaction that makes the change.
pub(super) async fn enqueue(
    conn: &mut PgConnection,
    event_id: Uuid,
    data: StoreParcelChanged,
) -> anyhow::Result<()> {
    let (tenant, parcel, shipment, version) =
        (data.tenant_id, data.store_parcel_id, data.shipment_id, data.version);
    let event = Event::with_id(event_id, "hub-ops", "hub.store_parcel.changed", tenant, data);
    sqlx::query(
        "INSERT INTO hub_ops.store_parcel_outbox
             (event_id, tenant_id, store_parcel_id, shipment_id, version, payload)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(event_id)
    .bind(tenant)
    .bind(parcel)
    .bind(shipment)
    .bind(version)
    .bind(serde_json::to_value(&event)?)
    .execute(conn)
    .await?;
    Ok(())
}

/// Publish one parcel's pending events, oldest first. The row locks keep two
/// publishers from sending the same parcel's events out of order.
async fn flush(pool: &PgPool, events: &dyn ParcelEvents, tenant: Uuid, parcel: Uuid) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(Uuid, Uuid, serde_json::Value)> = sqlx::query_as(
        "SELECT event_id, shipment_id, payload FROM hub_ops.store_parcel_outbox
          WHERE tenant_id = $1 AND store_parcel_id = $2
          ORDER BY version LIMIT 20 FOR UPDATE",
    )
    .bind(tenant)
    .bind(parcel)
    .fetch_all(&mut *tx)
    .await?;
    let mut failed = None;
    for (event_id, shipment, payload) in rows {
        if let Err(e) = events.publish(&shipment.to_string(), &payload.to_string()).await {
            failed = Some(e);
            break;
        }
        sqlx::query("DELETE FROM hub_ops.store_parcel_outbox WHERE tenant_id = $1 AND event_id = $2")
            .bind(tenant)
            .bind(event_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    failed.map_or(Ok(()), Err)
}

/// Straight after a commit. Never fails the caller: the change is stored.
pub(super) async fn flush_now(pool: &PgPool, events: &dyn ParcelEvents, tenant: Uuid, parcel: Uuid) {
    let outcome = tokio::time::timeout(INLINE_BUDGET, flush(pool, events, tenant, parcel)).await;
    let error = match outcome {
        Ok(Ok(())) => return,
        Ok(Err(e)) => e.to_string(),
        Err(_) => "timed out".to_owned(),
    };
    tracing::warn!(store_parcel_id = %parcel, error, "store_parcel.changed not published yet, kept");
}

/// Publish whatever has waited longer than `older_than`.
pub(super) async fn sweep(pool: &PgPool, events: &dyn ParcelEvents, older_than: Duration) -> anyhow::Result<()> {
    let waiting: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT tenant_id, store_parcel_id FROM hub_ops.store_parcel_outbox
          WHERE created_at <= NOW() - make_interval(secs => $1)
          GROUP BY tenant_id, store_parcel_id
          ORDER BY MIN(created_at) LIMIT 100",
    )
    .bind(older_than.as_secs_f64())
    .fetch_all(pool)
    .await?;
    let (mut in_a_row, mut last_error) = (0, None);
    for (tenant, parcel) in waiting {
        match flush(pool, events, tenant, parcel).await {
            Ok(()) => in_a_row = 0,
            Err(e) => {
                tracing::warn!(store_parcel_id = %parcel, error = %e, "store_parcel.changed not published");
                last_error = Some(e);
                in_a_row += 1;
                if in_a_row >= GIVE_UP_AFTER {
                    break;
                }
            }
        }
    }
    last_error.map_or(Ok(()), Err)
}
