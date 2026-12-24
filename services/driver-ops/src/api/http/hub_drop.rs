//! Admin: the pickup fee a first driver earns when the hub takes the parcel.
//! Fees are only ever added; the latest one in force applies.

use std::sync::Arc;

use axum::{extract::State, http::StatusCode, Json};
use chrono::{DateTime, Utc};
use logisticos_auth::{middleware::AuthClaims, rbac::permissions, require_permission};
use logisticos_errors::AppError;
use serde::Deserialize;

use crate::api::http::AppState;

#[derive(Debug, Deserialize)]
pub struct NewHubDropFee {
    pub amount_cents: i64,
    /// ISO 4217. Required: there is no default currency.
    pub currency: String,
    #[serde(default)]
    pub effective_from: Option<DateTime<Utc>>,
}

impl NewHubDropFee {
    fn problem(&self) -> Option<&'static str> {
        if self.amount_cents < 0 {
            return Some("amount_cents is never negative");
        }
        if self.currency.len() != 3 || !self.currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return Some("currency is a three-letter ISO 4217 code");
        }
        None
    }
}

/// `GET /v1/drivers/hub-drop-fee` — `data` is null when none is in force.
pub async fn get_fee(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_permission!(claims, permissions::BILLING_ADMIN);
    logisticos_auth::partner::require_unscoped(&claims, "hub drop fee")?;
    let fee = state.hub_drops.current_fee(claims.tenant_id).await.map_err(AppError::Internal)?;
    Ok(Json(serde_json::json!({ "data": fee })))
}

/// `POST /v1/drivers/hub-drop-fee`
pub async fn add_fee(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Json(body): Json<NewHubDropFee>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    require_permission!(claims, permissions::BILLING_ADMIN);
    logisticos_auth::partner::require_unscoped(&claims, "hub drop fee")?;
    if let Some(p) = body.problem() {
        return Err(AppError::Validation(p.to_owned()));
    }
    let fee = state
        .hub_drops
        .add_fee(claims.tenant_id, body.amount_cents, &body.currency, body.effective_from, claims.user_id)
        .await
        .map_err(AppError::Internal)?;
    tracing::info!(tenant_id = %claims.tenant_id, user_id = %claims.user_id,
        amount_cents = fee.amount_cents, currency = %fee.currency, "hub drop fee added");
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "data": fee }))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fee_needs_a_currency_and_is_never_negative() {
        let fee = |amount_cents, currency: &str| NewHubDropFee {
            amount_cents,
            currency: currency.into(),
            effective_from: None,
        };
        assert_eq!(fee(0, "AED").problem(), None);
        assert!(fee(-1, "AED").problem().is_some());
        assert!(fee(1, "aed").problem().is_some());
        assert!(fee(1, "").problem().is_some());
        assert!(serde_json::from_str::<NewHubDropFee>(r#"{"amount_cents":1}"#).is_err());
    }
}
