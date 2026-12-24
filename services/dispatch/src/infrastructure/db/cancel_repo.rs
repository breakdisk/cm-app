//! Takes a dispatched shipment off its driver and puts it back in the queue,
//! in one transaction: for ops, and for a dispatch that could not be published.
//!
//! Setting the queue row to `pending` alone leaves the driver busy, still
//! holding the job while a second one can be sent. Refused once the driver has
//! the parcel.

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// `rejection_reason` of the assignment. The `: released` suffix is what
/// driver-ops reads to refuse a task that arrives after the release.
const OPS_REASON: &str = "ops: released";
const DISPATCH_FAILED_REASON: &str = "dispatch failed: released";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseCause {
    Ops,
    /// Publishing this assignment failed. Only what it made is released, and the
    /// driver is not passed over afterwards: they did nothing.
    DispatchFailed(Uuid),
}

/// A driver taken off the shipment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReleasedDriver {
    pub driver_id: Uuid,
    pub route_id:  Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelOutcome {
    /// Back to `pending`. Empty when nobody was on it.
    Released(Vec<ReleasedDriver>),
    /// No dispatched row of this tenant's.
    NotDispatched,
    /// A truck booking owns the row.
    MarketplaceBooking,
    AlreadyDelivered,
    ParcelWithDriver,
}

/// (route, task_type, status)
type Task = (Uuid, String, String);

fn is_open(status: &str) -> bool {
    matches!(status, "pending" | "in_progress")
}

/// Whether the load is aboard on this route: a delivery under way, or collected
/// and not yet ended (its delivery leg may not even have arrived).
fn has_parcel(tasks: &[Task], route: Uuid) -> bool {
    let on_route = |kind: &'static str| tasks.iter().filter(move |(r, k, _)| *r == route && k == kind);
    on_route("delivery").any(|(_, _, s)| s == "in_progress")
        || (on_route("pickup").any(|(_, _, s)| s == "completed")
            && on_route("delivery").all(|(_, _, s)| is_open(s)))
}

/// The assignment and its route end only when nothing else is on them.
pub(super) async fn close_idle(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    assignment_ids: &[Uuid],
    routes: &[Uuid],
    reason: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE dispatch.driver_assignments a SET status = 'cancelled', rejection_reason = $2
          WHERE a.id = ANY($1)
            AND NOT EXISTS (SELECT 1 FROM dispatch.route_stops s WHERE s.route_id = a.route_id)
            AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                             WHERE t.route_id = a.route_id AND t.status IN ('pending', 'in_progress'))",
    )
    .bind(assignment_ids)
    .bind(reason)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE dispatch.routes r SET status = 'cancelled'
          WHERE r.id = ANY($1) AND r.tenant_id = $2 AND r.status IN ('planned', 'in_progress')
            AND NOT EXISTS (SELECT 1 FROM dispatch.route_stops s WHERE s.route_id = r.id)
            AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                             WHERE t.route_id = r.id AND t.status IN ('pending', 'in_progress'))",
    )
    .bind(routes)
    .bind(tenant_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Locks the queue row, then the assignments, then the tasks, always in that
/// order, so a driver's action or a late task lands wholly before or after.
pub async fn release_dispatch(
    pool: &PgPool,
    tenant_id: Uuid,
    shipment_id: Uuid,
    cause: ReleaseCause,
) -> anyhow::Result<CancelOutcome> {
    let (only, reason, queue_error) = match cause {
        ReleaseCause::Ops => (None, OPS_REASON, "manually cancelled by ops"),
        ReleaseCause::DispatchFailed(id) => {
            (Some(id), DISPATCH_FAILED_REASON, "dispatch failed — returned to queue")
        }
    };
    let mut tx = pool.begin().await?;

    let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT status, marketplace_booking_id FROM dispatch.dispatch_queue
          WHERE shipment_id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .fetch_optional(&mut *tx)
    .await?;
    match row {
        Some((_, Some(_))) => return Ok(CancelOutcome::MarketplaceBooking),
        Some((status, None)) if status == "dispatched" => {}
        _ => return Ok(CancelOutcome::NotDispatched),
    }

    let assignments: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT a.id, a.driver_id, a.route_id FROM dispatch.driver_assignments a
          WHERE a.tenant_id = $1 AND a.status IN ('pending', 'accepted')
            AND (a.id = $3 OR ($3::uuid IS NULL AND (
                    a.shipment_id = $2
                 OR a.route_id IN (SELECT route_id FROM dispatch.route_stops WHERE shipment_id = $2
                                   UNION SELECT route_id FROM driver_ops.tasks
                                          WHERE shipment_id = $2 AND status IN ('pending', 'in_progress')))))
          ORDER BY a.id
          FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(shipment_id)
    .bind(only)
    .fetch_all(&mut *tx)
    .await?;

    let tasks: Vec<Task> = sqlx::query_as(
        "SELECT route_id, task_type, status FROM driver_ops.tasks WHERE shipment_id = $1
          ORDER BY id FOR UPDATE",
    )
    .bind(shipment_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut routes: Vec<Uuid> = assignments.iter().map(|(_, _, route)| *route).collect();
    // An assignment may have been freed earlier while its tasks stand.
    if only.is_none() {
        routes.extend(tasks.iter().filter(|(_, _, s)| is_open(s)).map(|(route, _, _)| *route));
    }
    routes.sort_unstable();
    routes.dedup();

    if tasks.iter().any(|(_, kind, s)| kind == "delivery" && s == "completed") {
        return Ok(CancelOutcome::AlreadyDelivered);
    }
    if routes.iter().any(|route| has_parcel(&tasks, *route)) {
        return Ok(CancelOutcome::ParcelWithDriver);
    }

    let cancelled: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE driver_ops.tasks SET status = 'cancelled'
          WHERE shipment_id = $1 AND route_id = ANY($2) AND status IN ('pending', 'in_progress')
          RETURNING driver_id, route_id",
    )
    .bind(shipment_id)
    .bind(&routes)
    .fetch_all(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM dispatch.route_stops WHERE shipment_id = $1 AND route_id = ANY($2)")
        .bind(shipment_id)
        .bind(&routes)
        .execute(&mut *tx)
        .await?;

    let assignment_ids: Vec<Uuid> = assignments.iter().map(|(id, _, _)| *id).collect();
    close_idle(&mut tx, tenant_id, &assignment_ids, &routes, reason).await?;

    let mut taken_off: Vec<ReleasedDriver> = assignments
        .iter()
        .map(|&(_, driver_id, route_id)| (driver_id, route_id))
        .chain(cancelled)
        .map(|(driver_id, route_id)| ReleasedDriver { driver_id, route_id })
        .collect();
    taken_off.sort_unstable();
    taken_off.dedup();

    // So the sweep does not hand it straight back. A dispatcher can still name them.
    if only.is_none() {
        for d in &taken_off {
            sqlx::query(
                "INSERT INTO dispatch.shipment_drops (shipment_id, driver_id, route_id, tenant_id, dropped_at)
                 VALUES ($1, $2, $3, $4, NOW()) ON CONFLICT DO NOTHING",
            )
            .bind(shipment_id)
            .bind(d.driver_id)
            .bind(d.route_id)
            .bind(tenant_id)
            .execute(&mut *tx)
            .await?;
        }
    }

    sqlx::query(
        "UPDATE dispatch.task_offers SET status = 'cancelled'
          WHERE shipment_id = $1 AND tenant_id = $2 AND status = 'open'",
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE dispatch.dispatch_queue
            SET status = 'pending', dispatched_at = NULL,
                last_dispatch_error = $3, last_attempt_at = NOW()
          WHERE shipment_id = $1 AND tenant_id = $2",
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .bind(queue_error)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(CancelOutcome::Released(taken_off))
}
