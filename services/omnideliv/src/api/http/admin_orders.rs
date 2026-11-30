//! Ops queue for orders the recovery sweep gave up on.
//!
//! The sweep escalates an order once and stamps `escalated_at`; these routes
//! are the action available to the human it was escalated to. Gated exactly
//! like `/admin/vendors` (`VENDORS_MANAGE`), and every query is scoped by the
//! caller's JWT tenant -- another tenant's order id is a 404, never a 403, so
//! the endpoint cannot be used to probe for ids.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions::VENDORS_MANAGE;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::http::AppState;
use crate::application::services::recovery_service::{reoffer_order, ReofferError};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/omnideliv/admin/orders/escalated", get(list_escalated))
        .route("/v1/omnideliv/admin/orders/:id/reoffer", post(reoffer))
}

#[derive(Debug, Serialize)]
pub struct EscalatedRow {
    pub id:                Uuid,
    pub placed_at:         String,
    pub escalated_at:      String,
    pub minutes_waiting:   i64,
    pub status:            String,
    pub payment_method:    String,
    pub payment_status:    String,
    pub grand_total_cents: i64,
    pub stops_total:       i64,
    pub vendor_names:      String,
    pub delivery_lat:      Option<f64>,
    pub delivery_lng:      Option<f64>,
    pub last_reoffered_at: Option<String>,
}

async fn list_escalated(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<Vec<EscalatedRow>>, StatusCode> {
    if !claims.has_permission(VENDORS_MANAGE) {
        return Err(StatusCode::FORBIDDEN);
    }
    let rows = st.orders.list_escalated(claims.tenant_id).await.map_err(|e| {
        tracing::error!(err = %e, "escalated order list failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let now = Utc::now();
    Ok(Json(rows.into_iter().map(|r| EscalatedRow {
        id:                r.id,
        placed_at:         r.placed_at.to_rfc3339(),
        escalated_at:      r.escalated_at.to_rfc3339(),
        minutes_waiting:   (now - r.placed_at).num_minutes().max(0),
        status:            r.status,
        payment_method:    r.payment_method,
        payment_status:    r.payment_status,
        grand_total_cents: r.grand_total_cents,
        stops_total:       r.stops_total,
        vendor_names:      r.vendor_names,
        delivery_lat:      r.delivery_lat,
        delivery_lng:      r.delivery_lng,
        last_reoffered_at: r.last_reoffered_at.map(|t| t.to_rfc3339()),
    }).collect()))
}

#[derive(Debug, Default, Deserialize)]
pub struct ReofferBody {
    /// Defaults to 12, clamped to 1-30.
    pub radius_km: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct ReofferResponse {
    pub offered_to: usize,
    pub radius_km:  f64,
}

async fn reoffer(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    body: axum::body::Bytes,
) -> Result<Json<ReofferResponse>, (StatusCode, Json<serde_json::Value>)> {
    let err = |code: StatusCode, msg: &str| (code, Json(serde_json::json!({ "error": msg })));

    if !claims.has_permission(VENDORS_MANAGE) {
        return Err(err(StatusCode::FORBIDDEN, "forbidden"));
    }
    // An empty body is legal (defaults apply); a malformed one is the caller's
    // mistake and must not silently fall back to the default radius.
    let radius = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<ReofferBody>(&body)
            .map_err(|_| err(StatusCode::BAD_REQUEST, "invalid JSON body"))?
            .radius_km
    };

    match reoffer_order(
        st.orders.as_ref(), st.telemetry.as_ref(), st.dispatch.as_ref(),
        claims.tenant_id, id, Some(claims.user_id), radius,
    ).await {
        Ok(o) => Ok(Json(ReofferResponse {
            offered_to: o.offered_to, radius_km: o.radius_km,
        })),
        Err(ReofferError::NotFound) => Err(err(StatusCode::NOT_FOUND, "order not found")),
        Err(ReofferError::NotAwaitingCourier) =>
            Err(err(StatusCode::CONFLICT, "order is not awaiting a courier")),
        Err(ReofferError::NoDeliveryPoint) =>
            Err(err(StatusCode::CONFLICT, "order has no delivery point to offer to")),
        Err(ReofferError::Upstream(e)) => {
            tracing::error!(err = %e, order_id = %id, "ops re-offer failed");
            Err(err(StatusCode::BAD_GATEWAY, "dispatch unavailable"))
        }
    }
}
