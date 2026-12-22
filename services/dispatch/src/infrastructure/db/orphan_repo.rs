//! Releases assignments the driver never answered.
//!
//! Cancelling the assignment alone leaves the queue row `dispatched` and the
//! driver's tasks open, so nothing ever retries the shipment. Everything is
//! released in one transaction per assignment, the same way a dropped job is
//! (`requeue_after_drop`): back to `pending`, and not handed straight back.

use sqlx::PgPool;
use uuid::Uuid;

/// One assignment the cleanup ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedAssignment {
    pub assignment_id: Uuid,
    pub tenant_id:     Uuid,
    pub driver_id:     Uuid,
    pub route_id:      Uuid,
    /// Shipments put back in the dispatch queue.
    pub requeued:      Vec<Uuid>,
}

pub async fn release_orphaned_assignments(
    pool: &PgPool,
    stale_minutes: i32,
) -> anyhow::Result<Vec<ReleasedAssignment>> {
    let stale: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM dispatch.driver_assignments
          WHERE status = 'pending' AND accepted_at IS NULL
            AND assigned_at < NOW() - (INTERVAL '1 minute' * $1)
          ORDER BY assigned_at",
    )
    .bind(stale_minutes)
    .fetch_all(pool)
    .await?;

    let mut released = Vec::new();
    for assignment_id in stale {
        // One bad row must not keep every driver behind it busy.
        match release_one(pool, assignment_id).await {
            Ok(Some(r)) => released.push(r),
            Ok(None) => {}
            Err(e) => tracing::warn!(%assignment_id, err = %e, "orphan-cleanup: release failed"),
        }
    }
    Ok(released)
}

async fn release_one(pool: &PgPool, assignment_id: Uuid) -> anyhow::Result<Option<ReleasedAssignment>> {
    let mut tx = pool.begin().await?;

    // Still unanswered, and ours: an accept in flight or another instance holds
    // the row lock, and either one wins.
    let row: Option<(Uuid, Uuid, Uuid, Option<Uuid>, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT tenant_id, driver_id, route_id, shipment_id, assigned_at
           FROM dispatch.driver_assignments
          WHERE id = $1 AND status = 'pending' AND accepted_at IS NULL
          FOR UPDATE SKIP LOCKED",
    )
    .bind(assignment_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((tenant_id, driver_id, route_id, shipment_id, assigned_at)) = row else {
        return Ok(None);
    };

    let tasks: Vec<String> =
        sqlx::query_scalar("SELECT status FROM driver_ops.tasks WHERE route_id = $1 FOR UPDATE")
            .bind(route_id)
            .fetch_all(&mut *tx)
            .await?;
    let has = |s: &str| tasks.iter().any(|t| t == s);
    // A driver can work tasks without ever answering the assignment. Once a
    // stop is under way, or a load is aboard, the job is theirs.
    if has("in_progress") || (has("completed") && has("pending")) {
        return Ok(None);
    }
    let finished = !tasks.is_empty() && !has("pending");

    let shipments: Vec<Uuid> = sqlx::query_scalar(
        "SELECT shipment_id FROM driver_ops.tasks WHERE route_id = $1
         UNION SELECT shipment_id FROM dispatch.route_stops WHERE route_id = $1
         UNION SELECT $2::uuid WHERE $2::uuid IS NOT NULL",
    )
    .bind(route_id)
    .bind(shipment_id)
    .fetch_all(&mut *tx)
    .await?;

    // A truck booking owns its shipment, and a home move is a named lead's,
    // booked ahead. Neither goes to the ordinary queue or loses its tasks.
    let protected: Vec<Uuid> = sqlx::query_scalar(
        "SELECT shipment_id FROM dispatch.dispatch_queue
          WHERE tenant_id = $1 AND shipment_id = ANY($2)
            AND (marketplace_booking_id IS NOT NULL OR service_type = 'home_move')",
    )
    .bind(tenant_id)
    .bind(&shipments)
    .fetch_all(&mut *tx)
    .await?;
    let releasable: Vec<Uuid> = if finished {
        Vec::new()
    } else {
        shipments.iter().copied().filter(|s| !protected.contains(s)).collect()
    };

    let requeued: Vec<Uuid> = sqlx::query_scalar(
        r#"UPDATE dispatch.dispatch_queue q
              SET status                 = 'pending',
                  dispatched_at          = NULL,
                  auto_dispatch_attempts = auto_dispatch_attempts + 1,
                  last_dispatch_error    = 'driver did not respond',
                  last_attempt_at        = NOW()
            WHERE q.tenant_id = $1 AND q.shipment_id = ANY($2)
              AND q.status = 'dispatched'
              AND q.marketplace_booking_id IS NULL
              -- Dispatched again since this assignment: someone else has it.
              AND (q.dispatched_at IS NULL OR q.dispatched_at <= $4 + INTERVAL '1 minute')
              AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                               WHERE t.shipment_id = q.shipment_id AND t.route_id <> $3
                                 AND t.status IN ('pending', 'in_progress'))
              AND NOT EXISTS (SELECT 1 FROM dispatch.task_offers o
                               WHERE o.shipment_id = q.shipment_id AND o.status = 'open')
            RETURNING q.shipment_id"#,
    )
    .bind(tenant_id)
    .bind(&releasable)
    .bind(route_id)
    .bind(assigned_at)
    .fetch_all(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO dispatch.shipment_drops (shipment_id, driver_id, route_id, tenant_id, dropped_at)
         SELECT s, $2, $3, $4, NOW() FROM UNNEST($1::uuid[]) AS s
         ON CONFLICT DO NOTHING",
    )
    .bind(&requeued)
    .bind(driver_id)
    .bind(route_id)
    .bind(tenant_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE driver_ops.tasks SET status = 'cancelled'
          WHERE route_id = $1 AND status = 'pending' AND shipment_id = ANY($2)",
    )
    .bind(route_id)
    .bind(&releasable)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE dispatch.driver_assignments
            SET status = 'cancelled', rejection_reason = 'orphaned: pending > stale threshold'
          WHERE id = $1",
    )
    .bind(assignment_id)
    .execute(&mut *tx)
    .await?;

    if !finished && protected.is_empty() {
        sqlx::query("DELETE FROM dispatch.route_stops WHERE route_id = $1")
            .bind(route_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE dispatch.routes SET status = 'cancelled'
              WHERE id = $1 AND status IN ('planned', 'in_progress')",
        )
        .bind(route_id)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(Some(ReleasedAssignment { assignment_id, tenant_id, driver_id, route_id, requeued }))
}
