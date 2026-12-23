//! Stop and return: staff take a parcel at a hub or a store out of delivery.
//! It is the cancellation's own transaction, without a cancellation: nothing is
//! published for it, so nothing is refunded.

use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::dispatch_queue_repo::{cancel_in_tx, lock_dispatch_change, PgDispatchQueueRepository};
use super::partner_job_repo::{claimed_only, holders_under_lock, lock_shipments, open_job};
use crate::domain::entities::partner_job::JobStatus;

#[derive(Debug, Clone)]
pub struct StopShipment {
    pub tenant_id: Uuid,
    pub shipment_id: Uuid,
    pub actor_id: Uuid,
    pub reason_code: String,
    pub note: Option<String>,
    /// order-intake has the shipment as `at_hub`.
    pub at_hub: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopRefusal {
    NotAtHub,
    WithDriver,
    WithCarrier,
    WithRider,
    AlreadyReturning,
    NotEligible,
    ShipmentFinished,
}

impl StopRefusal {
    pub const fn code(self) -> &'static str {
        match self {
            Self::NotAtHub => "not_at_hub",
            Self::WithDriver => "with_driver",
            Self::WithCarrier => "with_carrier",
            Self::WithRider => "with_rider",
            Self::AlreadyReturning => "already_returning",
            Self::NotEligible => "not_eligible",
            Self::ShipmentFinished => "shipment_finished",
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::NotAtHub => "The parcel is not at a hub",
            Self::WithDriver => "A driver has this shipment",
            Self::WithCarrier => "A carrier was asked to take this shipment",
            Self::WithRider => "A rider has the parcel",
            Self::AlreadyReturning => "The parcel is already on its way back",
            Self::NotEligible => "Whole-home moves and truck bookings cannot be stopped here",
            Self::ShipmentFinished => "The shipment is finished",
        }
    }
}

#[derive(Debug)]
pub enum StopOutcome {
    /// `held_by` is `hub` or `store`. `offers` are the ones this call closed.
    Stopped { held_by: String, offers: Vec<(Uuid, Vec<Uuid>)> },
    Refused(StopRefusal),
    /// Another tenant's shipment.
    NotFound,
}

impl PgDispatchQueueRepository {
    pub async fn stop_shipment(&self, stop: &StopShipment) -> anyhow::Result<StopOutcome> {
        use StopOutcome::Refused;
        use StopRefusal as R;
        let (tenant, shipment) = (stop.tenant_id, stop.shipment_id);
        let mut tx = self.pool().begin().await?;
        lock_dispatch_change(&mut tx, shipment).await?;
        // Queue row, then job: everything below is read under those locks.
        lock_shipments(&mut tx, tenant, &[shipment]).await?;

        if theirs(&mut tx, tenant, shipment).await? {
            return Ok(StopOutcome::NotFound);
        }
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT held_by FROM dispatch.shipment_stops WHERE shipment_id = $1 AND tenant_id = $2",
        )
        .bind(shipment)
        .bind(tenant)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(held_by) = stored {
            return Ok(StopOutcome::Stopped { held_by, offers: Vec::new() });
        }

        let queued = sqlx::query(
            "SELECT status, service_type, marketplace_booking_id, carrier_asked_at,
                    COALESCE(dispatched_at < NOW() - INTERVAL '2 minutes', true) AS settled
               FROM dispatch.dispatch_queue
              WHERE shipment_id = $1 AND tenant_id = $2",
        )
        .bind(shipment)
        .bind(tenant)
        .fetch_optional(&mut *tx)
        .await?;
        let status: String = queued.as_ref().map(|q| q.try_get("status")).transpose()?.unwrap_or_default();
        let cancelled: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatch.shipment_cancellations
                             WHERE shipment_id = $1 AND tenant_id = $2)",
        )
        .bind(shipment)
        .bind(tenant)
        .fetch_one(&mut *tx)
        .await?;
        if cancelled || status == "cancelled" {
            return Ok(Refused(R::ShipmentFinished));
        }
        if let Some(q) = &queued {
            if status == "held"
                || q.try_get::<Option<Uuid>, _>("marketplace_booking_id")?.is_some()
                || q.try_get::<String, _>("service_type")? == "home_move"
            {
                return Ok(Refused(R::NotEligible));
            }
        }
        let holders = holders_under_lock(&mut tx, tenant, shipment).await?;
        if holders.delivered {
            return Ok(Refused(R::ShipmentFinished));
        }

        match open_job(&mut tx, tenant, shipment).await? {
            Some(job) => {
                if job.status == JobStatus::ReturnPending {
                    return Ok(Refused(R::AlreadyReturning));
                }
                // A failed attempt's parcel still reads `with_rider` until it
                // is scanned back; anything else scanned out is with a rider.
                if job.status == JobStatus::OutForDelivery
                    || job.status != JobStatus::Failed && job.parcel_status.as_deref() == Some("with_rider")
                {
                    return Ok(Refused(R::WithRider));
                }
            }
            None => {
                let (settled, carrier_asked) = match &queued {
                    Some(q) => (
                        q.try_get("settled")?,
                        q.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("carrier_asked_at")?.is_some(),
                    ),
                    None => (true, false),
                };
                // An open offer is why its row reads `dispatched`; it closes below.
                if holders.open_task
                    || holders.in_flight
                    || !holders.open_offer && claimed_only(&status, settled, &holders)
                {
                    return Ok(Refused(R::WithDriver));
                }
                if carrier_asked || holders.with_carrier {
                    return Ok(Refused(R::WithCarrier));
                }
                if !stop.at_hub {
                    return Ok(Refused(R::NotAtHub));
                }
            }
        }

        let (done, job) = cancel_in_tx(&mut tx, tenant, shipment).await?;
        let held_by = if job == Some(JobStatus::ReturnPending) { "store" } else { "hub" };
        sqlx::query(
            "INSERT INTO dispatch.shipment_stops (shipment_id, tenant_id, actor_id, reason_code, note, held_by)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(shipment)
        .bind(tenant)
        .bind(stop.actor_id)
        .bind(&stop.reason_code)
        .bind(&stop.note)
        .bind(held_by)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(StopOutcome::Stopped { held_by: held_by.into(), offers: done.offers })
    }
}

/// Does dispatch know the shipment as another tenant's?
async fn theirs(conn: &mut PgConnection, tenant: Uuid, shipment: Uuid) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM dispatch.dispatch_queue WHERE shipment_id = $1 AND tenant_id <> $2)
             OR EXISTS (SELECT 1 FROM dispatch.shipment_cancellations WHERE shipment_id = $1 AND tenant_id <> $2)
             OR EXISTS (SELECT 1 FROM dispatch.partner_delivery_jobs WHERE shipment_id = $1 AND tenant_id <> $2)",
    )
    .bind(shipment)
    .bind(tenant)
    .fetch_one(conn)
    .await?)
}
