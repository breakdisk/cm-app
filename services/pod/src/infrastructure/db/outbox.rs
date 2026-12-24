//! The event outbox: written with the proof, drained by the relay.

use std::collections::HashSet;

use rdkafka::{error::KafkaError, types::RDKafkaErrorCode};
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

/// How many failures in a row, with nothing sent between them, say the broker
/// itself is away: each one can cost a whole send timeout.
const GIVE_UP_AFTER: usize = 3;

/// The broker will refuse this very message however often it is offered.
/// Anything else is taken to pass, so that an outage never loses a record.
fn is_permanent(e: &anyhow::Error) -> bool {
    use RDKafkaErrorCode::{InvalidMessage, InvalidMessageSize, InvalidTopic, MessageSizeTooLarge};
    matches!(
        e.downcast_ref::<KafkaError>().and_then(KafkaError::rdkafka_error_code),
        Some(MessageSizeTooLarge | InvalidMessageSize | InvalidMessage | InvalidTopic)
    )
}

/// Sends what is waiting and says how many went. Order is kept per tenant: a
/// passing failure holds back that tenant's later rows and nobody else's, and a
/// permanent one parks the row. Delivery is at least once: a crash between
/// sending and marking sends the same event, same id, again.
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

    // Tenants whose next row has failed least come first, so that a stuck
    // queue, however long, cannot fill the batch ahead of the others.
    let pending = sqlx::query_as::<_, Pending>(
        "SELECT seq, tenant_id, topic, payload FROM (
             SELECT seq, tenant_id, topic, payload,
                    first_value(attempts) OVER (PARTITION BY tenant_id ORDER BY seq) AS head_attempts
               FROM pod.event_outbox
              WHERE published_at IS NULL AND parked_at IS NULL
         ) waiting
         ORDER BY head_attempts, seq LIMIT $1",
    )
    .bind(BATCH)
    .fetch_all(pool)
    .await?;

    let mut sent = 0;
    let mut failures = 0;
    let mut held = HashSet::new();
    for row in &pending {
        if held.contains(&row.tenant_id) {
            continue;
        }
        // The same key as `KafkaProducer::publish_event`.
        match sink.publish(&row.topic, &row.tenant_id.to_string(), &row.payload).await {
            Ok(()) => {
                sqlx::query("UPDATE pod.event_outbox SET published_at = NOW() WHERE seq = $1")
                    .bind(row.seq)
                    .execute(pool)
                    .await?;
                sent += 1;
                failures = 0;
            }
            Err(e) => {
                let park = is_permanent(&e);
                sqlx::query(
                    "UPDATE pod.event_outbox
                        SET attempts = attempts + 1, last_error = $2,
                            parked_at = CASE WHEN $3 THEN NOW() END
                      WHERE seq = $1",
                )
                .bind(row.seq)
                .bind(format!("{e:#}"))
                .bind(park)
                .execute(pool)
                .await?;
                if park {
                    tracing::error!(seq = row.seq, tenant_id = %row.tenant_id, topic = %row.topic,
                        error = %e, "event parked: the broker will never take it");
                    continue;
                }
                tracing::warn!(seq = row.seq, tenant_id = %row.tenant_id, error = %e,
                    "event not sent — retrying");
                held.insert(row.tenant_id);
                failures += 1;
                if failures == GIVE_UP_AFTER {
                    break;
                }
            }
        }
    }

    // Payloads carry names and phone numbers: not kept once long delivered.
    if sent > 0 {
        sqlx::query("DELETE FROM pod.event_outbox WHERE published_at < NOW() - INTERVAL '7 days'")
            .execute(pool)
            .await?;
    }
    Ok(sent)
}
