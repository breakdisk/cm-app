//! Store delivery jobs. Every change runs in one transaction with the event
//! that reports it, against rows locked for that transaction.
//!
//! Lock order, everywhere: store, queue row, job, then driver or assignment.

use chrono::{DateTime, Utc};
use logisticos_events::{
    envelope::Event,
    payloads::{PartnerJobChanged, PartnerStoreUpdated, StoreParcelChanged, TaskAssigned},
    topics,
};
use logisticos_types::Coordinates;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::outbox;
use crate::application::services::StopSequencer;
use crate::domain::entities::partner_job::{evidence_ok, JobStatus, PartnerJob};

const JOB_COLUMNS: &str = "id, tenant_id, shipment_id, awb, carrier_id, status, attempt_no,
    rider_user_id, route_id, task_id, parcel_status, parcel_version, rate_id, delivery_fee_cents,
    failed_attempt_fee_cents, currency, dest_lat, dest_lng, max_attempts, version";

const OPEN: &str = "status NOT IN ('delivered', 'returned', 'cancelled')";

#[derive(Debug, Clone)]
pub struct StoreReserveRequest {
    pub tenant_id: Uuid,
    pub shipment_id: Uuid,
    pub awb: String,
    pub carrier_id: Uuid,
    pub hub_id: Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreReserveRefusal {
    StoreNotActive,
    StoreAtCapacity,
    NoRate,
    CodNotSupported,
    ShipmentBusy,
    ShipmentNotEligible(&'static str),
}

impl StoreReserveRefusal {
    pub const fn code(self) -> &'static str {
        match self {
            Self::StoreNotActive => "store_not_active",
            Self::StoreAtCapacity => "store_at_capacity",
            Self::NoRate => "no_rate",
            Self::CodNotSupported => "cod_not_supported",
            Self::ShipmentBusy => "shipment_busy",
            Self::ShipmentNotEligible(_) => "shipment_not_eligible",
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::StoreNotActive => "This MicroHub is not taking parcels",
            Self::StoreAtCapacity => "This MicroHub is full for today",
            Self::NoRate => "This MicroHub has no agreed rate",
            Self::CodNotSupported => "Cash on delivery parcels cannot go to a MicroHub",
            Self::ShipmentBusy => "A driver or another MicroHub has this shipment",
            Self::ShipmentNotEligible(why) => why,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreReserveOutcome {
    Reserved { job_id: Uuid, status: JobStatus, max_attempts: i16 },
    Refused(StoreReserveRefusal),
}

/// How a rider's delivery ended, as driver-ops reported it.
#[derive(Debug, Clone)]
pub struct DeliveryOutcome {
    pub tenant_id: Uuid,
    pub task_id: Uuid,
    pub driver_id: Uuid,
    /// `None` for a completed delivery.
    pub failure: Option<FailedAttempt>,
}

#[derive(Debug, Clone)]
pub struct FailedAttempt {
    pub reason: Option<String>,
    pub gps: Option<(f64, f64)>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchRefusal {
    JobNotFound,
    JobNotAssignable(Uuid),
    RiderNotInStore,
    RiderBusy,
    StoreNotActive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchOutcome {
    /// Job ids in visiting order.
    Assigned { route_id: Uuid, assignment_id: Uuid, stops: Vec<Uuid> },
    Refused(BatchRefusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseOutcome {
    Released,
    NotFound,
    /// The parcel has moved on: only custody and delivery close the job now.
    TooLate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnassignOutcome {
    Unassigned,
    NotFound,
    NotAssigned,
}

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct JobListRow {
    pub job_id: Uuid,
    pub shipment_id: Uuid,
    pub awb: String,
    pub status: String,
    pub attempt_no: i32,
    pub max_attempts: i16,
    pub rider_user_id: Option<Uuid>,
    /// First name and last initial.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rider_name: Option<String>,
    pub version: i64,
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient_address: Option<String>,
}

fn job_from(row: &sqlx::postgres::PgRow) -> anyhow::Result<PartnerJob> {
    let status: String = row.try_get("status")?;
    Ok(PartnerJob {
        id: row.try_get("id")?,
        tenant_id: row.try_get("tenant_id")?,
        shipment_id: row.try_get("shipment_id")?,
        awb: row.try_get("awb")?,
        carrier_id: row.try_get("carrier_id")?,
        status: JobStatus::parse(&status)
            .ok_or_else(|| anyhow::anyhow!("unknown partner job status {status:?}"))?,
        attempt_no: row.try_get("attempt_no")?,
        rider_user_id: row.try_get("rider_user_id")?,
        route_id: row.try_get("route_id")?,
        task_id: row.try_get("task_id")?,
        parcel_status: row.try_get("parcel_status")?,
        parcel_version: row.try_get("parcel_version")?,
        rate_id: row.try_get("rate_id")?,
        delivery_fee_cents: row.try_get("delivery_fee_cents")?,
        failed_attempt_fee_cents: row.try_get("failed_attempt_fee_cents")?,
        currency: row.try_get("currency")?,
        dest_lat: row.try_get("dest_lat")?,
        dest_lng: row.try_get("dest_lng")?,
        max_attempts: row.try_get("max_attempts")?,
        version: row.try_get("version")?,
    })
}

/// The event for the job as it now stands.
async fn announce(
    conn: &mut PgConnection,
    job: &PartnerJob,
    evidence: bool,
    reason: Option<String>,
    at: DateTime<Utc>,
) -> anyhow::Result<()> {
    let data = PartnerJobChanged {
        job_id: job.id,
        tenant_id: job.tenant_id,
        shipment_id: job.shipment_id,
        awb: job.awb.clone(),
        carrier_id: job.carrier_id,
        status: job.status.as_str().into(),
        attempt_no: job.attempt_no,
        rider_user_id: job.rider_user_id,
        rate_id: job.rate_id,
        delivery_fee_cents: job.delivery_fee_cents,
        failed_attempt_fee_cents: job.failed_attempt_fee_cents,
        currency: job.currency.clone(),
        evidence_ok: evidence,
        reason,
        version: job.version,
        occurred_at: at,
    };
    let event = Event::new("dispatch", "partner.job.changed", job.tenant_id, data);
    outbox::enqueue(conn, topics::PARTNER_JOB_CHANGED, job.shipment_id, None, &event).await
}

/// Writes `job` over the row still in `from`, bumps its version and announces it.
async fn change(
    conn: &mut PgConnection,
    job: &mut PartnerJob,
    from: JobStatus,
    evidence: bool,
    reason: Option<String>,
    at: DateTime<Utc>,
) -> anyhow::Result<()> {
    job.version += 1;
    let written = sqlx::query(
        "UPDATE dispatch.partner_delivery_jobs
            SET status = $4, attempt_no = $5, rider_user_id = $6, route_id = $7, task_id = $8,
                version = $9, updated_at = NOW()
          WHERE id = $1 AND tenant_id = $2 AND status = $3",
    )
    .bind(job.id)
    .bind(job.tenant_id)
    .bind(from.as_str())
    .bind(job.status.as_str())
    .bind(job.attempt_no)
    .bind(job.rider_user_id)
    .bind(job.route_id)
    .bind(job.task_id)
    .bind(job.version)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    anyhow::ensure!(written == 1, "partner job {} moved while locked", job.id);
    announce(conn, job, evidence, reason, at).await
}

async fn lock_job(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    filter: &str,
    key: Uuid,
) -> anyhow::Result<Option<PartnerJob>> {
    sqlx::query(&format!(
        "SELECT {JOB_COLUMNS} FROM dispatch.partner_delivery_jobs
          WHERE tenant_id = $1 AND {filter} FOR UPDATE"
    ))
    .bind(tenant_id)
    .bind(key)
    .fetch_optional(conn)
    .await?
    .as_ref()
    .map(job_from)
    .transpose()
}

/// Takes the job's stop and unstarted task off its rider, wherever the
/// message that creates the task has got to.
async fn take_from_rider(conn: &mut PgConnection, job: &PartnerJob) -> anyhow::Result<()> {
    if let Some(route_id) = job.route_id {
        sqlx::query("DELETE FROM dispatch.route_stops WHERE route_id = $1 AND shipment_id = $2 AND tenant_id = $3")
            .bind(route_id)
            .bind(job.shipment_id)
            .bind(job.tenant_id)
            .execute(&mut *conn)
            .await?;
    }
    if let (Some(task_id), Some(route_id), Some(rider)) = (job.task_id, job.route_id, job.rider_user_id) {
        // A cancelled row under the task's id: driver-ops inserts with ON
        // CONFLICT DO NOTHING, so a message still on its way creates nothing.
        // It carries no contact. Waits for an insert already in progress.
        sqlx::query(
            "INSERT INTO driver_ops.tasks
                (id, driver_id, route_id, shipment_id, task_type, sequence, status, address_line1, city,
                 customer_name, customer_phone, tracking_number)
             SELECT $1, d.id, $3, $4, 'delivery', 0, 'cancelled', '', '', '', '', $6
               FROM driver_ops.drivers d WHERE d.id = $2 AND d.tenant_id = $5
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(task_id)
        .bind(rider)
        .bind(route_id)
        .bind(job.shipment_id)
        .bind(job.tenant_id)
        .bind(&job.awb)
        .execute(&mut *conn)
        .await?;
        // A second statement, so it sees a row the insert waited for.
        sqlx::query(
            "UPDATE driver_ops.tasks t SET status = 'cancelled'
               FROM driver_ops.drivers d
              WHERE t.driver_id = d.id AND d.tenant_id = $3
                AND t.id = $1 AND t.shipment_id = $2 AND t.status IN ('pending', 'in_progress')",
        )
        .bind(task_id)
        .bind(job.shipment_id)
        .bind(job.tenant_id)
        .execute(&mut *conn)
        .await?;
        // Drop what is not being published right now, without waiting for
        // the broker. The cancelled row covers the rest.
        sqlx::query(
            "DELETE FROM dispatch.outbox WHERE tenant_id = $2 AND seq IN (
                SELECT seq FROM dispatch.outbox
                 WHERE tenant_id = $2 AND task_id = $1 AND published_at IS NULL
                 FOR UPDATE SKIP LOCKED)",
        )
        .bind(task_id)
        .bind(job.tenant_id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Frees the rider once none of the route's jobs is still with them.
async fn close_if_idle(conn: &mut PgConnection, tenant_id: Uuid, route_id: Uuid) -> anyhow::Result<()> {
    // Lock first: two jobs ending at once must not each see the other as open.
    sqlx::query("SELECT id FROM dispatch.driver_assignments WHERE route_id = $1 AND tenant_id = $2 FOR UPDATE")
        .bind(route_id)
        .bind(tenant_id)
        .execute(&mut *conn)
        .await?;
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM dispatch.partner_delivery_jobs
                         WHERE tenant_id = $1 AND route_id = $2
                           AND status IN ('assigned', 'out_for_delivery'))",
    )
    .bind(tenant_id)
    .bind(route_id)
    .fetch_one(&mut *conn)
    .await?;
    if busy {
        return Ok(());
    }
    sqlx::query(
        "UPDATE dispatch.driver_assignments SET status = 'completed'
          WHERE route_id = $1 AND tenant_id = $2 AND status IN ('pending', 'accepted')",
    )
    .bind(route_id)
    .bind(tenant_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "UPDATE dispatch.routes SET status = 'completed', completed_at = NOW(), updated_at = NOW()
          WHERE id = $1 AND tenant_id = $2 AND status IN ('planned', 'in_progress')",
    )
    .bind(route_id)
    .bind(tenant_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn lock_queue_rows(conn: &mut PgConnection, tenant_id: Uuid, shipment_ids: &[Uuid]) -> anyhow::Result<()> {
    sqlx::query(
        "SELECT shipment_id FROM dispatch.dispatch_queue
          WHERE tenant_id = $1 AND shipment_id = ANY($2) ORDER BY shipment_id FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(shipment_ids)
    .execute(conn)
    .await?;
    Ok(())
}

/// Takes the queue rows, then the open jobs, before a caller touches anything
/// that comes after them in the lock order.
pub(crate) async fn lock_shipments(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    shipment_ids: &[Uuid],
) -> anyhow::Result<()> {
    lock_queue_rows(&mut *conn, tenant_id, shipment_ids).await?;
    sqlx::query(&format!(
        "SELECT id FROM dispatch.partner_delivery_jobs
          WHERE tenant_id = $1 AND shipment_id = ANY($2) AND {OPEN} ORDER BY id FOR UPDATE"
    ))
    .bind(tenant_id)
    .bind(shipment_ids)
    .execute(conn)
    .await?;
    Ok(())
}

/// The shipment was cancelled. A parcel the hub still holds ends here; one that
/// has left must come back first. Called inside the cancellation's transaction.
/// Returns what the open job became, if there was one.
pub(crate) async fn cancel_in_tx(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    shipment_id: Uuid,
) -> anyhow::Result<Option<JobStatus>> {
    let Some(mut job) = open_job(conn, tenant_id, shipment_id).await? else { return Ok(None) };
    let from = job.status;
    if from == JobStatus::ReturnPending {
        return Ok(Some(from));
    }
    let at_hub = from == JobStatus::Reserved
        && !job.parcel_reported()
        && job.parcel_status.as_deref() != Some("in_transit");
    job.status = if at_hub { JobStatus::Cancelled } else { JobStatus::ReturnPending };
    take_from_rider(conn, &job).await?;
    job.task_id = None;
    let route = job.route_id;
    change(conn, &mut job, from, false, Some("shipment_cancelled".into()), Utc::now()).await?;
    if let Some(route) = route {
        close_if_idle(conn, tenant_id, route).await?;
    }
    Ok(Some(job.status))
}

/// The shipment's open job, locked.
pub(crate) async fn open_job(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    shipment_id: Uuid,
) -> anyhow::Result<Option<PartnerJob>> {
    lock_job(conn, tenant_id, &format!("shipment_id = $2 AND {OPEN}"), shipment_id).await
}

/// Who or what else is on a shipment, for a caller holding its queue row's lock.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct Holders {
    pub delivered: bool,
    pub open_task: bool,
    had_task: bool,
    handed_over: bool,
    pub open_offer: bool,
    pub in_flight: bool,
    was_returned: bool,
    pub with_carrier: bool,
}

pub(crate) async fn holders_under_lock(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    shipment_id: Uuid,
) -> anyhow::Result<Holders> {
    Ok(sqlx::query_as(
        "SELECT
            EXISTS (SELECT 1 FROM driver_ops.tasks t WHERE t.shipment_id = $1
                      AND t.task_type = 'delivery' AND t.status = 'completed') AS delivered,
            EXISTS (SELECT 1 FROM driver_ops.tasks t WHERE t.shipment_id = $1
                      AND t.status IN ('pending', 'in_progress')) AS open_task,
            EXISTS (SELECT 1 FROM driver_ops.tasks t WHERE t.shipment_id = $1) AS had_task,
            -- The hub scan ended the first driver's leg after the last dispatch.
            EXISTS (SELECT 1 FROM driver_ops.tasks t JOIN dispatch.dispatch_queue q
                      ON q.shipment_id = t.shipment_id AND q.tenant_id = $2
                     WHERE t.shipment_id = $1 AND t.status = 'handed_to_hub'
                       AND (q.dispatched_at IS NULL OR t.completed_at >= q.dispatched_at)) AS handed_over,
            EXISTS (SELECT 1 FROM dispatch.task_offers o WHERE o.shipment_id = $1
                      AND o.tenant_id = $2 AND o.status = 'open') AS open_offer,
            -- Assigned, but driver-ops has not written the task yet.
            EXISTS (SELECT 1 FROM dispatch.driver_assignments a
                     WHERE a.tenant_id = $2 AND a.status IN ('pending', 'accepted')
                       AND (a.shipment_id = $1 OR EXISTS (SELECT 1 FROM dispatch.route_stops s
                             WHERE s.route_id = a.route_id AND s.shipment_id = $1))
                       AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                                        WHERE t.route_id = a.route_id AND t.shipment_id = $1)) AS in_flight,
            EXISTS (SELECT 1 FROM dispatch.partner_delivery_jobs j WHERE j.shipment_id = $1
                      AND j.tenant_id = $2 AND j.status = 'returned') AS was_returned,
            EXISTS (SELECT 1 FROM dispatch.handled_hub_dispatches h WHERE h.shipment_id = $1
                      AND h.tenant_id = $2 AND h.answer = 'carrier') AS with_carrier",
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .fetch_one(conn)
    .await?)
}

/// A `dispatched` row with nothing to show may be a dispatch in progress.
/// `settled`: it was dispatched more than a moment ago.
pub(crate) fn claimed_only(queue_status: &str, settled: bool, h: &Holders) -> bool {
    queue_status == "dispatched" && !h.was_returned && !h.handed_over && !(settled && h.had_task)
}

/// A store rider dropped their route: what they had not scanned out goes back
/// to the store's shelf. Called inside the drop's transaction.
pub(crate) async fn drop_in_tx(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    rider: Uuid,
    route_id: Uuid,
    shipment_ids: &[Uuid],
) -> anyhow::Result<()> {
    for shipment_id in shipment_ids {
        let Some(mut job) = lock_job(conn, tenant_id, "shipment_id = $2 AND status = 'assigned'", *shipment_id).await?
        else {
            continue;
        };
        if job.route_id != Some(route_id) || job.rider_user_id != Some(rider) {
            continue;
        }
        job.status = JobStatus::AtStore;
        job.rider_user_id = None;
        job.route_id = None;
        job.task_id = None;
        change(conn, &mut job, JobStatus::Assigned, false, Some("dropped_by_rider".into()), Utc::now()).await?;
        close_if_idle(conn, tenant_id, route_id).await?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct PgPartnerJobRepository {
    pool: PgPool,
}

impl PgPartnerJobRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Keeps the newest version of a store. An older or repeated one is ignored.
    pub async fn upsert_store(&self, s: &PartnerStoreUpdated) -> anyhow::Result<bool> {
        let rate = s.rate.as_ref();
        let written = sqlx::query(
            "INSERT INTO dispatch.store_projection AS p
                (carrier_id, tenant_id, name, status, lat, lng, daily_capacity, max_weight_g,
                 rate_id, delivery_fee_cents, failed_attempt_fee_cents, currency, version, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)
             ON CONFLICT (carrier_id) DO UPDATE SET
                name = EXCLUDED.name, status = EXCLUDED.status, lat = EXCLUDED.lat, lng = EXCLUDED.lng,
                daily_capacity = EXCLUDED.daily_capacity, max_weight_g = EXCLUDED.max_weight_g,
                rate_id = EXCLUDED.rate_id, delivery_fee_cents = EXCLUDED.delivery_fee_cents,
                failed_attempt_fee_cents = EXCLUDED.failed_attempt_fee_cents,
                currency = EXCLUDED.currency, version = EXCLUDED.version, updated_at = EXCLUDED.updated_at
             WHERE p.tenant_id = EXCLUDED.tenant_id AND p.version < EXCLUDED.version",
        )
        .bind(s.carrier_id)
        .bind(s.tenant_id)
        .bind(&s.name)
        .bind(&s.status)
        .bind(s.lat)
        .bind(s.lng)
        .bind(s.daily_capacity)
        .bind(s.max_weight_g)
        .bind(rate.map(|r| r.rate_id))
        .bind(rate.map(|r| r.delivery_fee_cents))
        .bind(rate.map(|r| r.failed_attempt_fee_cents))
        .bind(rate.map(|r| r.currency.as_str()))
        .bind(s.version)
        .bind(s.updated_at)
        .execute(&self.pool)
        .await?
        .rows_affected();
        Ok(written == 1)
    }

    pub async fn reserve(&self, req: &StoreReserveRequest) -> anyhow::Result<StoreReserveOutcome> {
        use StoreReserveOutcome::Refused;
        use StoreReserveRefusal as R;
        let mut tx = self.pool.begin().await?;

        // Lock order: store (capacity), then the queue row (the shipment).
        let store = sqlx::query(
            "SELECT status, daily_capacity, max_weight_g, rate_id, delivery_fee_cents,
                    failed_attempt_fee_cents, currency
               FROM dispatch.store_projection
              WHERE carrier_id = $1 AND tenant_id = $2 FOR UPDATE",
        )
        .bind(req.carrier_id)
        .bind(req.tenant_id)
        .fetch_optional(&mut *tx)
        .await?;

        let queued = sqlx::query(
            "SELECT status, cod_amount_cents, service_type, marketplace_booking_id, dest_lat, dest_lng,
                    tracking_number, weight_grams,
                    COALESCE(dispatched_at < NOW() - INTERVAL '2 minutes', true) AS settled
               FROM dispatch.dispatch_queue
              WHERE shipment_id = $1 AND tenant_id = $2 FOR UPDATE",
        )
        .bind(req.shipment_id)
        .bind(req.tenant_id)
        .fetch_optional(&mut *tx)
        .await?;

        let filter = format!("shipment_id = $2 AND {OPEN}");
        if let Some(job) = lock_job(&mut tx, req.tenant_id, &filter, req.shipment_id).await? {
            return Ok(if job.carrier_id == req.carrier_id {
                StoreReserveOutcome::Reserved { job_id: job.id, status: job.status, max_attempts: job.max_attempts }
            } else {
                Refused(R::ShipmentBusy)
            });
        }

        let Some(store) = store else { return Ok(Refused(R::StoreNotActive)) };
        if store.try_get::<String, _>("status")? != "active" {
            return Ok(Refused(R::StoreNotActive));
        }
        let (Some(rate_id), Some(fee), Some(failed_fee), Some(currency)) = (
            store.try_get::<Option<Uuid>, _>("rate_id")?,
            store.try_get::<Option<i64>, _>("delivery_fee_cents")?,
            store.try_get::<Option<i64>, _>("failed_attempt_fee_cents")?,
            store.try_get::<Option<String>, _>("currency")?,
        ) else {
            return Ok(Refused(R::NoRate));
        };

        // No row, no way to know whether it is COD, whose it is or where it goes.
        let Some(q) = queued else {
            return Ok(Refused(R::ShipmentNotEligible(
                "Dispatch has no record of this shipment, so it cannot tell whether it is cash on delivery",
            )));
        };
        let status: String = q.try_get("status")?;
        let cancelled: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatch.shipment_cancellations
                             WHERE shipment_id = $1 AND tenant_id = $2)",
        )
        .bind(req.shipment_id)
        .bind(req.tenant_id)
        .fetch_one(&mut *tx)
        .await?;
        if cancelled || status == "cancelled" {
            return Ok(Refused(R::ShipmentNotEligible("The shipment is cancelled")));
        }
        if status != "pending" && status != "dispatched"
            || q.try_get::<Option<Uuid>, _>("marketplace_booking_id")?.is_some()
            || q.try_get::<String, _>("service_type")? == "home_move"
        {
            return Ok(Refused(R::ShipmentNotEligible("The shipment is not one a MicroHub can deliver")));
        }
        if q.try_get::<Option<i64>, _>("cod_amount_cents")?.is_some_and(|c| c != 0) {
            return Ok(Refused(R::CodNotSupported));
        }
        if q.try_get::<Option<String>, _>("tracking_number")?.is_some_and(|t| t != req.awb) {
            return Ok(Refused(R::ShipmentNotEligible("The AWB does not match the shipment")));
        }
        let (Some(dest_lat), Some(dest_lng)) = (
            q.try_get::<Option<f64>, _>("dest_lat")?,
            q.try_get::<Option<f64>, _>("dest_lng")?,
        ) else {
            return Ok(Refused(R::ShipmentNotEligible("The delivery address has no map position")));
        };
        let max_weight: i64 = store.try_get("max_weight_g")?;
        if max_weight > 0 && q.try_get::<i64, _>("weight_grams")? > max_weight {
            return Ok(Refused(R::ShipmentNotEligible("The parcel is too heavy for this MicroHub")));
        }

        // Under the queue row's lock, which the carrier fallback also takes.
        let holders = holders_under_lock(&mut tx, req.tenant_id, req.shipment_id).await?;
        if holders.with_carrier {
            return Ok(Refused(R::ShipmentBusy));
        }
        if holders.delivered {
            return Ok(Refused(R::ShipmentNotEligible("The shipment is already delivered")));
        }
        if claimed_only(&status, q.try_get("settled")?, &holders)
            || holders.open_task
            || holders.open_offer
            || holders.in_flight
        {
            return Ok(Refused(R::ShipmentBusy));
        }

        // Under the store's lock: today's intake plus whatever it still holds.
        let held: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM dispatch.partner_delivery_jobs
              WHERE tenant_id = $1 AND carrier_id = $2 AND status <> 'cancelled'
                AND ({OPEN} OR created_at >= date_trunc('day', NOW(), 'UTC'))"
        ))
        .bind(req.tenant_id)
        .bind(req.carrier_id)
        .fetch_one(&mut *tx)
        .await?;
        if held >= i64::from(store.try_get::<i32, _>("daily_capacity")?) {
            return Ok(Refused(R::StoreAtCapacity));
        }

        let row = sqlx::query(&format!(
            "INSERT INTO dispatch.partner_delivery_jobs
                (tenant_id, shipment_id, awb, carrier_id, hub_id, status, rate_id,
                 delivery_fee_cents, failed_attempt_fee_cents, currency, dest_lat, dest_lng,
                 prior_queue_status)
             VALUES ($1,$2,$3,$4,$5,'reserved',$6,$7,$8,$9,$10,$11,$12)
             RETURNING {JOB_COLUMNS}"
        ))
        .bind(req.tenant_id)
        .bind(req.shipment_id)
        .bind(&req.awb)
        .bind(req.carrier_id)
        .bind(req.hub_id)
        .bind(rate_id)
        .bind(fee)
        .bind(failed_fee)
        .bind(currency)
        .bind(dest_lat)
        .bind(dest_lng)
        .bind(&status)
        .fetch_one(&mut *tx)
        .await?;
        let job = job_from(&row)?;
        sqlx::query(
            "UPDATE dispatch.dispatch_queue SET status = 'partner_fulfilment'
              WHERE shipment_id = $1 AND tenant_id = $2",
        )
        .bind(req.shipment_id)
        .bind(req.tenant_id)
        .execute(&mut *tx)
        .await?;
        announce(&mut tx, &job, false, None, Utc::now()).await?;
        tx.commit().await?;
        Ok(StoreReserveOutcome::Reserved { job_id: job.id, status: job.status, max_attempts: job.max_attempts })
    }

    /// Undoes a reservation the hub could not use. Harmless to repeat.
    pub async fn release(&self, tenant_id: Uuid, job_id: Uuid) -> anyhow::Result<ReleaseOutcome> {
        let mut tx = self.pool.begin().await?;
        let shipment: Option<Uuid> = sqlx::query_scalar(
            "SELECT shipment_id FROM dispatch.partner_delivery_jobs WHERE id = $1 AND tenant_id = $2",
        )
        .bind(job_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(shipment) = shipment else { return Ok(ReleaseOutcome::NotFound) };
        lock_queue_rows(&mut tx, tenant_id, &[shipment]).await?;
        let Some(mut job) = lock_job(&mut tx, tenant_id, "id = $2", job_id).await? else {
            return Ok(ReleaseOutcome::NotFound);
        };
        match job.status {
            JobStatus::Cancelled => return Ok(ReleaseOutcome::Released),
            JobStatus::Reserved => {}
            _ => return Ok(ReleaseOutcome::TooLate),
        }
        job.status = JobStatus::Cancelled;
        change(&mut tx, &mut job, JobStatus::Reserved, false, Some("released".into()), Utc::now()).await?;
        sqlx::query(
            "UPDATE dispatch.dispatch_queue q SET status = j.prior_queue_status
               FROM dispatch.partner_delivery_jobs j
              WHERE j.id = $1 AND j.tenant_id = $2 AND q.shipment_id = j.shipment_id
                AND q.tenant_id = j.tenant_id AND q.status = 'partner_fulfilment'",
        )
        .bind(job_id)
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ReleaseOutcome::Released)
    }

    /// One store's jobs, newest first. Recipient name and address only for
    /// `with_contacts`, and only while the store holds the job.
    pub async fn list(
        &self,
        tenant_id: Uuid,
        carrier_id: Uuid,
        status: Option<JobStatus>,
        with_contacts: bool,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<(Vec<JobListRow>, i64)> {
        const HELD: &str = "('at_store', 'assigned', 'out_for_delivery', 'failed')";
        let status = status.map(JobStatus::as_str);
        let rows = sqlx::query_as::<_, JobListRow>(&format!(
            "SELECT j.id AS job_id, j.shipment_id, j.awb, j.status, j.attempt_no, j.max_attempts,
                    j.rider_user_id, j.version, j.created_at,
                    NULLIF(concat_ws(' ', NULLIF(btrim(d.first_name), ''),
                                     NULLIF(left(btrim(d.last_name), 1), '') || '.'), '') AS rider_name,
                    CASE WHEN $4 AND j.status IN {HELD} THEN q.customer_name END AS recipient_name,
                    CASE WHEN $4 AND j.status IN {HELD}
                         THEN concat_ws(', ', NULLIF(q.dest_address_line1, ''), NULLIF(q.dest_city, ''))
                    END AS recipient_address
               FROM dispatch.partner_delivery_jobs j
               LEFT JOIN dispatch.dispatch_queue q
                      ON q.shipment_id = j.shipment_id AND q.tenant_id = j.tenant_id
               LEFT JOIN driver_ops.drivers d
                      ON d.user_id = j.rider_user_id AND d.tenant_id = j.tenant_id
              WHERE j.tenant_id = $1 AND j.carrier_id = $2 AND ($3::text IS NULL OR j.status = $3)
              ORDER BY j.created_at DESC, j.id
              LIMIT $5 OFFSET $6"
        ))
        .bind(tenant_id)
        .bind(carrier_id)
        .bind(status)
        .bind(with_contacts)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await?;
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM dispatch.partner_delivery_jobs
              WHERE tenant_id = $1 AND carrier_id = $2 AND ($3::text IS NULL OR status = $3)",
        )
        .bind(tenant_id)
        .bind(carrier_id)
        .bind(status)
        .fetch_one(&self.pool)
        .await?;
        Ok((rows, total))
    }

    /// One route, one accepted assignment and a delivery task per stop, all or
    /// nothing. No pickup leg and no gig pay. The caller has checked the ids
    /// are distinct and within the batch limit.
    pub async fn create_batch(
        &self,
        tenant_id: Uuid,
        carrier_id: Uuid,
        rider: Uuid,
        job_ids: &[Uuid],
        sequencer: &dyn StopSequencer,
    ) -> anyhow::Result<BatchOutcome> {
        use BatchOutcome::Refused;
        let mut tx = self.pool.begin().await?;

        // Shared lock: a suspension waits for this batch, or is seen by it.
        let store: Option<(String, String, f64, f64)> = sqlx::query_as(
            "SELECT status, name, lat, lng FROM dispatch.store_projection
              WHERE carrier_id = $1 AND tenant_id = $2 FOR SHARE",
        )
        .bind(carrier_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        // A paused store finishes what it holds.
        let Some((_, store_name, store_lat, store_lng)) =
            store.filter(|s| matches!(s.0.as_str(), "active" | "paused"))
        else {
            return Ok(Refused(BatchRefusal::StoreNotActive));
        };

        let rows = sqlx::query(&format!(
            "SELECT {JOB_COLUMNS} FROM dispatch.partner_delivery_jobs
              WHERE tenant_id = $1 AND carrier_id = $2 AND id = ANY($3)
              ORDER BY id FOR UPDATE"
        ))
        .bind(tenant_id)
        .bind(carrier_id)
        .bind(job_ids)
        .fetch_all(&mut *tx)
        .await?;
        if rows.len() != job_ids.len() || rows.is_empty() {
            return Ok(Refused(BatchRefusal::JobNotFound));
        }
        let mut jobs = rows.iter().map(job_from).collect::<anyhow::Result<Vec<_>>>()?;
        if let Some(j) = jobs.iter().find(|j| j.status != JobStatus::AtStore || j.parcel_reported()) {
            return Ok(Refused(BatchRefusal::JobNotAssignable(j.id)));
        }

        let member: Option<Uuid> = sqlx::query_scalar(
            "SELECT user_id FROM driver_ops.drivers
              WHERE user_id = $1 AND tenant_id = $2 AND carrier_id = $3 AND is_active
              FOR SHARE",
        )
        .bind(rider)
        .bind(tenant_id)
        .bind(carrier_id)
        .fetch_optional(&mut *tx)
        .await?;
        if member.is_none() {
            return Ok(Refused(BatchRefusal::RiderNotInStore));
        }
        let busy: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatch.driver_assignments
                             WHERE driver_id = $1 AND status IN ('pending', 'accepted'))",
        )
        .bind(rider)
        .fetch_one(&mut *tx)
        .await?;
        if busy {
            return Ok(Refused(BatchRefusal::RiderBusy));
        }

        let points: Vec<Coordinates> =
            jobs.iter().map(|j| Coordinates { lat: j.dest_lat, lng: j.dest_lng }).collect();
        let order = sequencer.order(Coordinates { lat: store_lat, lng: store_lng }, &points);

        let (route_id, assignment_id) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query(
            "INSERT INTO dispatch.routes
                (id, tenant_id, driver_id, vehicle_id, status, total_distance_km,
                 estimated_duration_minutes, created_at, started_at)
             VALUES ($1, $2, $3, $4, 'in_progress', 0, 0, NOW(), NOW())",
        )
        .bind(route_id)
        .bind(tenant_id)
        .bind(rider)
        .bind(Uuid::nil())
        .execute(&mut *tx)
        .await?;
        // Accepted at once: the manager assigned it, and the unanswered-job
        // cleanup must not free a rider who holds parcels.
        let inserted = sqlx::query(
            "INSERT INTO dispatch.driver_assignments
                (id, tenant_id, driver_id, route_id, status, assigned_at, accepted_at, expected_tasks)
             VALUES ($1, $2, $3, $4, 'accepted', NOW(), NOW(), $5)",
        )
        .bind(assignment_id)
        .bind(tenant_id)
        .bind(rider)
        .bind(route_id)
        .bind(i32::try_from(jobs.len())?)
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            if e.as_database_error().and_then(|d| d.code()).is_some_and(|c| c == "23505") {
                return Ok(Refused(BatchRefusal::RiderBusy));
            }
            return Err(e.into());
        }

        let mut stops = Vec::with_capacity(order.len());
        for (position, index) in order.into_iter().enumerate() {
            let job = &mut jobs[index];
            let sequence = i32::try_from(position + 1)?;
            let task_id = Uuid::new_v4();
            let dest = sqlx::query(
                "SELECT customer_id, customer_name, customer_phone, customer_email, dest_address_line1,
                        dest_city, dest_province, dest_postal_code, weight_grams
                   FROM dispatch.dispatch_queue WHERE shipment_id = $1 AND tenant_id = $2",
            )
            .bind(job.shipment_id)
            .bind(tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            let line1: String = dest.try_get("dest_address_line1")?;
            let city: String = dest.try_get("dest_city")?;
            let province: String = dest.try_get("dest_province")?;
            sqlx::query(
                "INSERT INTO dispatch.route_stops
                    (route_id, tenant_id, shipment_id, sequence, stop_type,
                     address_line1, address_city, address_province, lat, lng)
                 VALUES ($1, $2, $3, $4, 'delivery', $5, $6, $7, $8, $9)",
            )
            .bind(route_id)
            .bind(tenant_id)
            .bind(job.shipment_id)
            .bind(sequence)
            .bind(&line1)
            .bind(&city)
            .bind(&province)
            .bind(job.dest_lat)
            .bind(job.dest_lng)
            .execute(&mut *tx)
            .await?;

            // The merchant, the contents and the notes stay off a store's
            // phone: the sender shown is the store itself.
            let task = TaskAssigned {
                task_id,
                assignment_id,
                shipment_id: job.shipment_id,
                route_id,
                driver_id: rider,
                tenant_id,
                sequence,
                task_type: "delivery".into(),
                address_line1: line1,
                address_city: city,
                address_province: province,
                address_postal_code: dest.try_get("dest_postal_code")?,
                address_lat: Some(job.dest_lat),
                address_lng: Some(job.dest_lng),
                customer_name: dest.try_get("customer_name")?,
                customer_phone: dest.try_get("customer_phone")?,
                cod_amount_cents: None,
                special_instructions: None,
                tracking_number: job.awb.clone(),
                customer_email: dest.try_get::<Option<String>, _>("customer_email")?.unwrap_or_default(),
                customer_id: Some(dest.try_get("customer_id")?),
                merchant_name: store_name.clone(),
                delivery_category: "parcel".into(),
                weight_grams: u32::try_from(dest.try_get::<i64, _>("weight_grams")?).unwrap_or(0),
                pickup_lat: Some(store_lat),
                pickup_lng: Some(store_lng),
                delivery_lat: Some(job.dest_lat),
                delivery_lng: Some(job.dest_lng),
                // Zero, not None: the store pays its own riders.
                payout_cents: Some(0),
                // Not linked: a partner link opens the whole shipment record.
                driver_carrier_id: None,
            };
            let event = Event::new("dispatch", "task.assigned", tenant_id, task);
            outbox::enqueue(&mut tx, topics::TASK_ASSIGNED, tenant_id, Some(task_id), &event).await?;

            job.status = JobStatus::Assigned;
            job.rider_user_id = Some(rider);
            job.route_id = Some(route_id);
            job.task_id = Some(task_id);
            change(&mut tx, job, JobStatus::AtStore, false, None, Utc::now()).await?;
            stops.push(job.id);
        }
        tx.commit().await?;
        Ok(BatchOutcome::Assigned { route_id, assignment_id, stops })
    }

    /// Takes a parcel back off a rider before it is scanned out.
    pub async fn unassign(&self, tenant_id: Uuid, carrier_id: Uuid, job_id: Uuid) -> anyhow::Result<UnassignOutcome> {
        let mut tx = self.pool.begin().await?;
        let Some(mut job) = lock_job(&mut tx, tenant_id, "id = $2", job_id)
            .await?
            .filter(|j| j.carrier_id == carrier_id)
        else {
            return Ok(UnassignOutcome::NotFound);
        };
        if job.status != JobStatus::Assigned {
            return Ok(UnassignOutcome::NotAssigned);
        }
        take_from_rider(&mut tx, &job).await?;
        let route = job.route_id;
        job.status = JobStatus::AtStore;
        job.rider_user_id = None;
        job.route_id = None;
        job.task_id = None;
        change(&mut tx, &mut job, JobStatus::Assigned, false, None, Utc::now()).await?;
        if let Some(route) = route {
            close_if_idle(&mut tx, tenant_id, route).await?;
        }
        tx.commit().await?;
        Ok(UnassignOutcome::Unassigned)
    }

    /// Applies a custody scan. Returns `true` if the job changed state.
    pub async fn apply_parcel(&self, p: &StoreParcelChanged) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        lock_queue_rows(&mut tx, p.tenant_id, &[p.shipment_id]).await?;
        let Some(mut job) = lock_job(&mut tx, p.tenant_id, "id = $2", p.job_id)
            .await?
            .filter(|j| j.carrier_id == p.carrier_id && j.shipment_id == p.shipment_id)
        else {
            tracing::warn!(job_id = %p.job_id, "store parcel scan matches no job");
            return Ok(false);
        };
        if p.version <= job.parcel_version {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE dispatch.partner_delivery_jobs SET parcel_status = $3, parcel_version = $4
              WHERE id = $1 AND tenant_id = $2",
        )
        .bind(job.id)
        .bind(job.tenant_id)
        .bind(&p.status)
        .bind(p.version)
        .execute(&mut *tx)
        .await?;

        use JobStatus as S;
        let from = job.status;
        let at = p.device_timestamp.unwrap_or(p.occurred_at);
        let route = job.route_id;
        let mut reason = None;
        let to = match (p.status.as_str(), from) {
            ("received", S::Reserved | S::Failed) => Some(S::AtStore),
            // Back on the shelf with no outcome yet, so no attempt is counted.
            // The task id stays, so a late report from the rider is still
            // recorded, and counts it then.
            ("received", S::OutForDelivery) => {
                job.attempt_no -= 1;
                take_from_rider(&mut tx, &job).await?;
                Some(S::AtStore)
            }
            // It left the hub although the shipment was cancelled: bring it back.
            ("in_transit" | "received", S::Cancelled) => {
                let replaced: bool = sqlx::query_scalar(&format!(
                    "SELECT EXISTS (SELECT 1 FROM dispatch.partner_delivery_jobs
                                     WHERE shipment_id = $1 AND tenant_id = $2 AND {OPEN})"
                ))
                .bind(job.shipment_id)
                .bind(job.tenant_id)
                .fetch_one(&mut *tx)
                .await?;
                reason = Some("shipment_cancelled".into());
                (!replaced).then_some(S::ReturnPending)
            }
            ("with_rider", S::Assigned) if p.rider_user_id == job.rider_user_id => {
                job.attempt_no += 1;
                Some(S::OutForDelivery)
            }
            ("with_rider", S::Assigned | S::AtStore) => {
                tracing::warn!(job_id = %job.id, "scan-out to a rider the job is not assigned to");
                None
            }
            // The hub has it back, whatever the job was waiting for.
            ("returned", from) if from.is_open() => {
                if from != S::ReturnPending {
                    take_from_rider(&mut tx, &job).await?;
                    job.task_id = None;
                }
                Some(S::Returned)
            }
            // A rider not yet scanned out gives it up. One who is out keeps it
            // until their own report.
            ("missing" | "damaged", S::Assigned) => {
                take_from_rider(&mut tx, &job).await?;
                job.rider_user_id = None;
                job.route_id = None;
                job.task_id = None;
                reason = Some(p.status.clone());
                Some(S::AtStore)
            }
            _ => None,
        };
        let changed = if let Some(to) = to {
            job.status = to;
            change(&mut tx, &mut job, from, false, reason, at).await?;
            if let Some(route) = route {
                close_if_idle(&mut tx, job.tenant_id, route).await?;
            }
            if to == S::Returned {
                // Held for ops: the usual cancel-dispatch or a new hub request
                // moves it on. It is never re-dispatched by itself.
                sqlx::query(
                    "UPDATE dispatch.dispatch_queue
                        SET status = 'dispatched', dispatched_at = NOW(),
                            last_dispatch_error = 'returned by a MicroHub — needs ops', last_attempt_at = NOW()
                      WHERE shipment_id = $1 AND tenant_id = $2 AND status = 'partner_fulfilment'",
                )
                .bind(job.shipment_id)
                .bind(job.tenant_id)
                .execute(&mut *tx)
                .await?;
            }
            true
        } else {
            false
        };
        tx.commit().await?;
        Ok(changed)
    }

    /// Records a delivery or a failed attempt for the job whose task this is.
    /// The task id is cleared with it, so a repeat matches nothing.
    pub async fn apply_outcome(&self, o: &DeliveryOutcome) -> anyhow::Result<bool> {
        use JobStatus as S;
        let mut tx = self.pool.begin().await?;
        let Some(mut job) = lock_job(&mut tx, o.tenant_id, "task_id = $2", o.task_id).await? else {
            return Ok(false);
        };
        if job.rider_user_id != Some(o.driver_id)
            || !matches!(job.status, S::Assigned | S::OutForDelivery | S::AtStore)
        {
            return Ok(false);
        }
        let route = job.route_id;
        let from = job.status;
        job.task_id = None;
        // The report can beat the scan-out that would have counted the attempt,
        // or follow a scan back that took it off.
        if from != S::OutForDelivery {
            job.attempt_no += 1;
        }
        match &o.failure {
            None => {
                job.status = S::Delivered;
                change(&mut tx, &mut job, from, false, None, Utc::now()).await?;
            }
            Some(f) => {
                let evidence = evidence_ok(f.reason.as_deref(), f.gps, (job.dest_lat, job.dest_lng));
                job.status = if job.attempts_exhausted() { S::ReturnPending } else { S::Failed };
                change(&mut tx, &mut job, from, evidence, f.reason.clone(), f.at).await?;
                // It is on the shelf: scanned back in, or never scanned out.
                if from != S::OutForDelivery && job.status == S::Failed {
                    job.status = S::AtStore;
                    change(&mut tx, &mut job, S::Failed, false, None, Utc::now()).await?;
                }
            }
        }
        if let Some(route) = route {
            close_if_idle(&mut tx, job.tenant_id, route).await?;
        }
        tx.commit().await?;
        Ok(true)
    }
}
