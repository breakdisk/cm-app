//! `POST /v1/shipments/:id/stop-and-return`. Tenant staff only.

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, middleware::AuthClaims, partner::PartnerScope, rbac::permissions};
use logisticos_errors::AppError;
use logisticos_auth::require_permission;

use crate::api::http::AppState;
use crate::application::services::stop_and_return::{stop_and_return, StopCommand, StopOutcome};

#[derive(Debug, Deserialize)]
pub struct StopBody {
    pub reason_code: String,
    pub note: Option<String>,
}

fn coded(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

/// Never a partner-bound token, whatever the rollout switch says.
fn may_stop(claims: &Claims) -> Result<(), AppError> {
    if claims.partner_scope() != PartnerScope::NotPartner {
        return Err(AppError::Forbidden { resource: "stop and return".into() });
    }
    require_permission!(claims, permissions::DISPATCH_REROUTE);
    Ok(())
}

pub async fn handler(
    AuthClaims(claims): AuthClaims,
    State(state): State<AppState>,
    Path(shipment_id): Path<Uuid>,
    Json(body): Json<StopBody>,
) -> Result<Response, AppError> {
    may_stop(&claims)?;
    let cmd = StopCommand {
        tenant_id: claims.tenant_id,
        actor_id: claims.user_id,
        shipment_id,
        reason_code: body.reason_code,
        note: body.note,
    };
    Ok(match stop_and_return(&state.pool, &state.svc.stop_dispatch, cmd).await? {
        StopOutcome::Stopped { held_by, status } => {
            Json(json!({ "data": { "held_by": held_by, "status": status } })).into_response()
        }
        StopOutcome::Refused { code, message } => coded(StatusCode::CONFLICT, &code, &message),
        StopOutcome::NotFound => coded(StatusCode::NOT_FOUND, "not_found", "No such shipment"),
    })
}
