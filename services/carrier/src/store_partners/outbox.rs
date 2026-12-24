//! PARTNER_STORE_UPDATED is written with the change and deleted once the broker
//! has it, so a failed publish is sent again. At least once; consumers order by
//! the store's version.

use std::time::Duration;

use logisticos_events::{producer::KafkaProducer, topics};
use sqlx::PgPool;
use uuid::Uuid;

/// Longest a request waits on the broker before leaving the rest to the sweeper.
const INLINE_BUDGET: Duration = Duration::from_secs(2);
/// Failures in a row that mean the broker, not one store's events.
const GIVE_UP_AFTER: u32 = 3;

#[async_trait::async_trait]
pub trait StoreEvents: Send + Sync {
    async fn publish(&self, key: &str, body: &str) -> anyhow::Result<()>;
}

#[async_trait::async_trait]
impl StoreEvents for KafkaProducer {
    async fn publish(&self, key: &str, body: &str) -> anyhow::Result<()> {
        self.publish_raw(topics::PARTNER_STORE_UPDATED, key, body).await
    }
}

/// One store's pending events, oldest first. The row locks keep two publishers
/// from sending them out of order.
async fn flush(pool: &PgPool, events: &dyn StoreEvents, tenant: Uuid, store: Uuid) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(
        "SELECT event_id, payload FROM carrier.store_partner_outbox
          WHERE tenant_id = $1 AND carrier_id = $2
          ORDER BY version LIMIT 20 FOR UPDATE",
    )
    .bind(tenant)
    .bind(store)
    .fetch_all(&mut *tx)
    .await?;
    let mut failed = None;
    for (event_id, payload) in rows {
        if let Err(e) = events.publish(&store.to_string(), &payload.to_string()).await {
            failed = Some(e);
            break;
        }
        sqlx::query("DELETE FROM carrier.store_partner_outbox WHERE tenant_id = $1 AND event_id = $2")
            .bind(tenant)
            .bind(event_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    failed.map_or(Ok(()), Err)
}

/// Straight after a commit. Never fails the caller: the change is stored.
pub(super) async fn flush_now(pool: &PgPool, events: &dyn StoreEvents, tenant: Uuid, store: Uuid) {
    let outcome = tokio::time::timeout(INLINE_BUDGET, flush(pool, events, tenant, store)).await;
    let error = match outcome {
        Ok(Ok(())) => return,
        Ok(Err(e)) => e.to_string(),
        Err(_) => "timed out".to_owned(),
    };
    tracing::warn!(carrier_id = %store, error, "partner.store.updated not published yet, kept");
}

/// Publish whatever has waited longer than `older_than`. `tenant` narrows the
/// sweep; the service passes `None`.
pub(super) async fn sweep(
    pool: &PgPool,
    events: &dyn StoreEvents,
    older_than: Duration,
    tenant: Option<Uuid>,
) -> anyhow::Result<()> {
    let waiting: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT tenant_id, carrier_id FROM carrier.store_partner_outbox
          WHERE created_at <= clock_timestamp() - make_interval(secs => $1)
            AND ($2::uuid IS NULL OR tenant_id = $2)
          GROUP BY tenant_id, carrier_id
          ORDER BY MIN(created_at) LIMIT 100",
    )
    .bind(older_than.as_secs_f64())
    .bind(tenant)
    .fetch_all(pool)
    .await?;
    let (mut in_a_row, mut last_error) = (0, None);
    for (tenant, store) in waiting {
        match flush(pool, events, tenant, store).await {
            Ok(()) => in_a_row = 0,
            Err(e) => {
                tracing::warn!(carrier_id = %store, error = %e, "partner.store.updated not published");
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
