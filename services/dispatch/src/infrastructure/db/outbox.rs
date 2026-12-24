//! Events written with the change they report, published afterwards.
//!
//! A publish that fails leaves the row unpublished for the next pass, so a
//! change is never silently lost. Delivery is at least once.

use logisticos_events::{envelope::Event, producer::KafkaProducer};
use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const BATCH: i64 = 100;

pub async fn enqueue<T: Serialize>(
    conn: &mut PgConnection,
    topic: &str,
    msg_key: Uuid,
    task_id: Option<Uuid>,
    event: &Event<T>,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO dispatch.outbox (tenant_id, topic, msg_key, payload, task_id)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(event.tenant_id)
    .bind(topic)
    .bind(msg_key.to_string())
    .bind(serde_json::to_value(event)?)
    .bind(task_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Publishes what is waiting, oldest first, and stops at the first failure so
/// one job's events stay in order. One relay publishes at a time.
///
/// Each row is locked while it is sent, one per transaction, so it cannot be
/// deleted under the publish and a lock is held for one send at most.
pub async fn relay(pool: &PgPool, kafka: &KafkaProducer) -> anyhow::Result<usize> {
    let mut sent = 0;
    for _ in 0..BATCH {
        let mut tx = pool.begin().await?;
        let mine: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtext('dispatch.outbox'))")
            .fetch_one(&mut *tx)
            .await?;
        if !mine {
            break;
        }
        let row: Option<(i64, String, String, serde_json::Value)> = sqlx::query_as(
            "SELECT seq, topic, msg_key, payload FROM dispatch.outbox
              WHERE published_at IS NULL ORDER BY seq LIMIT 1 FOR UPDATE",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some((seq, topic, key, payload)) = row else { break };
        if let Err(e) = kafka.publish_raw(&topic, &key, &payload.to_string()).await {
            tracing::warn!(seq, topic, err = %e, "outbox: publish failed, will retry");
            break;
        }
        sqlx::query("UPDATE dispatch.outbox SET published_at = NOW() WHERE seq = $1")
            .bind(seq)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        sent += 1;
    }
    Ok(sent)
}

/// Drops events published more than a week ago, a batch at a time.
pub async fn prune(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::query(
        "DELETE FROM dispatch.outbox WHERE seq IN (
            SELECT seq FROM dispatch.outbox
             WHERE published_at < NOW() - INTERVAL '7 days' LIMIT 1000)",
    )
    .execute(pool)
    .await?;
    Ok(())
}
