use axum::extract::State;
use axum::Json;
use std::sync::Arc;
use logisticos_auth::{middleware::AuthClaims, rbac::permissions};
use logisticos_auth::require_permission;
use logisticos_errors::AppError;
use crate::api::http::AppState;

/// `GET /v1/audit-log`: the company's last 100 entries. They name staff by
/// email, so this needs what the team list needs.
pub async fn list(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_permission!(claims, permissions::USERS_MANAGE);
    let entries = state.audit_log
        .list_by_tenant(claims.tenant_id, 100)
        .await
        .map_err(AppError::Internal)?;
    Ok(Json(serde_json::json!({ "data": entries })))
}
