//! `POST /v1/internal/drivers/:user_id/partner` — carrier makes a driver a
//! store's rider. Mesh-internal; the tenant comes from the calling service.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use logisticos_errors::AppError;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::AppState;
use crate::infrastructure::db::LinkOutcome;

#[derive(Debug, Deserialize)]
pub struct PartnerLink {
    pub tenant_id: Uuid,
    pub carrier_id: Uuid,
}

pub async fn internal_link_partner(
    State(state): State<Arc<AppState>>,
    Path(user_id): Path<Uuid>,
    Json(body): Json<PartnerLink>,
) -> Result<Response, AppError> {
    let outcome = state
        .partner_links
        .link(body.tenant_id, user_id, body.carrier_id)
        .await
        .map_err(AppError::Internal)?;
    let (status, code, message) = match outcome {
        LinkOutcome::Linked => {
            let data = json!({ "data": { "user_id": user_id, "carrier_id": body.carrier_id } });
            return Ok(Json(data).into_response());
        }
        LinkOutcome::NotFound => (StatusCode::NOT_FOUND, "driver_not_found", "No active driver with that user id"),
        LinkOutcome::OtherPartner => (StatusCode::CONFLICT, "other_partner", "The driver belongs to another partner"),
        LinkOutcome::Busy => (StatusCode::CONFLICT, "driver_busy", "The driver has open work"),
    };
    Ok((status, Json(json!({ "error": { "code": code, "message": message } }))).into_response())
}
