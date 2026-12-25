use async_trait::async_trait;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::domain::entities::partner_job::JobStatus;
use super::cancel_repo::{CancelOutcome, ReleaseCause, ReleasedDriver};

/// The legs a driver assigned now has to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwedLegs {
    pub pickup:   bool,
    pub delivery: bool,
}

impl OwedLegs {
    pub fn count(self) -> i32 {
        i32::from(self.pickup) + i32::from(self.delivery)
    }
}

impl DispatchQueueRow {
    /// The only place that decides the owed legs. `collected`: a pickup task for
    /// the shipment is completed.
    pub fn owed_legs(&self, collected: bool) -> OwedLegs {
        let has_origin = !self.origin_address_line1.is_empty() || self.origin_lat.is_some();
        // A home move's lead and a booked truck take it the whole way.
        let split = self.cross_border
            && self.service_type != "home_move"
            && self.marketplace_booking_id.is_none();
        // Packing is only delivered: the driver starts from the partner's own premises.
        if self.is_packing() || self.at_hub || (split && (collected || !has_origin)) {
            OwedLegs { pickup: false, delivery: true }
        } else if split {
            OwedLegs { pickup: true, delivery: false }
        } else {
            OwedLegs { pickup: has_origin, delivery: true }
        }
    }

    /// The partner whose drivers alone may be picked: the one the box was
    /// booked with, while it is still to be collected, or whose packing this is.
    pub fn partner_limit(&self, legs: OwedLegs) -> Option<Uuid> {
        self.partner_carrier_id.filter(|_| legs.pickup || self.is_packing())
    }

    fn is_packing(&self) -> bool {
        self.service_type == "packing_delivery"
    }

    /// Whether a driver may be picked automatically for these legs. Every
    /// automatic path asks here; a dispatcher naming a driver does not.
    /// A partner's own driver gets that partner's shipments and no others.
    pub fn may_take(&self, legs: OwedLegs, driver_carrier: Option<Uuid>) -> bool {
        match driver_carrier {
            Some(_) => driver_carrier == self.partner_carrier_id,
            None => self.partner_limit(legs).is_none(),
        }
    }

    /// Where to look for a driver: where their first leg starts. In one country
    /// the sender's end still stands in for a destination nobody geocoded.
    pub fn search_from(&self, legs: OwedLegs) -> Option<(f64, f64)> {
        let (origin, dest) = (self.origin_lat.zip(self.origin_lng), self.dest_lat.zip(self.dest_lng));
        match (legs.pickup, self.cross_border) {
            (true, _) => origin.or(dest),
            (false, true) => dest,
            (false, false) => dest.or(origin),
        }
    }

    /// Dispatched before the hub asked: that driver brought the parcel in, and
    /// the last mile still needs somebody.
    pub fn earlier_leg(&self, asked_at: chrono::DateTime<chrono::Utc>) -> bool {
        self.status == "dispatched"
            && !self.at_hub
            && self.marketplace_booking_id.is_none()
            && self.dispatched_at.is_some_and(|t| t < asked_at)
    }
}

/// `owed_legs` with what driver-ops knows of the collection.
pub(super) async fn owed_legs_with<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    row: &DispatchQueueRow,
) -> anyhow::Result<OwedLegs> {
    // Only a job across a border depends on it.
    if !row.cross_border {
        return Ok(row.owed_legs(false));
    }
    let collected: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM driver_ops.tasks t
                          JOIN driver_ops.drivers d ON d.id = t.driver_id
                         WHERE t.shipment_id = $1 AND d.tenant_id = $2
                           AND t.task_type = 'pickup' AND t.status = 'completed')",
    )
    .bind(row.shipment_id)
    .bind(row.tenant_id)
    .fetch_one(executor)
    .await?;
    Ok(row.owed_legs(collected))
}

/// The same inside a transaction; `None` when this tenant has no such row.
pub(super) async fn owed_legs_in(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    shipment_id: Uuid,
) -> anyhow::Result<Option<OwedLegs>> {
    let row: Option<DispatchQueueRow> =
        sqlx::query_as("SELECT * FROM dispatch.dispatch_queue WHERE shipment_id = $1 AND tenant_id = $2")
            .bind(shipment_id)
            .bind(tenant_id)
            .fetch_optional(&mut *conn)
            .await?;
    match row {
        Some(row) => Ok(Some(owed_legs_with(&mut *conn, &row).await?)),
        None => Ok(None),
    }
}

#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct DispatchQueueRow {
    pub id:                   Uuid,
    pub tenant_id:            Uuid,
    pub shipment_id:          Uuid,
    pub customer_id:          Uuid,  // From ShipmentCreated event
    pub customer_name:        String,
    pub customer_phone:       String,
    pub customer_email:       Option<String>,
    pub tracking_number:      Option<String>,
    pub dest_address_line1:   String,
    pub dest_city:            String,
    pub dest_province:        String,
    pub dest_postal_code:     String,
    pub dest_lat:             Option<f64>,
    pub dest_lng:             Option<f64>,
    pub origin_address_line1: String,
    pub origin_city:          String,
    pub origin_province:      String,
    pub origin_postal_code:   String,
    pub origin_lat:           Option<f64>,
    pub origin_lng:           Option<f64>,
    pub cod_amount_cents:     Option<i64>,
    pub special_instructions: Option<String>,
    pub service_type:         String,
    /// Merchant / sender display name shown on the driver's task card.
    #[serde(default)]
    pub merchant_name:        String,
    /// "food" | "parcel" | "grocery" | "medicine" | "heavy" | "large".
    #[serde(default)]
    pub delivery_category:    String,
    /// Declared weight in grams (0 = unknown) — drives vehicle matching.
    #[serde(default)]
    pub weight_grams:         i64,
    pub status:               String,
    /// Count of failed auto-dispatch attempts. Non-zero means the initial
    /// auto-assign (from a customer/merchant booking) could not find a
    /// driver — the row is parked here waiting for ops intervention.
    #[serde(default)]
    pub auto_dispatch_attempts: i32,
    #[serde(default)]
    pub last_dispatch_error:    Option<String>,
    #[serde(default)]
    pub last_attempt_at:        Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub queued_at:              Option<chrono::DateTime<chrono::Utc>>,
    /// NULL while the row is `pending`; set by mark_dispatched when the
    /// shipment is auto-assigned or manually dispatched. Surfaced so the
    /// admin console can show "Dispatched" rows distinct from pending.
    pub dispatched_at:          Option<chrono::DateTime<chrono::Utc>>,
    /// Set while the row is `held` for a marketplace (spot truck) booking.
    #[serde(default)]
    pub marketplace_booking_id: Option<Uuid>,
    /// The customer's rescheduled date: not dispatched before it.
    #[serde(default)]
    pub not_before:             Option<chrono::DateTime<chrono::Utc>>,
    /// Collected in one country and delivered in another.
    #[serde(default)]
    pub cross_border:         bool,
    /// Hub-ops has asked for the last mile.
    #[serde(default)]
    pub at_hub:               bool,
    /// The partner the customer booked the box with.
    #[serde(default)]
    pub partner_carrier_id:   Option<Uuid>,
}

/// What a customer's reschedule did to the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RescheduleOutcome {
    /// Back to `pending`; open offers closed, as `(offer_id, candidate ids)`.
    Requeued { offers: Vec<(Uuid, Vec<Uuid>)> },
    /// This event was applied before.
    Duplicate,
    /// Dispatch has no queue row for it under this tenant.
    NotQueued,
    /// A truck booking owns the row.
    Booked,
    /// A neighborhood store has it.
    WithStore,
    Cancelled,
    Delivered,
    /// The shipment was dispatched after the request was made.
    Superseded,
    /// A driver has it now.
    Active,
}

/// Result of trying to reserve a shipment for a marketplace booking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldOutcome {
    Held,
    AlreadyBooked,
    AlreadyDispatched,
    ShipmentCancelled,
    NotInDispatch,
}

/// Outcome of releasing the shipment of a booking that has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndedRelease {
    Released,
    /// No held or dispatched row belongs to this booking (e.g. a repeat).
    NothingHeld,
    /// Still dispatched to a driver with a live assignment or an open task.
    DriverActive,
}

/// Whether a booking that is still live could be ended now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanEnd {
    /// Includes "nothing is held for this booking".
    Clear,
    /// The same condition as `EndedRelease::DriverActive`.
    DriverActive,
    /// A driver completed the pickup under this booking's assignment.
    AlreadyCollected,
}

/// Over `dispatch.dispatch_queue q`: a row whose booking may be ended. Shared
/// by the release and the read-only check so the two cannot drift.
const ENDABLE_ROW: &str = "(q.status = 'held'
     OR (q.status = 'dispatched' AND NOT EXISTS (
           SELECT 1 FROM dispatch.driver_assignments a
            WHERE a.id = q.marketplace_assignment_id
              AND a.tenant_id = q.tenant_id
              AND a.status IN ('pending', 'accepted'))
         -- An assignment can be cancelled with its tasks still
         -- open in the driver's app.
         AND NOT EXISTS (
           SELECT 1 FROM driver_ops.tasks t
            WHERE t.shipment_id = q.shipment_id
              AND t.status IN ('pending', 'in_progress'))))";

#[async_trait]
pub trait DispatchQueueRepository: Send + Sync {
    async fn upsert(&self, row: &DispatchQueueRow) -> anyhow::Result<()>;
    /// The legs a driver assigned to this row now has to do.
    async fn owed_legs(&self, row: &DispatchQueueRow) -> anyhow::Result<OwedLegs> {
        Ok(row.owed_legs(false))
    }
    async fn find_by_shipment(&self, shipment_id: Uuid) -> anyhow::Result<Option<DispatchQueueRow>>;
    /// What may be given to a driver now without anyone deciding.
    async fn list_pending(&self, tenant_id: Uuid) -> anyhow::Result<Vec<DispatchQueueRow>>;
    /// Filter by status — pass `Some("dispatched")` for the Dispatched tab,
    /// `Some("pending")` for the queue, or `None` for the All tab.
    async fn list_by_status(
        &self,
        tenant_id: Uuid,
        status: Option<&str>,
    ) -> anyhow::Result<Vec<DispatchQueueRow>>;
    async fn mark_dispatched(&self, shipment_id: Uuid) -> anyhow::Result<()>;
    /// Atomically take a `pending` row to `dispatched`. True iff this call won
    /// it; false when the row is held, already dispatched, cancelled or absent.
    /// Platform dispatch paths must win this before emitting any event.
    async fn claim_for_dispatch(&self, shipment_id: Uuid) -> anyhow::Result<bool>;
    /// `claim_for_dispatch` with nobody deciding: refuses a shipment a carrier
    /// was asked to take.
    async fn claim_automatically(&self, shipment_id: Uuid) -> anyhow::Result<bool> {
        self.claim_for_dispatch(shipment_id).await
    }
    /// Increment attempt counter and record the reason. Called by the
    /// shipment consumer when quick_dispatch fails so the admin console
    /// can visually flag shipments needing manual intervention.
    async fn record_failed_attempt(&self, shipment_id: Uuid, error: &str) -> anyhow::Result<()>;

    /// Re-queues a delivery-failed shipment for another dispatch attempt.
    /// Resets status back to 'pending' and increments auto_dispatch_attempts
    /// so operators know this is a retry. No-op if the row doesn't exist.
    async fn reset_to_pending(&self, shipment_id: Uuid) -> anyhow::Result<()>;

    /// Takes a dispatched shipment off its driver and puts it back to
    /// `pending`, in one transaction (see `cancel_repo`).
    async fn cancel_dispatch(&self, shipment_id: Uuid, tenant_id: Uuid, cause: ReleaseCause) -> anyhow::Result<CancelOutcome>;

    /// Drivers who dropped this shipment. Auto-selection and offer waves pass
    /// them over; a dispatcher naming one explicitly still can.
    async fn dropped_drivers(&self, _shipment_id: Uuid) -> anyhow::Result<Vec<Uuid>> {
        Ok(Vec::new())
    }

    /// Cancelled upstream (order-intake). A late `shipment.created` for it
    /// must not queue it.
    async fn is_cancelled(&self, _shipment_id: Uuid) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// Cross-tenant pending list for the periodic dispatch-sweep background task.
    /// Returns all `status='pending'` rows across ALL tenants, oldest-first.
    async fn list_all_pending(&self) -> anyhow::Result<Vec<DispatchQueueRow>>;

    /// Reserve a pending shipment for a marketplace booking (status `held`).
    /// Idempotent for the same booking; a different booking is `AlreadyBooked`.
    async fn place_marketplace_hold(
        &self,
        _tenant_id: Uuid,
        _shipment_id: Uuid,
        _booking_id: Uuid,
    ) -> anyhow::Result<HoldOutcome> {
        Ok(HoldOutcome::NotInDispatch)
    }

    /// Return a shipment held by `booking_id` to `pending`. True = released.
    async fn release_marketplace_hold(
        &self,
        _tenant_id: Uuid,
        _shipment_id: Uuid,
        _booking_id: Uuid,
    ) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// Return the shipment of an ENDED booking to `pending`: a `held` row, or a
    /// `dispatched` one with no live assignment and no open driver task (a
    /// `completed` assignment counts as ended: a disputed delivery, or tasks
    /// cancelled by ops, ends that way). Operator-initiated only --
    /// automatic callers use `release_marketplace_hold`.
    async fn release_ended_marketplace_booking(
        &self,
        _tenant_id: Uuid,
        _shipment_id: Uuid,
        _booking_id: Uuid,
    ) -> anyhow::Result<EndedRelease> {
        Ok(EndedRelease::NothingHeld)
    }

    /// Read-only: could the booking's shipment be ended now?
    async fn can_end_marketplace_booking(
        &self,
        _tenant_id: Uuid,
        _shipment_id: Uuid,
        _booking_id: Uuid,
    ) -> anyhow::Result<CanEnd> {
        Ok(CanEnd::Clear)
    }

    /// Take a `held` row owned by `booking_id` to `dispatched`, recording the
    /// assignment id it is being dispatched under. True iff this call won the
    /// row; false for a pending, other-booking, other-tenant or absent row.
    async fn claim_held_for_marketplace(
        &self,
        _tenant_id: Uuid,
        _shipment_id: Uuid,
        _booking_id: Uuid,
        _assignment_id: Uuid,
    ) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// Undo `claim_held_for_marketplace` after a failed assign: back to `held`
    /// (never `pending`, so platform auto-dispatch cannot take it).
    async fn revert_marketplace_claim(
        &self,
        _tenant_id: Uuid,
        _shipment_id: Uuid,
        _booking_id: Uuid,
    ) -> anyhow::Result<bool> {
        Ok(false)
    }

    /// The assignment a booking's shipment was dispatched under, if any.
    async fn marketplace_assignment_id(
        &self,
        _tenant_id: Uuid,
        _shipment_id: Uuid,
        _booking_id: Uuid,
    ) -> anyhow::Result<Option<Uuid>> {
        Ok(None)
    }
}

pub struct PgDispatchQueueRepository {
    pool: PgPool,
}

impl PgDispatchQueueRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// A driver dropped these shipments: take them off the driver and put them
    /// back in the queue, in one transaction. Returns the shipments requeued;
    /// a marketplace booking's shipment comes off the driver but is not one.
    ///
    /// Replay-safe: only shipments whose drop row is new are touched, so a
    /// redelivered event cannot pull a shipment back from the driver it has
    /// been re-dispatched to since.
    pub async fn requeue_after_drop(
        &self,
        tenant_id: Uuid,
        driver_id: Uuid,
        route_id: Uuid,
        shipment_ids: &[Uuid],
        dropped_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<Vec<Uuid>> {
        let mut tx = self.pool.begin().await?;

        let fresh: Vec<Uuid> = sqlx::query_scalar(
            r#"INSERT INTO dispatch.shipment_drops (shipment_id, driver_id, route_id, tenant_id, dropped_at)
               SELECT s, $2, $3, $4, $5 FROM UNNEST($1::uuid[]) AS s
               ON CONFLICT DO NOTHING
               RETURNING shipment_id"#,
        )
        .bind(shipment_ids)
        .bind(driver_id)
        .bind(route_id)
        .bind(tenant_id)
        .bind(dropped_at)
        .fetch_all(&mut *tx)
        .await?;

        if fresh.is_empty() {
            tx.rollback().await?;
            return Ok(fresh);
        }

        super::partner_job_repo::lock_shipments(&mut tx, tenant_id, &fresh).await?;

        sqlx::query("DELETE FROM dispatch.route_stops WHERE route_id = $1 AND shipment_id = ANY($2)")
            .bind(route_id)
            .bind(&fresh)
            .execute(&mut *tx)
            .await?;

        // The assignment and its route end only when nothing else is on them.
        // A gig claim's route carries exactly the one shipment and no stops.
        sqlx::query(
            r#"UPDATE dispatch.driver_assignments
               SET status = 'cancelled'
               WHERE driver_id = $1 AND route_id = $2
                 AND status IN ('pending', 'accepted')
                 AND NOT EXISTS (SELECT 1 FROM dispatch.route_stops WHERE route_id = $2)"#,
        )
        .bind(driver_id)
        .bind(route_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            r#"UPDATE dispatch.routes
               SET status = 'cancelled'
               WHERE id = $1
                 AND status IN ('planned', 'in_progress')
                 AND NOT EXISTS (SELECT 1 FROM dispatch.route_stops WHERE route_id = $1)"#,
        )
        .bind(route_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"UPDATE dispatch.dispatch_queue
               SET status              = 'pending',
                   dispatched_at       = NULL,
                   last_dispatch_error = 'dropped by driver',
                   last_attempt_at     = NOW()
               WHERE shipment_id = ANY($1)
                 AND tenant_id   = $2
                 AND status      = 'dispatched'
                 -- A booked truck shipment is owned by its booking, never re-queued.
                 AND marketplace_booking_id IS NULL
                 -- A drop replayed late must not take it from its next driver.
                 -- The minute covers clock skew with driver-ops.
                 AND (dispatched_at IS NULL OR dispatched_at <= $3 + INTERVAL '1 minute')"#,
        )
        .bind(&fresh)
        .bind(tenant_id)
        .bind(dropped_at)
        .execute(&mut *tx)
        .await?;

        super::partner_job_repo::drop_in_tx(&mut tx, tenant_id, driver_id, route_id, &fresh).await?;
        let stores: Vec<Uuid> = sqlx::query_scalar(
            "SELECT shipment_id FROM dispatch.dispatch_queue
              WHERE shipment_id = ANY($1) AND tenant_id = $2 AND status = 'partner_fulfilment'",
        )
        .bind(&fresh)
        .bind(tenant_id)
        .fetch_all(&mut *tx)
        .await?;

        let booked: Vec<Uuid> = sqlx::query_scalar(
            "SELECT shipment_id FROM dispatch.dispatch_queue
              WHERE shipment_id = ANY($1) AND tenant_id = $2
                AND marketplace_booking_id IS NOT NULL",
        )
        .bind(&fresh)
        .bind(tenant_id)
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;
        for shipment_id in &booked {
            tracing::warn!(
                shipment_id = %shipment_id, driver_id = %driver_id,
                "Driver dropped a booked truck shipment — not re-queued, the carrier must act"
            );
        }
        Ok(fresh.into_iter().filter(|s| !booked.contains(s) && !stores.contains(s)).collect())
    }
}

/// Who is on a shipment, for a request that may arrive more than once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShipmentHolders {
    /// A pending or accepted 1:1 assignment made for it.
    pub live_assignment: bool,
    /// Any assignment, route stop, driver task, or open or claimed offer.
    pub anyone: bool,
}

/// What a hub dispatch request finds.
#[derive(Debug)]
pub enum HubArrival {
    /// Not a row the arrival changes; the request is handled on its status.
    Unchanged,
    /// Somebody's work on the shipment is not over: nothing was changed.
    Busy,
    /// Delivered already: there is no last mile.
    Delivered,
    /// The last mile is what is left.
    Arrived {
        /// The row went back in the queue.
        reopened: bool,
        /// Drivers whose waiting work on it was cancelled.
        released: Vec<ReleasedDriver>,
    },
}

impl PgDispatchQueueRepository {
    /// A queued row that nothing has happened to: never offered, assigned,
    /// dropped, rescheduled, booked or reserved. A home move's failed sweeps do
    /// not count, since only a broadcast can place it.
    pub async fn is_untouched(&self, shipment_id: Uuid, home_move: bool) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM dispatch.dispatch_queue q
                 WHERE q.shipment_id = $1 AND q.status = 'pending'
                   AND q.marketplace_booking_id IS NULL AND q.not_before IS NULL
                   AND ($2 OR (q.auto_dispatch_attempts = 0 AND q.last_attempt_at IS NULL))
                   AND NOT EXISTS (SELECT 1 FROM dispatch.task_offers o WHERE o.shipment_id = $1)
                   AND NOT EXISTS (SELECT 1 FROM dispatch.driver_assignments a WHERE a.shipment_id = $1)
                   AND NOT EXISTS (SELECT 1 FROM dispatch.shipment_drops d WHERE d.shipment_id = $1)
                   AND NOT EXISTS (SELECT 1 FROM dispatch.home_reservations h WHERE h.shipment_id = $1))",
        )
        .bind(shipment_id)
        .bind(home_move)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn holders(&self, shipment_id: Uuid) -> anyhow::Result<ShipmentHolders> {
        let (live_assignment, anyone): (bool, bool) = sqlx::query_as(
            "SELECT
               EXISTS (SELECT 1 FROM dispatch.driver_assignments a
                        WHERE a.shipment_id = $1 AND a.status IN ('pending', 'accepted')
                          -- At the hub, a driver who collected it and has nothing
                          -- left to do on it does not hold the last mile.
                          AND NOT (
                              EXISTS (SELECT 1 FROM driver_ops.tasks t
                                        JOIN dispatch.dispatch_queue q ON q.shipment_id = t.shipment_id
                                       WHERE t.route_id = a.route_id AND t.shipment_id = $1
                                         AND t.task_type = 'pickup' AND t.status = 'completed' AND q.at_hub)
                              AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks o
                                               WHERE o.route_id = a.route_id AND o.shipment_id = $1
                                                 AND o.status IN ('pending', 'in_progress')))),
               EXISTS (SELECT 1 FROM dispatch.driver_assignments WHERE shipment_id = $1)
               OR EXISTS (SELECT 1 FROM dispatch.route_stops WHERE shipment_id = $1)
               OR EXISTS (SELECT 1 FROM driver_ops.tasks WHERE shipment_id = $1)
               OR EXISTS (SELECT 1 FROM dispatch.task_offers
                           WHERE shipment_id = $1 AND status IN ('open', 'claimed'))",
        )
        .bind(shipment_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(ShipmentHolders { live_assignment, anyone })
    }

    /// Hub-ops has the parcel: the last mile is what is left. A row whose
    /// earlier leg is over goes back in the queue. A driver still waiting to
    /// collect it, or to deliver what they brought in, is let go of this
    /// shipment only. Work under way or not yet listed, a delivered parcel, a
    /// booked truck and a row somebody else owns are left as they are.
    pub async fn arrive_at_hub(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        asked_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<HubArrival> {
        let mut tx = self.pool.begin().await?;
        let row: Option<DispatchQueueRow> = sqlx::query_as(
            "SELECT * FROM dispatch.dispatch_queue WHERE shipment_id = $1 AND tenant_id = $2 FOR UPDATE",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row.filter(|r| r.marketplace_booking_id.is_none()) else {
            return Ok(HubArrival::Unchanged);
        };

        // Assignments, then tasks: the order `release_dispatch` locks in.
        let assignments: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT a.id, a.route_id FROM dispatch.driver_assignments a
              WHERE a.tenant_id = $1 AND a.status IN ('pending', 'accepted')
                AND (a.shipment_id = $2
                  OR a.route_id IN (SELECT route_id FROM driver_ops.tasks WHERE shipment_id = $2
                                    UNION SELECT route_id FROM dispatch.route_stops WHERE shipment_id = $2))
              ORDER BY a.id
              FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(shipment_id)
        .fetch_all(&mut *tx)
        .await?;
        let tasks: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT route_id, task_type, status FROM driver_ops.tasks WHERE shipment_id = $1
              ORDER BY id FOR UPDATE",
        )
        .bind(shipment_id)
        .fetch_all(&mut *tx)
        .await?;
        let any = |kind: &str, status: &str| tasks.iter().any(|(_, k, s)| k == kind && s == status);
        if any("delivery", "completed") {
            return Ok(HubArrival::Delivered);
        }

        // An attempt that failed brings the parcel back, to be sent out again.
        let failed_back = row.status == "dispatched"
            && row.dispatched_at.is_some_and(|t| t < asked_at)
            && any("delivery", "failed")
            && !tasks.iter().any(|(_, _, s)| s == "pending" || s == "in_progress");
        let reopen = row.earlier_leg(asked_at) || failed_back;
        if !(reopen || row.status == "pending") {
            return Ok(HubArrival::Unchanged);
        }
        // An assignment with no task yet may be on its way to the driver.
        let unlisted = assignments.iter().any(|(_, route)| !tasks.iter().any(|(r, _, _)| r == route));
        if unlisted || tasks.iter().any(|(_, _, s)| s == "in_progress") {
            return Ok(HubArrival::Busy);
        }

        sqlx::query("UPDATE dispatch.dispatch_queue SET at_hub = TRUE WHERE shipment_id = $1 AND tenant_id = $2")
            .bind(shipment_id)
            .bind(tenant_id)
            .execute(&mut *tx)
            .await?;

        let has_pickup = |route: &Uuid| tasks.iter().any(|(r, k, _)| r == route && k == "pickup");
        // A waiting delivery on a route with no pickup: the last mile is given out.
        let given_out = tasks
            .iter()
            .any(|(route, k, s)| k == "delivery" && s == "pending" && !has_pickup(route));
        // Routes that were to collect it. What waits on them will not happen: the
        // delivery, and the pickup too where it was never made.
        let collecting: Vec<Uuid> = tasks
            .iter()
            .filter(|(_, k, _)| k == "pickup")
            .map(|(route, _, _)| *route)
            .collect();
        let cancelled: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "UPDATE driver_ops.tasks SET status = 'cancelled'
              WHERE shipment_id = $1 AND route_id = ANY($2) AND status = 'pending'
              RETURNING driver_id, route_id",
        )
        .bind(shipment_id)
        .bind(&collecting)
        .fetch_all(&mut *tx)
        .await?;
        let mut released: Vec<ReleasedDriver> = cancelled
            .into_iter()
            .map(|(driver_id, route_id)| ReleasedDriver { driver_id, route_id })
            .collect();
        released.sort_unstable();
        released.dedup();
        // As for an ops release: recorded here, so dispatch's own consumer of
        // the announcement does not requeue the shipment from its next driver.
        for gone in &released {
            sqlx::query(
                "INSERT INTO dispatch.shipment_drops (shipment_id, driver_id, route_id, tenant_id, dropped_at)
                 VALUES ($1, $2, $3, $4, NOW()) ON CONFLICT DO NOTHING",
            )
            .bind(shipment_id)
            .bind(gone.driver_id)
            .bind(gone.route_id)
            .bind(tenant_id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("DELETE FROM dispatch.route_stops WHERE shipment_id = $1 AND route_id = ANY($2)")
            .bind(shipment_id)
            .bind(&collecting)
            .execute(&mut *tx)
            .await?;
        // Closed only where nothing else is left on the route.
        let ids: Vec<Uuid> = assignments.iter().map(|(id, _)| *id).collect();
        let routes: Vec<Uuid> = assignments.iter().map(|(_, route)| *route).collect();
        super::cancel_repo::close_idle(&mut tx, tenant_id, &ids, &routes, "hub: released").await?;

        let reopened = reopen && !given_out;
        if reopened {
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
                        auto_dispatch_attempts = 0, not_before = NULL
                  WHERE shipment_id = $1 AND tenant_id = $2",
            )
            .bind(shipment_id)
            .bind(tenant_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(HubArrival::Arrived { reopened, released })
    }

    /// Was this `hub.shipment.dispatch_requested` event given a driver or a
    /// carrier already?
    pub async fn hub_dispatch_answered(&self, event_id: Uuid) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatch.handled_hub_dispatches WHERE event_id = $1)",
        )
        .bind(event_id)
        .fetch_one(&self.pool)
        .await?)
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Marks the shipment as a carrier's and holds its queue row until the
    /// booking is recorded; a store reservation and a driver claim take the
    /// same lock. `None` when a store has it. Dropping the transaction undoes
    /// the mark.
    pub async fn lock_for_carrier_booking(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
    ) -> anyhow::Result<Option<sqlx::Transaction<'static, sqlx::Postgres>>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE dispatch.dispatch_queue SET carrier_asked_at = NOW() WHERE shipment_id = $1 AND tenant_id = $2",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;
        // A new statement: it sees a reservation the lock waited for.
        let with_store: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatch.partner_delivery_jobs
                             WHERE shipment_id = $1 AND tenant_id = $2
                               AND status NOT IN ('delivered', 'returned', 'cancelled'))",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .fetch_one(&mut *tx)
        .await?;
        // As for a marketplace hold: no gig offer may outlive the booking. One
        // claimed first has moved the row's `dispatched_at`, which the caller checks.
        sqlx::query(
            "UPDATE dispatch.task_offers SET status = 'cancelled'
              WHERE shipment_id = $1 AND tenant_id = $2 AND status = 'open'",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .execute(&mut *tx)
        .await?;
        Ok((!with_store).then_some(tx))
    }

    /// Keeps the first time, so a replay changes nothing. An offer made after the
    /// carrier was asked is somebody's decision and stays open.
    pub async fn mark_carrier_asked(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        asked_at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE dispatch.dispatch_queue SET carrier_asked_at = $3
              WHERE shipment_id = $1 AND tenant_id = $2 AND carrier_asked_at IS NULL",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .bind(asked_at)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE dispatch.task_offers SET status = 'cancelled'
              WHERE shipment_id = $1 AND tenant_id = $2 AND status = 'open' AND created_at < $3",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .bind(asked_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn record_hub_dispatch(
        event_id: Uuid,
        tenant_id: Uuid,
        shipment_id: Uuid,
        answer: &str,
        executor: impl sqlx::PgExecutor<'_>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO dispatch.handled_hub_dispatches (event_id, tenant_id, shipment_id, answer)
             VALUES ($1, $2, $3, $4) ON CONFLICT (event_id) DO NOTHING",
        )
        .bind(event_id)
        .bind(tenant_id)
        .bind(shipment_id)
        .bind(answer)
        .execute(executor)
        .await?;
        Ok(())
    }
}

/// What a cancellation took down, for the events that follow it.
#[derive(Debug, Default)]
pub struct ShipmentCancellation {
    /// Open offers closed: `(offer_id, candidate driver ids)`.
    pub offers: Vec<(Uuid, Vec<Uuid>)>,
    /// Drivers whose assignment ended with it.
    pub released_drivers: Vec<Uuid>,
    /// A whole-home move's reservation was let go.
    pub reservation_released: bool,
}

impl PgDispatchQueueRepository {
    /// The shipment was cancelled upstream: take it out of dispatch, in one
    /// transaction. The queue row is cancelled, its open offers closed, a
    /// home move's reservation released, and it comes off any route carrying
    /// it. quick_dispatch and gig-claim routes carry no stops here — their
    /// legs live in `driver_ops.tasks` (same database, as the lead
    /// eligibility query already relies on) — so a route is found by a stop,
    /// by a task, or, before driver-ops has written the task, by being the
    /// claim's own route (made in the claim's transaction, so its
    /// `created_at` is the claim's `claimed_at`). An assignment and its
    /// route end only when nothing else is on them, as with a drop.
    ///
    /// Replay-safe: every statement is guarded by the state it changes.
    pub async fn cancel_for_shipment(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<ShipmentCancellation> {
        let mut tx = self.pool.begin().await?;
        lock_dispatch_change(&mut tx, shipment_id).await?;
        let (done, _) = cancel_in_tx(&mut tx, tenant_id, shipment_id).await?;
        tx.commit().await?;
        Ok(done)
    }
}

/// A cancellation and a stop of one shipment take turns: a stop holds the
/// queue row before it writes the tombstone a cancellation writes first.
pub(super) async fn lock_dispatch_change(conn: &mut PgConnection, shipment_id: Uuid) -> anyhow::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(shipment_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// The body of a cancellation, in the caller's transaction. Also returns what
/// a store's open job became.
pub(super) async fn cancel_in_tx(
    tx: &mut PgConnection,
    tenant_id: Uuid,
    shipment_id: Uuid,
) -> anyhow::Result<(ShipmentCancellation, Option<JobStatus>)> {
    sqlx::query(
        "INSERT INTO dispatch.shipment_cancellations (shipment_id, tenant_id) VALUES ($1, $2)
         ON CONFLICT (shipment_id) DO NOTHING",
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE dispatch.dispatch_queue
            SET status = 'cancelled', last_dispatch_error = 'cancelled upstream', last_attempt_at = NOW()
          WHERE shipment_id = $1 AND tenant_id = $2 AND status <> 'cancelled'",
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .execute(&mut *tx)
    .await?;

    super::partner_job_repo::lock_shipments(&mut *tx, tenant_id, &[shipment_id]).await?;

    let offer_ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE dispatch.task_offers SET status = 'cancelled'
          WHERE shipment_id = $1 AND tenant_id = $2 AND status = 'open'
          RETURNING id",
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut offers = Vec::with_capacity(offer_ids.len());
    for offer_id in offer_ids {
        let candidates: Vec<Uuid> =
            sqlx::query_scalar("SELECT driver_id FROM dispatch.task_offer_candidates WHERE offer_id = $1")
                .bind(offer_id)
                .fetch_all(&mut *tx)
                .await?;
        offers.push((offer_id, candidates));
    }

    let reservation_released = sqlx::query(
        "UPDATE dispatch.home_reservations SET released_at = NOW()
          WHERE shipment_id = $1 AND tenant_id = $2 AND released_at IS NULL",
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;

    let routes: Vec<Uuid> = sqlx::query_scalar(
        r#"SELECT r.id FROM dispatch.routes r
            WHERE r.tenant_id = $2 AND r.status IN ('planned', 'in_progress')
              AND (EXISTS (SELECT 1 FROM dispatch.route_stops s
                            WHERE s.route_id = r.id AND s.shipment_id = $1)
                   OR EXISTS (SELECT 1 FROM driver_ops.tasks t
                               WHERE t.route_id = r.id AND t.shipment_id = $1)
                   OR EXISTS (SELECT 1 FROM dispatch.task_offers o
                               WHERE o.shipment_id = $1 AND o.status = 'claimed'
                                 AND o.claimed_by = r.driver_id AND o.claimed_at = r.created_at))"#,
    )
    .bind(shipment_id)
    .bind(tenant_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut released_drivers = Vec::new();
    if !routes.is_empty() {
        sqlx::query("DELETE FROM dispatch.route_stops WHERE shipment_id = $1 AND route_id = ANY($2)")
            .bind(shipment_id)
            .bind(&routes)
            .execute(&mut *tx)
            .await?;
        released_drivers = sqlx::query_scalar(
            r#"UPDATE dispatch.driver_assignments a
                  SET status = 'cancelled'
                WHERE a.route_id = ANY($1)
                  AND a.status IN ('pending', 'accepted')
                  AND NOT EXISTS (SELECT 1 FROM dispatch.route_stops s WHERE s.route_id = a.route_id)
                  AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                                   WHERE t.route_id = a.route_id AND t.shipment_id <> $2
                                     AND t.status IN ('pending', 'in_progress'))
                RETURNING a.driver_id"#,
        )
        .bind(&routes)
        .bind(shipment_id)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
            r#"UPDATE dispatch.routes r
                  SET status = 'cancelled'
                WHERE r.id = ANY($1)
                  AND r.status IN ('planned', 'in_progress')
                  AND NOT EXISTS (SELECT 1 FROM dispatch.route_stops s WHERE s.route_id = r.id)
                  AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                                   WHERE t.route_id = r.id AND t.shipment_id <> $2
                                     AND t.status IN ('pending', 'in_progress'))"#,
        )
        .bind(&routes)
        .bind(shipment_id)
        .execute(&mut *tx)
        .await?;
    }

    // Last, so the route statements above still find a store route open.
    let job = super::partner_job_repo::cancel_in_tx(&mut *tx, tenant_id, shipment_id).await?;

    Ok((ShipmentCancellation { offers, released_drivers, reservation_released }, job))
}

impl PgDispatchQueueRepository {
    /// A customer asked for another delivery: put the shipment back in the
    /// queue, not to be dispatched before `not_before`, in one transaction.
    /// Refused while a driver has it. A new request is a fresh start, so the
    /// attempt count goes back to zero.
    pub async fn requeue_rescheduled(
        &self,
        tenant_id: Uuid,
        event_id: Uuid,
        requested_at: chrono::DateTime<chrono::Utc>,
        shipment_id: Uuid,
        not_before: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<RescheduleOutcome> {
        let mut tx = self.pool.begin().await?;

        let fresh = sqlx::query(
            "INSERT INTO dispatch.handled_reschedules (event_id, tenant_id, shipment_id)
             VALUES ($1, $2, $3) ON CONFLICT (event_id) DO NOTHING",
        )
        .bind(event_id)
        .bind(tenant_id)
        .bind(shipment_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if fresh == 0 {
            return Ok(RescheduleOutcome::Duplicate);
        }

        let row: Option<(String, Option<Uuid>, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
            "SELECT status, marketplace_booking_id, dispatched_at FROM dispatch.dispatch_queue
              WHERE shipment_id = $1 AND tenant_id = $2
              FOR UPDATE",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;

        // Every refusal below still records the event: it has been answered.
        let refusal = match row {
            None => Some(RescheduleOutcome::NotQueued),
            Some((_, Some(_), _)) => Some(RescheduleOutcome::Booked),
            Some((status, _, _)) if status == "held" => Some(RescheduleOutcome::Booked),
            Some((status, _, _)) if status == "cancelled" => Some(RescheduleOutcome::Cancelled),
            Some((status, _, _)) if status == "partner_fulfilment" => Some(RescheduleOutcome::WithStore),
            Some((_, _, Some(dispatched))) if dispatched > requested_at => Some(RescheduleOutcome::Superseded),
            Some(_) => None,
        };
        if let Some(outcome) = refusal {
            tx.commit().await?;
            return Ok(outcome);
        }

        // (status, route has a failed leg for this shipment)
        let tasks: Vec<(String, String, bool)> = sqlx::query_as(
            "SELECT t.task_type, t.status,
                    EXISTS (SELECT 1 FROM driver_ops.tasks f
                             WHERE f.route_id = t.route_id AND f.shipment_id = t.shipment_id
                               AND f.status = 'failed')
               FROM driver_ops.tasks t
              WHERE t.shipment_id = $1
                FOR UPDATE OF t",
        )
        .bind(shipment_id)
        .fetch_all(&mut *tx)
        .await?;
        if tasks.iter().any(|(kind, status, _)| kind == "delivery" && status == "completed") {
            tx.commit().await?;
            return Ok(RescheduleOutcome::Delivered);
        }
        // A leg still pending after its sibling failed is left over, not work.
        let under_way = tasks
            .iter()
            .any(|(_, status, failed)| status == "in_progress" || (status == "pending" && !failed));
        // Assigned, but driver-ops has not written the legs yet.
        let in_flight: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM dispatch.driver_assignments a
                 WHERE a.tenant_id = $2 AND a.status IN ('pending', 'accepted')
                   AND (a.shipment_id = $1
                        OR EXISTS (SELECT 1 FROM dispatch.route_stops s
                                    WHERE s.route_id = a.route_id AND s.shipment_id = $1))
                   AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                                    WHERE t.route_id = a.route_id AND t.shipment_id = $1))",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .fetch_one(&mut *tx)
        .await?;
        if under_way || in_flight {
            tx.commit().await?;
            return Ok(RescheduleOutcome::Active);
        }

        sqlx::query(
            "UPDATE driver_ops.tasks SET status = 'cancelled'
              WHERE shipment_id = $1 AND status = 'pending'",
        )
        .bind(shipment_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE dispatch.dispatch_queue
                SET status = 'pending', dispatched_at = NULL, not_before = $3,
                    auto_dispatch_attempts = 0, last_dispatch_error = NULL, last_attempt_at = NULL
              WHERE shipment_id = $1 AND tenant_id = $2",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .bind(not_before)
        .execute(&mut *tx)
        .await?;

        let offer_ids: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE dispatch.task_offers SET status = 'cancelled'
              WHERE shipment_id = $1 AND tenant_id = $2 AND status = 'open'
              RETURNING id",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut offers = Vec::with_capacity(offer_ids.len());
        for offer_id in offer_ids {
            let candidates: Vec<Uuid> =
                sqlx::query_scalar("SELECT driver_id FROM dispatch.task_offer_candidates WHERE offer_id = $1")
                    .bind(offer_id)
                    .fetch_all(&mut *tx)
                    .await?;
            offers.push((offer_id, candidates));
        }

        tx.commit().await?;
        Ok(RescheduleOutcome::Requeued { offers })
    }
}

#[async_trait]
impl DispatchQueueRepository for PgDispatchQueueRepository {
    async fn is_cancelled(&self, shipment_id: Uuid) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatch.shipment_cancellations WHERE shipment_id = $1)",
        )
        .bind(shipment_id)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn dropped_drivers(&self, shipment_id: Uuid) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar("SELECT driver_id FROM dispatch.shipment_drops WHERE shipment_id = $1")
            .bind(shipment_id)
            .fetch_all(&self.pool)
            .await?)
    }

    async fn owed_legs(&self, row: &DispatchQueueRow) -> anyhow::Result<OwedLegs> {
        owed_legs_with(&self.pool, row).await
    }

    async fn upsert(&self, row: &DispatchQueueRow) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO dispatch.dispatch_queue (
                id, tenant_id, shipment_id, customer_id,
                customer_name, customer_phone, customer_email, tracking_number,
                dest_address_line1, dest_city, dest_province, dest_postal_code,
                dest_lat, dest_lng,
                origin_address_line1, origin_city, origin_province, origin_postal_code,
                origin_lat, origin_lng,
                cod_amount_cents, special_instructions, service_type, status,
                merchant_name, delivery_category, weight_grams, cross_border, partner_carrier_id, not_before
            ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26,$27,$28,$29,$30)
            ON CONFLICT (shipment_id) DO NOTHING -- a held row stays held with its booking
            "#,
        )
        .bind(row.id)
        .bind(row.tenant_id)
        .bind(row.shipment_id)
        .bind(row.customer_id)
        .bind(&row.customer_name)
        .bind(&row.customer_phone)
        .bind(&row.customer_email)
        .bind(&row.tracking_number)
        .bind(&row.dest_address_line1)
        .bind(&row.dest_city)
        .bind(&row.dest_province)
        .bind(&row.dest_postal_code)
        .bind(row.dest_lat)
        .bind(row.dest_lng)
        .bind(&row.origin_address_line1)
        .bind(&row.origin_city)
        .bind(&row.origin_province)
        .bind(&row.origin_postal_code)
        .bind(row.origin_lat)
        .bind(row.origin_lng)
        .bind(row.cod_amount_cents)
        .bind(&row.special_instructions)
        .bind(&row.service_type)
        .bind(&row.status)
        .bind(&row.merchant_name)
        .bind(&row.delivery_category)
        .bind(row.weight_grams)
        .bind(row.cross_border)
        .bind(row.partner_carrier_id)
        .bind(row.not_before)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn find_by_shipment(&self, shipment_id: Uuid) -> anyhow::Result<Option<DispatchQueueRow>> {
        let row = sqlx::query_as::<_, DispatchQueueRow>(
            "SELECT id, tenant_id, shipment_id, customer_id, customer_name, customer_phone,
                    customer_email, tracking_number,
                    dest_address_line1, dest_city, dest_province, dest_postal_code,
                    dest_lat, dest_lng,
                    origin_address_line1, origin_city, origin_province, origin_postal_code,
                    origin_lat, origin_lng,
                    cod_amount_cents, special_instructions, service_type, status,
                    merchant_name, delivery_category, weight_grams,
                    auto_dispatch_attempts, last_dispatch_error, last_attempt_at,
                    queued_at, dispatched_at, marketplace_booking_id, not_before, cross_border, at_hub, partner_carrier_id
             FROM dispatch.dispatch_queue WHERE shipment_id = $1",
        )
        .bind(shipment_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn list_pending(&self, tenant_id: Uuid) -> anyhow::Result<Vec<DispatchQueueRow>> {
        // What may be dispatched now; the console's tabs use `list_by_status`.
        let now = chrono::Utc::now();
        let mut rows = self.list_by_status(tenant_id, Some("pending")).await?;
        let with_carrier: Vec<Uuid> = sqlx::query_scalar(
            "SELECT shipment_id FROM dispatch.dispatch_queue
              WHERE tenant_id = $1 AND status = 'pending' AND carrier_asked_at IS NOT NULL",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;
        rows.retain(|r| r.not_before.is_none_or(|t| t <= now) && !with_carrier.contains(&r.shipment_id));
        Ok(rows)
    }

    async fn list_by_status(
        &self,
        tenant_id: Uuid,
        status: Option<&str>,
    ) -> anyhow::Result<Vec<DispatchQueueRow>> {
        let base = "SELECT id, tenant_id, shipment_id, customer_id, customer_name, customer_phone,
                           customer_email, tracking_number,
                           dest_address_line1, dest_city, dest_province, dest_postal_code,
                           dest_lat, dest_lng,
                           origin_address_line1, origin_city, origin_province, origin_postal_code,
                           origin_lat, origin_lng,
                           cod_amount_cents, special_instructions, service_type, status,
                           merchant_name, delivery_category, weight_grams,
                           auto_dispatch_attempts, last_dispatch_error, last_attempt_at,
                           queued_at, dispatched_at, marketplace_booking_id, not_before, cross_border, at_hub, partner_carrier_id
                    FROM dispatch.dispatch_queue
                    WHERE tenant_id = $1";
        // Pending stays FIFO (oldest first) so dispatchers naturally work
        // the queue head; dispatched/all show newest activity first since
        // that's the more useful "what just happened" view.
        let rows = match status {
            Some("pending") => sqlx::query_as::<_, DispatchQueueRow>(
                &format!("{base} AND status = $2 ORDER BY queued_at ASC"),
            )
            .bind(tenant_id)
            .bind("pending")
            .fetch_all(&self.pool)
            .await?,
            Some(s) => sqlx::query_as::<_, DispatchQueueRow>(
                &format!("{base} AND status = $2 ORDER BY COALESCE(dispatched_at, queued_at) DESC"),
            )
            .bind(tenant_id)
            .bind(s)
            .fetch_all(&self.pool)
            .await?,
            None => sqlx::query_as::<_, DispatchQueueRow>(
                &format!("{base} ORDER BY COALESCE(dispatched_at, queued_at) DESC"),
            )
            .bind(tenant_id)
            .fetch_all(&self.pool)
            .await?,
        };
        Ok(rows)
    }

    async fn mark_dispatched(&self, shipment_id: Uuid) -> anyhow::Result<()> {
        let result = sqlx::query(
            "UPDATE dispatch.dispatch_queue
             SET status = 'dispatched', dispatched_at = NOW()
             WHERE shipment_id = $1 AND status <> 'partner_fulfilment'",
        )
        .bind(shipment_id)
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 0 {
            anyhow::bail!("mark_dispatched: no dispatch_queue row found for shipment_id {}", shipment_id);
        }
        Ok(())
    }

    async fn claim_for_dispatch(&self, shipment_id: Uuid) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE dispatch.dispatch_queue
             SET status = 'dispatched', dispatched_at = NOW()
             WHERE shipment_id = $1 AND status = 'pending'
               AND marketplace_booking_id IS NULL
               AND (not_before IS NULL OR not_before <= NOW())",
        )
        .bind(shipment_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    async fn claim_automatically(&self, shipment_id: Uuid) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE dispatch.dispatch_queue
             SET status = 'dispatched', dispatched_at = NOW()
             WHERE shipment_id = $1 AND status = 'pending'
               AND marketplace_booking_id IS NULL
               AND carrier_asked_at IS NULL
               AND (not_before IS NULL OR not_before <= NOW())",
        )
        .bind(shipment_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    async fn record_failed_attempt(&self, shipment_id: Uuid, error: &str) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE dispatch.dispatch_queue
             SET auto_dispatch_attempts = auto_dispatch_attempts + 1,
                 last_dispatch_error    = $2,
                 last_attempt_at        = NOW()
             WHERE shipment_id = $1",
        )
        .bind(shipment_id)
        .bind(error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn reset_to_pending(&self, shipment_id: Uuid) -> anyhow::Result<()> {
        // Reset a delivery-failed shipment back to pending so it can be
        // re-dispatched. Increments the attempt counter so operators can
        // see how many times a shipment has cycled through.
        sqlx::query(
            "UPDATE dispatch.dispatch_queue
             SET status                 = 'pending',
                 dispatched_at          = NULL,
                 auto_dispatch_attempts = auto_dispatch_attempts + 1,
                 last_dispatch_error    = 'delivery failed — requeued for retry',
                 last_attempt_at        = NOW()
             WHERE shipment_id = $1
               AND status NOT IN ('cancelled', 'held', 'partner_fulfilment')
               -- A booked truck shipment never re-enters platform auto-dispatch.
               AND marketplace_booking_id IS NULL",
        )
        .bind(shipment_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn cancel_dispatch(&self, shipment_id: Uuid, tenant_id: Uuid, cause: ReleaseCause) -> anyhow::Result<CancelOutcome> {
        super::cancel_repo::release_dispatch(&self.pool, tenant_id, shipment_id, cause).await
    }

    async fn list_all_pending(&self) -> anyhow::Result<Vec<DispatchQueueRow>> {
        let rows = sqlx::query_as::<_, DispatchQueueRow>(
            "SELECT id, tenant_id, shipment_id, customer_id, customer_name, customer_phone,
                    customer_email, tracking_number,
                    dest_address_line1, dest_city, dest_province, dest_postal_code,
                    dest_lat, dest_lng,
                    origin_address_line1, origin_city, origin_province, origin_postal_code,
                    origin_lat, origin_lng,
                    cod_amount_cents, special_instructions, service_type, status,
                    merchant_name, delivery_category, weight_grams,
                    auto_dispatch_attempts, last_dispatch_error, last_attempt_at,
                    queued_at, dispatched_at, marketplace_booking_id, not_before, cross_border, at_hub, partner_carrier_id
             FROM dispatch.dispatch_queue
             WHERE status = 'pending'
               -- A home move goes to a lead who claims it, then is activated
               -- for that lead; it is never handed to whoever is nearest.
               AND service_type <> 'home_move'
               AND (not_before IS NULL OR not_before <= NOW())
               AND carrier_asked_at IS NULL
             ORDER BY queued_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn place_marketplace_hold(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<HoldOutcome> {
        let mut tx = self.pool.begin().await?;

        let updated: Option<Uuid> = sqlx::query_scalar(
            "UPDATE dispatch.dispatch_queue
                SET status = 'held', marketplace_booking_id = $3
              WHERE shipment_id = $2 AND tenant_id = $1 AND status = 'pending'
              RETURNING id",
        )
        .bind(tenant_id)
        .bind(shipment_id)
        .bind(booking_id)
        .fetch_optional(&mut *tx)
        .await?;

        if updated.is_some() {
            // Same statement the cancel path uses: no gig offer may outlive the hold.
            sqlx::query(
                "UPDATE dispatch.task_offers SET status = 'cancelled'
                  WHERE shipment_id = $1 AND tenant_id = $2 AND status = 'open'",
            )
            .bind(shipment_id)
            .bind(tenant_id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(HoldOutcome::Held);
        }

        let current: Option<(String, Option<Uuid>)> = sqlx::query_as(
            "SELECT status, marketplace_booking_id FROM dispatch.dispatch_queue
              WHERE shipment_id = $1 AND tenant_id = $2",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        let cancelled: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatch.shipment_cancellations
                             WHERE shipment_id = $1 AND tenant_id = $2)",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;

        Ok(match current {
            _ if cancelled => HoldOutcome::ShipmentCancelled,
            None => HoldOutcome::NotInDispatch,
            Some((status, owner)) => match status.as_str() {
                "held" if owner == Some(booking_id) => HoldOutcome::Held,
                "held" => HoldOutcome::AlreadyBooked,
                "dispatched" | "partner_fulfilment" => HoldOutcome::AlreadyDispatched,
                "cancelled" => HoldOutcome::ShipmentCancelled,
                // 'pending' cannot reach here except by a concurrent release; treat as taken.
                _ => HoldOutcome::AlreadyBooked,
            },
        })
    }

    async fn release_marketplace_hold(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE dispatch.dispatch_queue
                SET status = 'pending', marketplace_booking_id = NULL
              WHERE shipment_id = $2 AND tenant_id = $1
                AND status = 'held' AND marketplace_booking_id = $3",
        )
        .bind(tenant_id)
        .bind(shipment_id)
        .bind(booking_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
    async fn release_ended_marketplace_booking(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<EndedRelease> {
        let result = sqlx::query(&format!(
            "UPDATE dispatch.dispatch_queue q
                SET status = 'pending', marketplace_booking_id = NULL,
                    marketplace_assignment_id = NULL, dispatched_at = NULL
              WHERE q.shipment_id = $2 AND q.tenant_id = $1
                AND q.marketplace_booking_id = $3
                AND {ENDABLE_ROW}",
        ))
        .bind(tenant_id)
        .bind(shipment_id)
        .bind(booking_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() > 0 {
            return Ok(EndedRelease::Released);
        }
        let still_dispatched: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatch.dispatch_queue
                             WHERE shipment_id = $2 AND tenant_id = $1
                               AND marketplace_booking_id = $3 AND status = 'dispatched')",
        )
        .bind(tenant_id)
        .bind(shipment_id)
        .bind(booking_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(if still_dispatched { EndedRelease::DriverActive } else { EndedRelease::NothingHeld })
    }

    async fn can_end_marketplace_booking(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<CanEnd> {
        // "Collected" is read through the booking's own assignment and its
        // route, so a pickup from before this booking cannot match.
        let row: Option<(bool, bool)> = sqlx::query_as(&format!(
            "SELECT EXISTS (SELECT 1 FROM dispatch.driver_assignments a
                              JOIN driver_ops.tasks t ON t.route_id = a.route_id
                             WHERE a.id = q.marketplace_assignment_id
                               AND a.tenant_id = q.tenant_id
                               AND t.shipment_id = q.shipment_id
                               AND t.task_type = 'pickup' AND t.status = 'completed'),
                    q.status = 'dispatched' AND NOT {ENDABLE_ROW}
               FROM dispatch.dispatch_queue q
              WHERE q.shipment_id = $2 AND q.tenant_id = $1 AND q.marketplace_booking_id = $3",
        ))
        .bind(tenant_id)
        .bind(shipment_id)
        .bind(booking_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some((true, _)) => CanEnd::AlreadyCollected,
            Some((_, true)) => CanEnd::DriverActive,
            _ => CanEnd::Clear,
        })
    }

    async fn claim_held_for_marketplace(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
        assignment_id: Uuid,
    ) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE dispatch.dispatch_queue
                SET status = 'dispatched', dispatched_at = NOW(),
                    marketplace_assignment_id = $4
              WHERE shipment_id = $1 AND tenant_id = $2
                AND status = 'held' AND marketplace_booking_id = $3",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .bind(booking_id)
        .bind(assignment_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    async fn revert_marketplace_claim(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<bool> {
        let result = sqlx::query(
            "UPDATE dispatch.dispatch_queue
                SET status = 'held', dispatched_at = NULL, marketplace_assignment_id = NULL
              WHERE shipment_id = $1 AND tenant_id = $2
                AND status = 'dispatched' AND marketplace_booking_id = $3",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .bind(booking_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    async fn marketplace_assignment_id(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<Option<Uuid>> {
        let id: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT marketplace_assignment_id FROM dispatch.dispatch_queue
              WHERE shipment_id = $1 AND tenant_id = $2
                AND status = 'dispatched' AND marketplace_booking_id = $3",
        )
        .bind(shipment_id)
        .bind(tenant_id)
        .bind(booking_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(id.flatten())
    }
}

#[cfg(test)]
mod partner_rule_tests {
    use super::*;

    fn row(partner: Option<Uuid>) -> DispatchQueueRow {
        DispatchQueueRow {
            id: Uuid::new_v4(),
            tenant_id: Uuid::new_v4(),
            shipment_id: Uuid::new_v4(),
            customer_id: Uuid::new_v4(),
            customer_name: String::new(),
            customer_phone: String::new(),
            customer_email: None,
            tracking_number: None,
            dest_address_line1: "d".into(),
            dest_city: String::new(),
            dest_province: String::new(),
            dest_postal_code: String::new(),
            dest_lat: None,
            dest_lng: None,
            origin_address_line1: "o".into(),
            origin_city: String::new(),
            origin_province: String::new(),
            origin_postal_code: String::new(),
            origin_lat: None,
            origin_lng: None,
            cod_amount_cents: None,
            special_instructions: None,
            service_type: "balikbayan".into(),
            merchant_name: String::new(),
            delivery_category: String::new(),
            weight_grams: 0,
            status: "pending".into(),
            auto_dispatch_attempts: 0,
            last_dispatch_error: None,
            last_attempt_at: None,
            queued_at: None,
            dispatched_at: None,
            marketplace_booking_id: None,
            not_before: None,
            cross_border: true,
            at_hub: false,
            partner_carrier_id: partner,
        }
    }

    const PICKUP: OwedLegs = OwedLegs { pickup: true, delivery: false };
    const BOTH: OwedLegs = OwedLegs { pickup: true, delivery: true };
    const LAST_MILE: OwedLegs = OwedLegs { pickup: false, delivery: true };

    #[test]
    fn only_the_partners_drivers_while_the_pickup_is_owed() {
        let partner = Uuid::new_v4();
        let r = row(Some(partner));
        for legs in [PICKUP, BOTH] {
            assert!(r.may_take(legs, Some(partner)));
            assert!(!r.may_take(legs, Some(Uuid::new_v4())));
            assert!(!r.may_take(legs, None), "a driver with no carrier is not the partner's");
        }
    }

    #[test]
    fn packing_is_only_delivered_and_only_by_the_partners_drivers() {
        let partner = Uuid::new_v4();
        let mut r = row(Some(partner));
        r.service_type = "packing_delivery".into();
        r.cross_border = false;
        let legs = r.owed_legs(false);
        assert_eq!(legs, LAST_MILE);
        assert_eq!(r.partner_limit(legs), Some(partner));
        assert!(!r.may_take(legs, None));
        r.partner_carrier_id = None;
        assert!(r.may_take(legs, None));
    }

    #[test]
    fn the_last_mile_is_for_the_company_and_the_boxs_own_partner() {
        let partner = Uuid::new_v4();
        let r = row(Some(partner));
        assert!(r.may_take(LAST_MILE, None));
        assert!(r.may_take(LAST_MILE, Some(partner)));
        assert!(!r.may_take(LAST_MILE, Some(Uuid::new_v4())));
    }

    #[test]
    fn a_partners_driver_gets_no_ordinary_shipment() {
        for legs in [PICKUP, BOTH, LAST_MILE] {
            assert!(row(None).may_take(legs, None));
            assert!(!row(None).may_take(legs, Some(Uuid::new_v4())));
        }
    }
}
