//! order-intake's stop-and-return call. order-intake has checked the user; the
//! internal secret vouches for the tenant and actor in the body.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use logisticos_errors::AppError;

use super::partner_delivery::{coded, delivery};
use crate::api::http::AppState;
use crate::infrastructure::db::{StopOutcome, StopShipment};

#[derive(Debug, Deserialize)]
pub struct StopBody {
    pub tenant_id: Uuid,
    pub actor_id: Uuid,
    pub reason_code: String,
    pub note: Option<String>,
    pub at_hub: bool,
}

const REASONS: &[&str] = &["customer_request", "merchant_request", "wrong_address", "unreachable", "damaged", "other"];

/// POST /v1/internal/shipments/:shipment_id/stop
pub async fn stop(
    Path(shipment_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(b): Json<StopBody>,
) -> Result<Response, AppError> {
    let note = b.note.filter(|n| !n.trim().is_empty());
    if !REASONS.contains(&b.reason_code.as_str())
        || b.reason_code == "other" && note.is_none()
        || note.as_ref().is_some_and(|n| n.chars().count() > 500)
    {
        return Err(AppError::Validation(
            "reason_code is not known, or note is missing for other or over 500 characters".into(),
        ));
    }
    let delivery = delivery(&state)?;
    let outcome = delivery
        .queue
        .stop_shipment(&StopShipment {
            tenant_id: b.tenant_id,
            shipment_id,
            actor_id: b.actor_id,
            reason_code: b.reason_code,
            note,
            at_hub: b.at_hub,
        })
        .await
        .map_err(AppError::Internal)?;
    Ok(match outcome {
        StopOutcome::Stopped { held_by, offers } => {
            state.offer_service.announce_cancelled(b.tenant_id, shipment_id, &offers).await;
            delivery.kick();
            tracing::info!(%shipment_id, actor = %b.actor_id, held_by, "shipment stopped for return");
            Json(json!({ "held_by": held_by })).into_response()
        }
        StopOutcome::Refused(r) => coded(StatusCode::CONFLICT, r.code(), r.message()),
        StopOutcome::NotFound => coded(StatusCode::NOT_FOUND, "not_found", "No such shipment"),
    })
}
