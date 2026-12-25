//! Staff stop a parcel that is at a hub or a store. It is not a cancellation:
//! nothing is published, so nothing is refunded and no other service reacts.
//!
//! Dispatch decides and remembers its answer, so a request that fails after it
//! is finished by asking again.

use logisticos_errors::{AppError, AppResult};
use sqlx::PgPool;
use uuid::Uuid;

use crate::infrastructure::http::dispatch_stop_client::{DispatchStopClient, HeldBy, StopAnswer, StopRequest};

const REASONS: &[&str] = &["customer_request", "merchant_request", "wrong_address", "unreachable", "damaged", "other"];
const MAX_NOTE: usize = 500;

/// Marks our rows in the timeline.
const SOURCE: &str = "stop_and_return";

pub struct StopCommand {
    pub tenant_id: Uuid,
    pub actor_id: Uuid,
    pub shipment_id: Uuid,
    pub reason_code: String,
    pub note: Option<String>,
}

#[derive(Debug)]
pub enum StopOutcome {
    Stopped { held_by: String, status: String },
    Refused { code: String, message: String },
    NotFound,
}

fn refused(code: &str, message: &str) -> StopOutcome {
    StopOutcome::Refused { code: code.into(), message: message.into() }
}

fn finished() -> StopOutcome {
    refused("shipment_finished", "The shipment is finished")
}

pub async fn stop_and_return(
    pool: &PgPool,
    dispatch: &DispatchStopClient,
    cmd: StopCommand,
) -> AppResult<StopOutcome> {
    let note = cmd.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if !REASONS.contains(&cmd.reason_code.as_str()) {
        return Err(AppError::Validation("unknown reason_code".into()));
    }
    if note.is_some_and(|n| n.chars().count() > MAX_NOTE) {
        return Err(AppError::Validation(format!("note takes at most {MAX_NOTE} characters")));
    }
    if cmd.reason_code == "other" && note.is_none() {
        return Err(AppError::Validation("note is required for other".into()));
    }

    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM order_intake.shipments WHERE id = $1 AND tenant_id = $2")
            .bind(cmd.shipment_id)
            .bind(cmd.tenant_id)
            .fetch_optional(pool)
            .await?;
    let Some(status) = status else { return Ok(StopOutcome::NotFound) };
    // Only what is certain here is refused here: the other statuses may lag
    // behind dispatch.
    let at_hub = match status.as_str() {
        "pending" | "confirmed" | "pickup_assigned" | "picked_up" => {
            return Ok(refused("not_at_hub", "The parcel has not reached a hub: cancel it instead"));
        }
        "delivered" | "partial_delivery" | "cancelled" => return Ok(finished()),
        "returned" => {
            let ours: Option<String> = sqlx::query_scalar(
                "SELECT metadata->>'held_by' FROM order_intake.shipment_events
                  WHERE shipment_id = $1 AND tenant_id = $2 AND metadata->>'source' = $3
                  ORDER BY created_at LIMIT 1",
            )
            .bind(cmd.shipment_id)
            .bind(cmd.tenant_id)
            .bind(SOURCE)
            .fetch_optional(pool)
            .await?;
            return Ok(ours.map_or_else(finished, |held_by| StopOutcome::Stopped { held_by, status }));
        }
        other => other == "at_hub",
    };

    let request = StopRequest {
        tenant_id: cmd.tenant_id,
        actor_id: cmd.actor_id,
        reason_code: &cmd.reason_code,
        note,
        at_hub,
    };
    let answer = dispatch.stop(cmd.shipment_id, &request).await.map_err(|e| {
        tracing::warn!(shipment_id = %cmd.shipment_id, err = %e, "stop and return: no answer from dispatch");
        AppError::ServiceUnavailable("Dispatch cannot be reached; try again".into())
    })?;
    Ok(match answer {
        StopAnswer::Stopped(held_by) => {
            let status = record(pool, &cmd, held_by).await?;
            tracing::info!(shipment_id = %cmd.shipment_id, user_id = %cmd.actor_id, held_by = held_by.as_str(),
                reason_code = %cmd.reason_code, "audit: parcel stopped for return");
            StopOutcome::Stopped { held_by: held_by.as_str().into(), status }
        }
        StopAnswer::Refused { code, message } => StopOutcome::Refused { code, message },
        StopAnswer::NotFound => StopOutcome::NotFound,
    })
}

/// The status and the timeline, in one transaction under the shipment's lock.
/// The timeline is read by customers and merchants: never the note.
async fn record(pool: &PgPool, cmd: &StopCommand, held_by: HeldBy) -> AppResult<String> {
    let mut tx = pool.begin().await?;
    let mut status: String = sqlx::query_scalar(
        "SELECT status FROM order_intake.shipments WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(cmd.shipment_id)
    .bind(cmd.tenant_id)
    .fetch_one(&mut *tx)
    .await?;

    // At the hub the parcel is back now. A store's is when the hub scans it in,
    // so that only notes the request, once. A move is always written.
    let (event_type, to) = match held_by {
        HeldBy::Hub if matches!(status.as_str(), "delivered" | "cancelled" | "returned") => return Ok(status),
        HeldBy::Hub => ("status_changed", "returned".to_string()),
        HeldBy::Store => ("return_requested", status.clone()),
    };
    sqlx::query(
        "INSERT INTO order_intake.shipment_events
             (tenant_id, shipment_id, event_type, from_status, to_status, actor_id, actor_type, metadata)
         SELECT $1, $2, $3, $4, $5, $6, 'user',
                jsonb_build_object('location', s.dest_city, 'reason_code', $7::text,
                                   'held_by', $8::text, 'source', $9::text)
           FROM order_intake.shipments s
          WHERE s.id = $2 AND s.tenant_id = $1
            AND ($4 <> $5 OR NOT EXISTS (
                    SELECT 1 FROM order_intake.shipment_events e
                     WHERE e.shipment_id = $2 AND e.tenant_id = $1 AND e.metadata->>'source' = $9))",
    )
    .bind(cmd.tenant_id)
    .bind(cmd.shipment_id)
    .bind(event_type)
    .bind(&status)
    .bind(&to)
    .bind(cmd.actor_id)
    .bind(&cmd.reason_code)
    .bind(held_by.as_str())
    .bind(SOURCE)
    .execute(&mut *tx)
    .await?;
    if held_by == HeldBy::Hub {
        sqlx::query(
            "UPDATE order_intake.shipments SET status = $3, updated_at = NOW() WHERE id = $1 AND tenant_id = $2",
        )
        .bind(cmd.shipment_id)
        .bind(cmd.tenant_id)
        .bind(&to)
        .execute(&mut *tx)
        .await?;
        status = to;
    }
    tx.commit().await?;
    Ok(status)
}
