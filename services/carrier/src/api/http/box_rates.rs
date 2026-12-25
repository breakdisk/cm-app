//! `GET` and `PUT /v1/carriers/:id/balikbayan-rates`.

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    response::Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions;
use logisticos_errors::AppError;

use super::{load_readable_carrier, load_writable_carrier};
use crate::domain::box_rates::{BoxRates, Packing};
use crate::infrastructure::db::StoredBoxRates;
use crate::AppState;

#[derive(Debug, Serialize)]
pub struct BoxRatesResponse {
    carrier_id: Uuid,
    version:    i32,
    updated_at: DateTime<Utc>,
    #[serde(flatten)]
    rates:      BoxRates,
}

impl BoxRatesResponse {
    fn new(carrier_id: Uuid, stored: StoredBoxRates) -> Self {
        Self { carrier_id, version: stored.version, updated_at: stored.saved_at, rates: stored.rates }
    }
}

#[derive(Debug, Deserialize)]
pub struct SaveBoxRates {
    /// The version the editor loaded; absent or 0 when there was none.
    version: Option<i32>,
    /// Absent is `None`, an explicit `null` is `Some(None)`.
    #[serde(default, deserialize_with = "present")]
    packing: Option<Option<Packing>>,
    #[serde(flatten)]
    rates:   BoxRates,
}

fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<Packing>>, D::Error> {
    Option::deserialize(d).map(Some)
}

pub(super) async fn get_box_rates(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
) -> Result<Json<BoxRatesResponse>, AppError> {
    claims.require_permission(permissions::CARRIERS_READ)?;
    load_readable_carrier(&state, &claims, id).await?;
    let stored = state.box_rates.latest(claims.tenant_id, id).await?
        .ok_or_else(|| AppError::NotFound { resource: "Box rate card", id: id.to_string() })?;
    Ok(Json(BoxRatesResponse::new(id, stored)))
}

pub(super) async fn put_box_rates(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    body: Result<Json<SaveBoxRates>, JsonRejection>,
) -> Result<Json<BoxRatesResponse>, AppError> {
    claims.require_any_permission(&[
        permissions::CARRIERS_MANAGE,
        permissions::CARRIERS_MANAGE_OWN,
    ])?;
    load_writable_carrier(&state, &claims, id).await?;

    let Json(mut save) = body.map_err(|e| AppError::Validation(e.body_text()))?;
    match save.packing {
        Some(packing) => save.rates.packing = packing,
        // A page from before packing must not erase it.
        None => {
            let saved = state.box_rates.latest(claims.tenant_id, id).await?;
            if saved.is_some_and(|s| s.rates.packing.is_some()) {
                return Err(AppError::Validation(
                    "These rates have packing prices this page does not know. Reload the page and save again.".into(),
                ));
            }
        }
    }
    save.rates.validate().map_err(AppError::Validation)?;

    let stored = state.box_rates
        .append(claims.tenant_id, id, save.version.unwrap_or(0), &save.rates, claims.user_id)
        .await?
        .ok_or_else(|| AppError::Conflict("These rates were changed by someone else".into()))?;
    Ok(Json(BoxRatesResponse::new(id, stored)))
}
