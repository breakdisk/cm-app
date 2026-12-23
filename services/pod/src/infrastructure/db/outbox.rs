//! The event outbox: written with the proof, drained by the relay.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::domain::events::OutboxEvent;
use crate::infrastructure::messaging::EventSink;

const BATCH: i64 = 100;

pub(super) async fn insert(tx: &mut Transaction<'_, Postgres>, event: &OutboxEvent) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO pod.event_outbox (event_id, tenant_id, topic, payload)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(event.id)
    .bind(event.tenant_id)
    .bind(event.topic)
    .bind(&event.payload)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Pending {
    seq:       i64,
    tenant_id: Uuid,
    topic:     String,
    payload:   String,
}

/// Sends what is waiting, oldest first, and says how many went. It stops at the
/// first failure so that nothing overtakes it. Delivery is at least once: a
/// crash between sending and marking sends the same event, same id, again.
pub async fn relay_once(pool: &PgPool, sink: &dyn EventSink) -> anyhow::Result<usize> {
    // One replica at a time, or two would send the same rows. Held until
    // `lock` is dropped; the marks commit on their own.
    let mut lock = pool.begin().await?;
    let mine: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtext('pod.event_outbox'))")
        .fetch_one(&mut *lock)
        .await?;
    if !mine {
        return Ok(0);
    }

    let pending = sqlx::query_as::<_, Pending>(
        "SELECT seq, tenant_id, topic, payload FROM pod.event_outbox
          WHERE published_at IS NULL ORDER BY seq LIMIT $1",
    )
    .bind(BATCH)
    .fetch_all(pool)
    .await?;

    for row in &pending {
        // The same key as `KafkaProducer::publish_event`.
        if let Err(e) = sink.publish(&row.topic, &row.tenant_id.to_string(), &row.payload).await {
            sqlx::query("UPDATE pod.event_outbox SET attempts = attempts + 1, last_error = $2 WHERE seq = $1")
                .bind(row.seq)
                .bind(e.to_string())
                .execute(pool)
                .await?;
            return Err(e);
        }
        sqlx::query("UPDATE pod.event_outbox SET published_at = NOW() WHERE seq = $1")
            .bind(row.seq)
            .execute(pool)
            .await?;
    }

    // Payloads carry names and phone numbers: not kept once long delivered.
    if !pending.is_empty() {
        sqlx::query("DELETE FROM pod.event_outbox WHERE published_at < NOW() - INTERVAL '7 days'")
            .execute(pool)
            .await?;
    }
    Ok(pending.len())
}
