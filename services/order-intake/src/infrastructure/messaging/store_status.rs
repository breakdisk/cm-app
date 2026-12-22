//! Shipment status while a neighborhood store has the parcel.
//!
//! The job (dispatch) and the parcel (hub-ops) report on separate topics, and
//! driver-ops' `delivery.failed` on a third, so the order they are read in is
//! not fixed. Each store event updates one projection row, by version, and the
//! status is worked out from that row.

use chrono::{DateTime, Utc};
use logisticos_events::payloads::{PartnerJobChanged, StoreParcelChanged};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// `return_pending` for one of these is not a last failed attempt.
const NOT_AN_ATTEMPT: &[&str] = &["shipment_cancelled", "missing", "damaged"];

#[derive(Debug, Default, sqlx::FromRow)]
struct StoreJob {
    job_status: Option<String>,
    job_at: Option<DateTime<Utc>>,
    attempt_no: i32,
    job_reason: Option<String>,
    parcel_status: Option<String>,
    parcel_at: Option<DateTime<Utc>>,
    parcel_device_at: Option<DateTime<Utc>>,
}

/// The shipment status the row calls for, or `None` to leave it as it is.
fn target(j: &StoreJob) -> Option<&'static str> {
    let job = j.job_status.as_deref().unwrap_or("");
    let parcel = j.parcel_status.as_deref().unwrap_or("");
    if job == "returned" || parcel == "returned" {
        return Some("returned");
    }
    let last_attempt_spent = job == "return_pending"
        && j.attempt_no > 0
        && !j.job_reason.as_deref().is_some_and(|r| NOT_AN_ATTEMPT.contains(&r));
    if last_attempt_spent {
        return Some("failed");
    }
    if matches!(job, "delivered" | "cancelled" | "return_pending")
        || matches!(parcel, "delivered" | "missing" | "damaged" | "return_pending")
    {
        return None;
    }
    // A scan-out newer than the last word on the job is the next attempt.
    let attempted_since = j.attempt_no > 0 && matches!(job, "failed" | "at_store") && j.job_at > j.parcel_at;
    if parcel == "with_rider" && !attempted_since {
        return Some("out_for_delivery");
    }
    (j.attempt_no > 0 || job == "failed" || parcel == "failed").then_some("delivery_attempted")
}

/// Locks the shipment, so store events and `delivery.failed` take turns.
pub(super) async fn lock_shipment(conn: &mut PgConnection, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<bool> {
    let found: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM order_intake.shipments WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
            .bind(shipment_id)
            .bind(tenant_id)
            .fetch_optional(conn)
            .await?;
    Ok(found.is_some())
}

/// Whether a store still has this parcel, or is bringing it back.
pub(super) async fn store_holds(conn: &mut PgConnection, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        r#"SELECT EXISTS (
               SELECT 1 FROM order_intake.store_jobs
                WHERE tenant_id = $1 AND shipment_id = $2
                  AND COALESCE(job_status, '') NOT IN ('delivered', 'returned', 'cancelled')
                  AND COALESCE(parcel_status, '') NOT IN ('delivered', 'returned'))"#,
    )
    .bind(tenant_id)
    .bind(shipment_id)
    .fetch_one(conn)
    .await?)
}

/// What the timeline records about the event that moved the shipment.
struct Source<'a> {
    name: &'a str,
    event_id: Option<Uuid>,
    event_at: Option<DateTime<Utc>>,
    actor_id: Option<Uuid>,
}

pub(super) async fn apply_job(
    pool: &PgPool,
    tenant_id: Uuid,
    event_id: Option<Uuid>,
    event_at: Option<DateTime<Utc>>,
    e: PartnerJobChanged,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    if !lock_shipment(&mut tx, tenant_id, e.shipment_id).await? {
        tracing::warn!(shipment_id = %e.shipment_id, %tenant_id, "job event for no shipment of this tenant");
        return Ok(());
    }
    let newer = sqlx::query(
        r#"INSERT INTO order_intake.store_jobs AS s
               (tenant_id, shipment_id, job_id, job_status, job_version, job_at, attempt_no, job_reason)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
           ON CONFLICT (tenant_id, shipment_id, job_id) DO UPDATE
               SET job_status = EXCLUDED.job_status, job_version = EXCLUDED.job_version,
                   job_at = EXCLUDED.job_at, attempt_no = EXCLUDED.attempt_no, job_reason = EXCLUDED.job_reason
             WHERE s.job_version < EXCLUDED.job_version"#,
    )
    .bind(tenant_id)
    .bind(e.shipment_id)
    .bind(e.job_id)
    .bind(&e.status)
    .bind(e.version)
    .bind(e.occurred_at)
    .bind(e.attempt_no)
    .bind(&e.reason)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if newer > 0 {
        let source = Source { name: "partner_job", event_id, event_at, actor_id: None };
        advance(&mut tx, tenant_id, e.shipment_id, e.job_id, &source).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) async fn apply_parcel(
    pool: &PgPool,
    tenant_id: Uuid,
    event_id: Option<Uuid>,
    event_at: Option<DateTime<Utc>>,
    e: StoreParcelChanged,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    if !lock_shipment(&mut tx, tenant_id, e.shipment_id).await? {
        tracing::warn!(shipment_id = %e.shipment_id, %tenant_id, "parcel event for no shipment of this tenant");
        return Ok(());
    }
    let newer = sqlx::query(
        r#"INSERT INTO order_intake.store_jobs AS s
               (tenant_id, shipment_id, job_id, parcel_status, parcel_version, parcel_at, parcel_device_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7)
           ON CONFLICT (tenant_id, shipment_id, job_id) DO UPDATE
               SET parcel_status = EXCLUDED.parcel_status, parcel_version = EXCLUDED.parcel_version,
                   parcel_at = EXCLUDED.parcel_at, parcel_device_at = EXCLUDED.parcel_device_at
             WHERE s.parcel_version < EXCLUDED.parcel_version"#,
    )
    .bind(tenant_id)
    .bind(e.shipment_id)
    .bind(e.job_id)
    .bind(&e.status)
    .bind(e.version)
    .bind(e.occurred_at)
    .bind(e.device_timestamp)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if newer > 0 {
        let source = Source { name: "store_parcel", event_id, event_at, actor_id: e.actor_id };
        advance(&mut tx, tenant_id, e.shipment_id, e.job_id, &source).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Moves the shipment to what the job's row now says and records the step.
/// Delivered and cancelled are final, and so is returned.
async fn advance(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    shipment_id: Uuid,
    job_id: Uuid,
    source: &Source<'_>,
) -> anyhow::Result<()> {
    let job: StoreJob = sqlx::query_as(
        r#"SELECT job_status, job_at, attempt_no, job_reason, parcel_status, parcel_at, parcel_device_at
             FROM order_intake.store_jobs
            WHERE tenant_id = $1 AND shipment_id = $2 AND job_id = $3"#,
    )
    .bind(tenant_id)
    .bind(shipment_id)
    .bind(job_id)
    .fetch_one(&mut *conn)
    .await?;
    let Some(status) = target(&job) else { return Ok(()) };
    // The scan behind a status the parcel decides.
    let device_at = matches!(status, "out_for_delivery" | "returned")
        .then_some(job.parcel_device_at)
        .flatten();
    // An earlier job's late event does not speak for the shipment.
    sqlx::query(
        r#"WITH cur AS (
               SELECT id, status AS from_status, dest_city FROM order_intake.shipments
                WHERE id = $1 AND tenant_id = $2
           ), upd AS (
               UPDATE order_intake.shipments s SET status = $3, updated_at = NOW()
                 FROM cur
                WHERE s.id = cur.id AND cur.from_status <> $3
                  AND cur.from_status NOT IN ('delivered', 'cancelled', 'returned')
                  AND NOT EXISTS (
                        SELECT 1 FROM order_intake.store_jobs o, order_intake.store_jobs j
                         WHERE o.tenant_id = $2 AND o.shipment_id = $1 AND o.job_id <> $4
                           AND j.tenant_id = $2 AND j.shipment_id = $1 AND j.job_id = $4
                           AND GREATEST(o.job_at, o.parcel_at) > GREATEST(j.job_at, j.parcel_at))
               RETURNING s.id
           )
           INSERT INTO order_intake.shipment_events
               (tenant_id, shipment_id, event_type, from_status, to_status, actor_id, actor_type, metadata)
           SELECT $2, cur.id, 'status_changed', cur.from_status, $3, $5, 'system',
                  jsonb_strip_nulls(jsonb_build_object(
                      'source', $6::text, 'source_event_id', $7::uuid, 'source_event_at', $8::timestamptz,
                      'device_timestamp', $9::timestamptz, 'location', cur.dest_city))
             FROM cur JOIN upd ON upd.id = cur.id"#,
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .bind(status)
    .bind(job_id)
    .bind(source.actor_id)
    .bind(source.name)
    .bind(source.event_id)
    .bind(source.event_at)
    .bind(device_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_this_build_does_not_know_changes_nothing() {
        let row = StoreJob { job_status: Some("teleported".into()), ..StoreJob::default() };
        assert_eq!(target(&row), None);
    }
}
