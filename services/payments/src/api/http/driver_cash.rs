//! Driver cash for finance and admins: who holds it, and recording its receipt.
//! The tenant always comes from the token.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    Json,
};
use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions;
use logisticos_auth::require_permission;
use logisticos_errors::AppError;
use logisticos_types::TenantId;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::api::http::AppState;

#[derive(Debug, Deserialize)]
pub struct HandInRequest {
    pub amount_cents:    i64,
    #[serde(default)]
    pub note:            Option<String>,
    pub idempotency_key: String,
}

pub async fn list_balances(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, AppError> {
    require_permission!(claims, permissions::PAYMENTS_RECONCILE);
    logisticos_auth::partner::require_unscoped(&claims, "driver cash")?;
    let balances = state.driver_cash
        .balances(&TenantId::from_uuid(claims.tenant_id))
        .await
        .map_err(AppError::Internal)?;
    // The tenant's, from the token; a token from before the claim is pesos.
    let currency = claims.currency.as_deref().unwrap_or("PHP");
    Ok(Json(json!({ "data": balances, "currency": currency })))
}

pub async fn record_hand_in(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Path(driver_id): Path<Uuid>,
    Json(body): Json<HandInRequest>,
) -> Result<Json<Value>, AppError> {
    require_permission!(claims, permissions::PAYMENTS_RECONCILE);
    logisticos_auth::partner::require_unscoped(&claims, "driver cash")?;
    let key = body.idempotency_key.trim();
    let note = body.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if key.is_empty() || key.len() > 100 || note.is_some_and(|n| n.chars().count() > 500) {
        return Err(AppError::Validation(
            "idempotency_key is required (up to 100 bytes) and note is at most 500 characters".into(),
        ));
    }
    let hand_in = state.driver_cash
        .hand_in(
            &TenantId::from_uuid(claims.tenant_id),
            driver_id,
            body.amount_cents,
            note,
            claims.user_id,
            key,
        )
        .await?;
    Ok(Json(json!({ "data": hand_in })))
}
