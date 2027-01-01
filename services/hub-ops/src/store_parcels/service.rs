use std::{collections::HashSet, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use logisticos_errors::AppError;
use logisticos_events::payloads::{PartnerJobChanged, PartnerStoreUpdated, StoreParcelChanged};
use logisticos_types::Pagination;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::{
    outbox, reservation::ReserveRequest, HubView, Parcel, ParcelEvents, ReservationClient, Status,
    StoreError, StoreHold, StoreView,
};

/// The parcel columns, as `p`, for a query over the current state.
macro_rules! parcel_columns {
    () => {
        "p.id, p.shipment_id, p.awb, p.hub_id, p.carrier_id, p.job_id, p.status,
         p.version, p.rider_user_id, p.created_at, p.updated_at"
    };
}

/// A scan made by a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scan {
    Dispatch,
    Receive,
    Release { rider: Uuid },
    Return,
}

impl Scan {
    const fn action(self) -> &'static str {
        match self {
            Self::Dispatch => "dispatch",
            Self::Receive => "receive",
            Self::Release { .. } => "release",
            Self::Return => "return",
        }
    }

    const fn target(self) -> Status {
        match self {
            Self::Dispatch => Status::InTransit,
            Self::Receive => Status::Received,
            Self::Release { .. } => Status::WithRider,
            Self::Return => Status::Returned,
        }
    }

    const fn fits(self, from: Status) -> bool {
        match self {
            Self::Dispatch => matches!(from, Status::Assigned),
            // With the rider too: they can be back having filed no report.
            Self::Receive => matches!(from, Status::InTransit | Status::Failed | Status::WithRider),
            Self::Release { .. } => matches!(from, Status::Received),
            // A reported case closes when the parcel is physically back.
            Self::Return => matches!(from, Status::ReturnPending | Status::Missing | Status::Damaged),
        }
    }
}

/// Who scanned. `store` is the caller's `pid`, `None` for the hub.
#[derive(Debug, Clone, Copy)]
pub struct Actor {
    pub tenant_id: Uuid,
    pub user_id: Uuid,
    pub store: Option<Uuid>,
}

impl Actor {
    const fn kind(self) -> &'static str {
        if self.store.is_some() { "store" } else { "hub" }
    }
}

#[derive(Debug, Clone)]
pub struct Stamp {
    pub client_ref: String,
    pub device_timestamp: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub struct Assign {
    pub hub_id: Uuid,
    pub carrier_id: Uuid,
    pub awb: String,
    pub stamp: Stamp,
}

/// A stored event, with the parcel as that event left it.
#[derive(sqlx::FromRow)]
struct Recorded {
    action: String,
    event_rider: Option<Uuid>,
    #[sqlx(flatten)]
    parcel: Parcel,
}

macro_rules! recorded_select {
    () => {
        "SELECT e.action, e.rider_user_id AS event_rider,
                p.id, p.shipment_id, p.awb, p.hub_id, p.carrier_id, p.job_id,
                e.to_status AS status, e.version, e.rider_user_id,
                p.created_at, e.occurred_at AS updated_at
           FROM hub_ops.store_custody_events e
           JOIN hub_ops.store_parcels p ON p.id = e.store_parcel_id AND p.tenant_id = e.tenant_id "
    };
}

struct Change<'a> {
    action: &'a str,
    from: Option<Status>,
    actor_id: Option<Uuid>,
    actor_type: &'a str,
    client_ref: Option<&'a str>,
    device_timestamp: Option<DateTime<Utc>>,
    note: Option<&'a str>,
}

pub struct StoreParcels {
    pool: PgPool,
    reservations: ReservationClient,
    events: Arc<dyn ParcelEvents>,
}

impl StoreParcels {
    pub fn new(pool: PgPool, reservations: ReservationClient, events: Arc<dyn ParcelEvents>) -> Self {
        Self { pool, reservations, events }
    }

    // ── Hub assigns a parcel to a store ──────────────────────────────────────

    /// Reserve with dispatch, then record `assigned`. Nothing is written unless
    /// dispatch agreed; a repeat after a failed write gets the same job back.
    pub async fn assign(&self, actor: Actor, req: Assign) -> Result<Parcel, StoreError> {
        let tenant = actor.tenant_id;
        if let Some(done) = self.replayed_assign(tenant, &req).await? {
            return Ok(done);
        }
        let hub: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM hub_ops.hubs WHERE id = $1 AND tenant_id = $2")
                .bind(req.hub_id)
                .bind(tenant)
                .fetch_optional(&self.pool)
                .await?;
        if hub.is_none() {
            return Err(AppError::NotFound { resource: "Hub", id: req.hub_id.to_string() }.into());
        }

        // The AWB resolves through the hub's inductions, as other scans do.
        let induction: Option<(Uuid, Uuid, bool)> = sqlx::query_as(
            "SELECT id, shipment_id, (hub_id = $3 AND status IN ('inducted','sorted')) AS waiting
               FROM hub_ops.parcel_inductions
              WHERE tenant_id = $1 AND tracking_number = $2
              ORDER BY waiting DESC, inducted_at DESC LIMIT 1",
        )
        .bind(tenant)
        .bind(&req.awb)
        .bind(req.hub_id)
        .fetch_optional(&self.pool)
        .await?;
        let (induction_id, shipment_id, waiting) = induction.ok_or(StoreError::NotFound)?;
        if let Some(open) = self.open_status(tenant, shipment_id).await? {
            // The other copy of this request may have just committed.
            return self.replayed_assign(tenant, &req).await?.ok_or(StoreError::State(open));
        }
        if !waiting {
            return Err(StoreError::ParcelNotInHub);
        }

        // Checked again under lock below; this spares dispatch a reservation.
        if carrier_routed(&self.pool, tenant, shipment_id).await? {
            return Err(StoreError::Refused("routed_to_carrier".to_owned()));
        }

        let job = self
            .reservations
            .reserve(&ReserveRequest {
                tenant_id: tenant,
                shipment_id,
                awb: &req.awb,
                carrier_id: req.carrier_id,
                hub_id: req.hub_id,
            })
            .await?;
        // Anything past `reserved` means dispatch has not caught up with us yet.
        if job.status != "reserved" {
            return Err(StoreError::Refused("shipment_busy".to_owned()));
        }

        let mut tx = self.pool.begin().await?;
        let new = NewParcel { actor, req: &req, shipment_id, induction_id, job_id: job.job_id };
        let refusal = match write_parcel(&mut tx, &new).await {
            Ok(Some(parcel)) => {
                // A failed commit may still have landed: keep the job for the retry.
                tx.commit().await?;
                self.flush(tenant, parcel.id).await;
                return Ok(parcel);
            }
            Ok(None) => None,
            Err(e) => Some(e),
        };
        if let Err(e) = tx.rollback().await {
            tracing::warn!(job_id = %job.job_id, "rollback failed: {e}");
        }
        // The other copy of this request may have written it.
        if let Some(done) = self.replayed_assign(tenant, &req).await? {
            return Ok(done);
        }
        let refusal = match refusal {
            Some(e) => e,
            None => match self.open_status(tenant, shipment_id).await? {
                Some(open) => StoreError::State(open),
                None => StoreError::Refused("shipment_busy".to_owned()),
            },
        };
        // A job that already ended needs no release.
        if !matches!(&refusal, StoreError::Refused(code) if code == "job_cancelled") {
            if let Err(e) = self.release_unused(tenant, job.job_id).await {
                tracing::warn!(job_id = %job.job_id, "reservation not released: {e:#}");
            }
        }
        Err(refusal)
    }

    /// Release a reservation unless some parcel uses it. The job lock keeps a
    /// copy of the same request from writing one in between.
    async fn release_unused(&self, tenant: Uuid, job_id: Uuid) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        lock_job(&mut tx, job_id).await?;
        let used: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM hub_ops.store_parcels
              WHERE tenant_id = $1 AND job_id = $2)",
        )
        .bind(tenant)
        .bind(job_id)
        .fetch_one(&mut *tx)
        .await?;
        if used {
            return Ok(());
        }
        self.reservations.release(tenant, job_id).await?;
        // A copy that reserved before the release must not write onto this job.
        sqlx::query(
            "INSERT INTO hub_ops.store_job_inbox (tenant_id, job_id, status, version)
             VALUES ($1, $2, 'cancelled', $3)
             ON CONFLICT (tenant_id, job_id) DO UPDATE
                SET status = 'cancelled', version = EXCLUDED.version, updated_at = NOW()",
        )
        .bind(tenant)
        .bind(job_id)
        .bind(i64::MAX)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn replayed_assign(&self, tenant: Uuid, req: &Assign) -> Result<Option<Parcel>, StoreError> {
        let Some(done) = self.recorded_by_awb(tenant, None, &req.awb, &req.stamp.client_ref).await? else {
            return Ok(None);
        };
        if done.action != "assign"
            || done.parcel.carrier_id != req.carrier_id
            || done.parcel.hub_id != req.hub_id
        {
            return Err(StoreError::ClientRefReused);
        }
        self.flush(tenant, done.parcel.id).await;
        Ok(Some(done.parcel))
    }

    async fn open_status(&self, tenant: Uuid, shipment_id: Uuid) -> Result<Option<Status>, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT status FROM hub_ops.store_parcels
              WHERE tenant_id = $1 AND shipment_id = $2 AND status NOT IN ('delivered','returned')",
        )
        .bind(tenant)
        .bind(shipment_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    // ── Scans ────────────────────────────────────────────────────────────────

    pub async fn scan(&self, actor: Actor, awb: &str, scan: Scan, stamp: Stamp) -> Result<Parcel, StoreError> {
        let tenant = actor.tenant_id;
        if let Some(done) = self.recorded_by_awb(tenant, actor.store, awb, &stamp.client_ref).await? {
            return self.replay(tenant, done, scan).await;
        }

        let mut tx = self.pool.begin().await?;
        // The open parcel if there is one, else the last closed one. The lock
        // makes a second copy of this scan wait for the first.
        let found: Option<(Uuid, Status, String, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, status, job_status, rider_user_id FROM hub_ops.store_parcels
              WHERE tenant_id = $1 AND awb = $2 AND ($3::uuid IS NULL OR carrier_id = $3)
              ORDER BY (status IN ('delivered','returned')), created_at DESC
              LIMIT 1 FOR UPDATE",
        )
        .bind(tenant)
        .bind(awb)
        .bind(actor.store)
        .fetch_optional(&mut *tx)
        .await?;
        let (id, from, job_status, job_rider) = found.ok_or(StoreError::NotFound)?;
        if let Some(done) = recorded_on(&mut tx, tenant, id, &stamp.client_ref).await? {
            drop(tx);
            return self.replay(tenant, done, scan).await;
        }
        if !scan.fits(from) {
            return Err(StoreError::State(from));
        }
        if let Scan::Release { rider } = scan {
            if job_status != "assigned" || job_rider != Some(rider) {
                return Err(StoreError::NotAssignedToRider);
            }
        }

        let parcel = transition(&mut tx, tenant, id, from, scan.target()).await?;
        match scan {
            Scan::Dispatch => leave_hub(&mut tx, tenant, &parcel).await?,
            Scan::Return => back_in_hub(&mut tx, tenant, &parcel).await?,
            Scan::Receive | Scan::Release { .. } => {}
        }
        record(&mut tx, tenant, &parcel, Change {
            action: scan.action(),
            from: Some(from),
            actor_id: Some(actor.user_id),
            actor_type: actor.kind(),
            client_ref: Some(&stamp.client_ref),
            device_timestamp: stamp.device_timestamp,
            note: None,
        })
        .await?;
        tx.commit().await?;
        self.flush(tenant, id).await;
        Ok(parcel)
    }

    async fn replay(&self, tenant: Uuid, done: Recorded, scan: Scan) -> Result<Parcel, StoreError> {
        let same_rider = match scan {
            Scan::Release { rider } => done.event_rider == Some(rider),
            _ => true,
        };
        if done.action != scan.action() || !same_rider {
            return Err(StoreError::ClientRefReused);
        }
        self.flush(tenant, done.parcel.id).await;
        Ok(done.parcel)
    }

    // ── Reports ──────────────────────────────────────────────────────────────

    /// `missing` or `damaged`, from a held state. Opens a case, moves no money.
    pub async fn report(
        &self,
        actor: Actor,
        id: Uuid,
        kind: Status,
        stamp: Stamp,
        note: Option<&str>,
    ) -> Result<Parcel, StoreError> {
        let tenant = actor.tenant_id;
        let mut tx = self.pool.begin().await?;
        let found: Option<(Status,)> = sqlx::query_as(
            "SELECT status FROM hub_ops.store_parcels
              WHERE id = $1 AND tenant_id = $2 AND ($3::uuid IS NULL OR carrier_id = $3) FOR UPDATE",
        )
        .bind(id)
        .bind(tenant)
        .bind(actor.store)
        .fetch_optional(&mut *tx)
        .await?;
        let (from,) = found.ok_or(StoreError::NotFound)?;
        if let Some(done) = recorded_on(&mut tx, tenant, id, &stamp.client_ref).await? {
            drop(tx);
            if done.action != kind.as_str() {
                return Err(StoreError::ClientRefReused);
            }
            self.flush(tenant, id).await;
            return Ok(done.parcel);
        }
        let held = matches!(
            from,
            Status::InTransit | Status::Received | Status::WithRider | Status::Failed | Status::ReturnPending
        ) || (from == Status::Assigned && actor.store.is_none());
        if !held {
            return Err(StoreError::State(from));
        }
        let parcel = transition(&mut tx, tenant, id, from, kind).await?;
        record(&mut tx, tenant, &parcel, Change {
            action: kind.as_str(),
            from: Some(from),
            actor_id: Some(actor.user_id),
            actor_type: actor.kind(),
            client_ref: Some(&stamp.client_ref),
            device_timestamp: stamp.device_timestamp,
            note,
        })
        .await?;
        tx.commit().await?;
        self.flush(tenant, id).await;
        Ok(parcel)
    }

    // ── Events from other services ───────────────────────────────────────────

    /// Never moves physical custody: closes a delivered parcel, marks failed or
    /// return_pending, and records the rider. Older versions and unknown states
    /// are ignored.
    pub async fn apply_job_changed(&self, job: &PartnerJobChanged) -> anyhow::Result<()> {
        let tenant = job.tenant_id;
        let status = job.status.as_str();
        if !matches!(
            status,
            "reserved" | "at_store" | "assigned" | "out_for_delivery" | "delivered" | "failed"
                | "return_pending" | "returned" | "cancelled"
        ) {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        lock_job(&mut tx, job.job_id).await?;
        let found: Option<(Uuid, Status, i64)> = sqlx::query_as(
            "SELECT id, status, job_version FROM hub_ops.store_parcels
              WHERE tenant_id = $1 AND job_id = $2 FOR UPDATE",
        )
        .bind(tenant)
        .bind(job.job_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, from, seen)) = found else {
            // Perhaps not written yet: keep the newest for the assignment.
            sqlx::query(
                "INSERT INTO hub_ops.store_job_inbox AS i
                     (tenant_id, job_id, status, version, rider_user_id)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (tenant_id, job_id) DO UPDATE
                    SET status = EXCLUDED.status, version = EXCLUDED.version,
                        rider_user_id = EXCLUDED.rider_user_id, updated_at = NOW()
                  WHERE i.version < EXCLUDED.version",
            )
            .bind(tenant)
            .bind(job.job_id)
            .bind(status)
            .bind(job.version)
            .bind(job.rider_user_id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(());
        };
        if job.version <= seen {
            return Ok(());
        }
        // The rider is set or cleared by assignment states; others leave it.
        sqlx::query(
            "UPDATE hub_ops.store_parcels
                SET job_status = $3, job_version = $4,
                    rider_user_id = CASE
                        WHEN $3 IN ('assigned','out_for_delivery') THEN $5
                        WHEN $3 IN ('reserved','at_store') THEN NULL
                        ELSE rider_user_id END,
                    updated_at = NOW()
              WHERE id = $1 AND tenant_id = $2",
        )
        .bind(id)
        .bind(tenant)
        .bind(status)
        .bind(job.version)
        .bind(job.rider_user_id)
        .execute(&mut *tx)
        .await?;

        let to = match status {
            _ if from.is_closed() => None,
            "delivered" => Some(Status::Delivered),
            "failed" if from == Status::WithRider => Some(Status::Failed),
            // Never left the hub, so there is nothing to bring back.
            "return_pending" | "cancelled" if from == Status::Assigned => Some(Status::Returned),
            // An open case (missing, damaged) stays as it is.
            "return_pending" | "cancelled"
                if matches!(from, Status::InTransit | Status::Received | Status::WithRider | Status::Failed) =>
            {
                Some(Status::ReturnPending)
            }
            _ => None,
        };
        if let Some(to) = to {
            let parcel = transition(&mut tx, tenant, id, from, to).await?;
            record(&mut tx, tenant, &parcel, Change {
                action: &format!("job_{status}"),
                from: Some(from),
                actor_id: None,
                actor_type: "system",
                client_ref: None,
                device_timestamp: None,
                note: job.reason.as_deref(),
            })
            .await?;
        }
        tx.commit().await?;
        if to.is_some() {
            self.flush(tenant, id).await;
        }
        Ok(())
    }

    pub async fn apply_store_updated(&self, store: &PartnerStoreUpdated) -> anyhow::Result<()> {
        if !matches!(
            store.status.as_str(),
            "applied" | "active" | "paused" | "suspended" | "offboarded"
        ) {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO hub_ops.store_projection AS s
                 (tenant_id, carrier_id, name, status, version, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (tenant_id, carrier_id) DO UPDATE
                SET name = EXCLUDED.name, status = EXCLUDED.status,
                    version = EXCLUDED.version, updated_at = EXCLUDED.updated_at
              WHERE s.version < EXCLUDED.version",
        )
        .bind(store.tenant_id)
        .bind(store.carrier_id)
        .bind(&store.name)
        .bind(&store.status)
        .bind(store.version)
        .bind(store.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Drop early job events no assignment came for.
    pub async fn purge_job_inbox(&self) -> anyhow::Result<()> {
        sqlx::query(
            "DELETE FROM hub_ops.store_job_inbox
              WHERE (tenant_id, job_id) IN (
                    SELECT tenant_id, job_id FROM hub_ops.store_job_inbox
                     WHERE updated_at < NOW() - INTERVAL '7 days' LIMIT 1000)",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // ── Reads ────────────────────────────────────────────────────────────────

    /// One page, newest first, with the total.
    pub async fn list(
        &self,
        tenant: Uuid,
        store: Option<Uuid>,
        statuses: Option<&[Status]>,
        page: &Pagination,
    ) -> Result<(Vec<(Parcel, Option<String>)>, u64), StoreError> {
        #[derive(sqlx::FromRow)]
        struct Row {
            store_name: Option<String>,
            #[sqlx(flatten)]
            parcel: Parcel,
        }
        let statuses: Option<Vec<&str>> = statuses.map(|all| all.iter().map(|s| s.as_str()).collect());
        let total: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM hub_ops.store_parcels
              WHERE tenant_id = $1 AND ($2::uuid IS NULL OR carrier_id = $2)
                AND ($3::text[] IS NULL OR status = ANY($3))",
        )
        .bind(tenant)
        .bind(store)
        .bind(&statuses)
        .fetch_one(&self.pool)
        .await?;
        let rows: Vec<Row> = sqlx::query_as(concat!(
            "SELECT s.name AS store_name, ",
            parcel_columns!(),
            " FROM hub_ops.store_parcels p
              LEFT JOIN hub_ops.store_projection s
                ON s.tenant_id = p.tenant_id AND s.carrier_id = p.carrier_id
             WHERE p.tenant_id = $1 AND ($2::uuid IS NULL OR p.carrier_id = $2)
               AND ($3::text[] IS NULL OR p.status = ANY($3))
             ORDER BY p.created_at DESC, p.id LIMIT $4 OFFSET $5"
        ))
        .bind(tenant)
        .bind(store)
        .bind(&statuses)
        .bind(page.limit())
        .bind(page.offset())
        .fetch_all(&self.pool)
        .await?;
        let rows = rows.into_iter().map(|r| (r.parcel, r.store_name)).collect();
        Ok((rows, u64::try_from(total).unwrap_or(0)))
    }

    pub async fn store_name(&self, tenant: Uuid, carrier: Uuid) -> Result<Option<String>, StoreError> {
        Ok(sqlx::query_scalar(
            "SELECT name FROM hub_ops.store_projection WHERE tenant_id = $1 AND carrier_id = $2",
        )
        .bind(tenant)
        .bind(carrier)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn view(&self, actor: Actor, parcel: Parcel) -> Result<serde_json::Value, StoreError> {
        let json = if actor.store.is_some() {
            serde_json::to_value(StoreView::from(parcel))
        } else {
            let name = self.store_name(actor.tenant_id, parcel.carrier_id).await?;
            serde_json::to_value(HubView::new(parcel, name))
        };
        json.map_err(|e| AppError::internal(e.into()).into())
    }

    // ── Publishing ───────────────────────────────────────────────────────────

    async fn flush(&self, tenant: Uuid, parcel: Uuid) {
        outbox::flush_now(&self.pool, self.events.as_ref(), tenant, parcel).await;
    }

    /// Send what an earlier publish left behind.
    pub async fn publish_pending(&self, older_than: Duration) -> anyhow::Result<()> {
        let parcels = outbox::sweep(&self.pool, self.events.as_ref(), older_than).await;
        let scans = outbox::sweep_scans(&self.pool, self.events.as_ref(), older_than).await;
        parcels.and(scans)
    }

    /// Send an induction's inbound scan at once; the sweeper retries it.
    pub async fn publish_inbound_scan(&self, tenant_id: Uuid, induction_id: Uuid) {
        outbox::flush_scan_now(&self.pool, self.events.as_ref(), tenant_id, induction_id).await;
    }

    async fn recorded_by_awb(
        &self,
        tenant: Uuid,
        store: Option<Uuid>,
        awb: &str,
        client_ref: &str,
    ) -> Result<Option<Recorded>, StoreError> {
        Ok(sqlx::query_as(concat!(
            recorded_select!(),
            "WHERE e.tenant_id = $1 AND p.awb = $2 AND e.client_ref = $3
               AND ($4::uuid IS NULL OR p.carrier_id = $4)
             ORDER BY e.occurred_at DESC LIMIT 1"
        ))
        .bind(tenant)
        .bind(awb)
        .bind(client_ref)
        .bind(store)
        .fetch_optional(&self.pool)
        .await?)
    }
}

async fn recorded_on(
    conn: &mut PgConnection,
    tenant: Uuid,
    parcel: Uuid,
    client_ref: &str,
) -> Result<Option<Recorded>, StoreError> {
    Ok(sqlx::query_as(concat!(
        recorded_select!(),
        "WHERE e.tenant_id = $1 AND e.store_parcel_id = $2 AND e.client_ref = $3"
    ))
    .bind(tenant)
    .bind(parcel)
    .bind(client_ref)
    .fetch_optional(conn)
    .await?)
}

struct NewParcel<'a> {
    actor: Actor,
    req: &'a Assign,
    shipment_id: Uuid,
    induction_id: Uuid,
    job_id: Uuid,
}

/// Everything assignment writes, short of the commit. `None`: another row got
/// there first.
async fn write_parcel(conn: &mut PgConnection, new: &NewParcel<'_>) -> Result<Option<Parcel>, StoreError> {
    let NewParcel { ref actor, req, shipment_id, induction_id, job_id } = *new;
    let tenant = actor.tenant_id;
    lock_shipment(&mut *conn, shipment_id).await?;
    // Against a job event for this job arriving while we write the parcel.
    lock_job(&mut *conn, job_id).await?;
    let early: Option<(String, i64, Option<Uuid>)> = sqlx::query_as(
        "SELECT status, version, rider_user_id FROM hub_ops.store_job_inbox
          WHERE tenant_id = $1 AND job_id = $2",
    )
    .bind(tenant)
    .bind(job_id)
    .fetch_optional(&mut *conn)
    .await?;
    let (job_status, job_version, rider) = early.clone().unwrap_or(("reserved".to_owned(), 0, None));
    // Holds off a normal hub dispatch of this induction until we commit.
    let still_waiting: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM hub_ops.parcel_inductions
          WHERE id = $1 AND tenant_id = $2 AND status IN ('inducted','sorted') FOR UPDATE",
    )
    .bind(induction_id)
    .bind(tenant)
    .fetch_optional(&mut *conn)
    .await?;
    if still_waiting.is_none() {
        return Err(StoreError::ParcelNotInHub);
    }
    if carrier_routed(&mut *conn, tenant, shipment_id).await? {
        return Err(StoreError::Refused("routed_to_carrier".to_owned()));
    }
    if let Some((status, ..)) = &early {
        if matches!(status.as_str(), "cancelled" | "return_pending" | "returned" | "delivered") {
            return Err(StoreError::Refused("job_cancelled".to_owned()));
        }
    }
    let inserted: Option<Parcel> = sqlx::query_as(concat!(
        "INSERT INTO hub_ops.store_parcels AS p
             (id, tenant_id, shipment_id, awb, hub_id, carrier_id, job_id, status,
              job_status, job_version, rider_user_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'assigned', $8, $9, $10)
         ON CONFLICT DO NOTHING
         RETURNING ",
        parcel_columns!()
    ))
    .bind(Uuid::new_v4())
    .bind(tenant)
    .bind(shipment_id)
    .bind(&req.awb)
    .bind(req.hub_id)
    .bind(req.carrier_id)
    .bind(job_id)
    .bind(job_status)
    .bind(job_version)
    .bind(rider)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(parcel) = inserted else { return Ok(None) };
    sqlx::query("DELETE FROM hub_ops.store_job_inbox WHERE tenant_id = $1 AND job_id = $2")
        .bind(tenant)
        .bind(job_id)
        .execute(&mut *conn)
        .await?;
    record(&mut *conn, tenant, &parcel, Change {
        action: "assign",
        from: None,
        actor_id: Some(actor.user_id),
        actor_type: "hub",
        client_ref: Some(&req.stamp.client_ref),
        device_timestamp: req.stamp.device_timestamp,
        note: None,
    })
    .await?;
    Ok(Some(parcel))
}

/// Serialises assignment and job events for one job, until commit.
async fn lock_job(conn: &mut PgConnection, job_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(job_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Conditional on the state the caller saw.
async fn transition(
    conn: &mut PgConnection,
    tenant: Uuid,
    id: Uuid,
    from: Status,
    to: Status,
) -> Result<Parcel, StoreError> {
    sqlx::query_as(concat!(
        "UPDATE hub_ops.store_parcels AS p
            SET status = $4, version = p.version + 1, updated_at = NOW()
          WHERE p.id = $1 AND p.tenant_id = $2 AND p.status = $3
          RETURNING ",
        parcel_columns!()
    ))
    .bind(id)
    .bind(tenant)
    .bind(from.as_str())
    .bind(to.as_str())
    .fetch_optional(conn)
    .await?
    .ok_or(StoreError::State(from))
}

/// The custody event and its outbound message, in the caller's transaction.
async fn record(
    conn: &mut PgConnection,
    tenant: Uuid,
    parcel: &Parcel,
    change: Change<'_>,
) -> Result<(), StoreError> {
    let event_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO hub_ops.store_custody_events
             (id, tenant_id, store_parcel_id, client_ref, action, from_status, to_status,
              version, rider_user_id, actor_id, actor_type, device_timestamp, occurred_at, note)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(event_id)
    .bind(tenant)
    .bind(parcel.id)
    .bind(change.client_ref)
    .bind(change.action)
    .bind(change.from.map(Status::as_str))
    .bind(parcel.status.as_str())
    .bind(parcel.version)
    .bind(parcel.rider_user_id)
    .bind(change.actor_id)
    .bind(change.actor_type)
    .bind(change.device_timestamp)
    .bind(parcel.updated_at)
    .bind(change.note)
    .execute(&mut *conn)
    .await?;
    outbox::enqueue(conn, event_id, StoreParcelChanged {
        store_parcel_id: parcel.id,
        job_id: parcel.job_id,
        tenant_id: tenant,
        shipment_id: parcel.shipment_id,
        awb: parcel.awb.clone(),
        hub_id: parcel.hub_id,
        carrier_id: parcel.carrier_id,
        status: parcel.status.as_str().to_owned(),
        rider_user_id: parcel.rider_user_id,
        actor_id: change.actor_id,
        device_timestamp: change.device_timestamp,
        version: parcel.version,
        occurred_at: parcel.updated_at,
    })
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

/// The induction leaves the hub with the parcel, so it drops off the manifest.
async fn leave_hub(conn: &mut PgConnection, tenant: Uuid, parcel: &Parcel) -> Result<(), StoreError> {
    let moved = sqlx::query(
        "UPDATE hub_ops.parcel_inductions SET status = 'dispatched', dispatched_at = NOW()
          WHERE tenant_id = $1 AND shipment_id = $2 AND hub_id = $3 AND status IN ('inducted','sorted')",
    )
    .bind(tenant)
    .bind(parcel.shipment_id)
    .bind(parcel.hub_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    adjust_load(conn, tenant, parcel.hub_id, -i64::try_from(moved).unwrap_or(0)).await?;
    Ok(())
}

/// A returned parcel is back on the manifest, ready to be given out again.
async fn back_in_hub(conn: &mut PgConnection, tenant: Uuid, parcel: &Parcel) -> Result<(), StoreError> {
    let moved = sqlx::query(
        "UPDATE hub_ops.parcel_inductions SET status = 'inducted', dispatched_at = NULL
          WHERE id = (SELECT id FROM hub_ops.parcel_inductions
                       WHERE tenant_id = $1 AND shipment_id = $2 AND hub_id = $3
                       ORDER BY inducted_at DESC LIMIT 1)
            AND tenant_id = $1 AND status = 'dispatched'
            AND NOT EXISTS (SELECT 1 FROM hub_ops.parcel_inductions
                             WHERE tenant_id = $1 AND shipment_id = $2 AND hub_id = $3
                               AND status NOT IN ('dispatched','returned'))",
    )
    .bind(tenant)
    .bind(parcel.shipment_id)
    .bind(parcel.hub_id)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    adjust_load(conn, tenant, parcel.hub_id, i64::try_from(moved).unwrap_or(0)).await?;
    Ok(())
}

pub(crate) async fn adjust_load(
    conn: &mut PgConnection,
    tenant: Uuid,
    hub: Uuid,
    by: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE hub_ops.hubs SET current_load = GREATEST(current_load + $3, 0)::int
          WHERE id = $1 AND tenant_id = $2",
    )
    .bind(hub)
    .bind(tenant)
    .bind(by)
    .execute(conn)
    .await?;
    Ok(())
}

/// Shared by assignment and carrier routing, induction row or not. Taken before
/// any induction row lock.
pub(crate) async fn lock_shipment(conn: &mut PgConnection, shipment_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 1))")
        .bind(shipment_id)
        .execute(conn)
        .await?;
    Ok(())
}

async fn carrier_routed<'e>(
    db: impl sqlx::PgExecutor<'e>,
    tenant_id: Uuid,
    shipment_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM hub_ops.carrier_routed_shipments
          WHERE tenant_id = $1 AND shipment_id = $2)",
    )
    .bind(tenant_id)
    .bind(shipment_id)
    .fetch_one(db)
    .await
}

#[async_trait::async_trait]
impl StoreHold for StoreParcels {
    async fn mark_carrier_routed(&self, tenant_id: Uuid, hub_id: Uuid, shipment_id: Uuid) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        lock_shipment(&mut tx, shipment_id).await?;
        sqlx::query(
            "SELECT id FROM hub_ops.parcel_inductions
              WHERE tenant_id = $1 AND shipment_id = $2 ORDER BY id FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(shipment_id)
        .fetch_all(&mut *tx)
        .await?;
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM hub_ops.store_parcels
              WHERE tenant_id = $1 AND shipment_id = $2 AND status NOT IN ('delivered','returned'))",
        )
        .bind(tenant_id)
        .bind(shipment_id)
        .fetch_one(&mut *tx)
        .await?;
        if held {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO hub_ops.carrier_routed_shipments (tenant_id, shipment_id, hub_id)
             VALUES ($1, $2, $3) ON CONFLICT (tenant_id, shipment_id) DO NOTHING",
        )
        .bind(tenant_id)
        .bind(shipment_id)
        .bind(hub_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn held_shipments(&self, tenant_id: Uuid, shipment_ids: &[Uuid]) -> anyhow::Result<HashSet<Uuid>> {
        let held: Vec<Uuid> = sqlx::query_scalar(
            "SELECT shipment_id FROM hub_ops.store_parcels
              WHERE tenant_id = $1 AND shipment_id = ANY($2) AND status NOT IN ('delivered','returned')",
        )
        .bind(tenant_id)
        .bind(shipment_ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(held.into_iter().collect())
    }
}
