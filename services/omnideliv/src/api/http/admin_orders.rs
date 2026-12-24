//! Ops queues for delivery orders: those the recovery sweep gave up on, and
//! those a courier has held for a while.
//!
//! The sweep escalates an order once and stamps `escalated_at`; these routes
//! are the action available to the human it was escalated to. Gated exactly
//! like `/admin/vendors` (`VENDORS_MANAGE`), and every query is scoped by the
//! caller's JWT tenant -- another tenant's order id is a 404, never a 403, so
//! the endpoint cannot be used to probe for ids.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions::VENDORS_MANAGE;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::http::AppState;
use crate::application::services::recovery_service::{reoffer_order, ReofferError};
use crate::domain::repositories::HeldOrder;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/omnideliv/admin/orders/escalated", get(list_escalated))
        .route("/v1/omnideliv/admin/orders/held", get(list_held))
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
    pub cod_amount_cents:  i64,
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
        cod_amount_cents:  r.cod_amount_cents,
        stops_total:       r.stops_total,
        vendor_names:      r.vendor_names,
        delivery_lat:      r.delivery_lat,
        delivery_lng:      r.delivery_lng,
        last_reoffered_at: r.last_reoffered_at.map(|t| t.to_rfc3339()),
    }).collect()))
}

#[derive(Debug, Default, Deserialize)]
pub struct HeldQuery {
    pub min_minutes: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct HeldRow {
    pub id:                      Uuid,
    pub placed_at:               String,
    pub held_since:              String,
    pub minutes_held:            i64,
    /// True when no claim time was recorded and `held_since` is `placed_at`.
    pub held_since_is_placed_at: bool,
    pub status:                  String,
    pub payment_method:          String,
    pub payment_status:          String,
    pub grand_total_cents:       i64,
    pub cod_amount_cents:        i64,
    pub stops_total:             i64,
    pub vendor_names:            String,
    pub delivery_lat:            Option<f64>,
    pub delivery_lng:            Option<f64>,
    pub exception_open:          bool,
}

const DEFAULT_HELD_MINUTES: i64 = 60;
/// One week.
const MAX_HELD_MINUTES: i64 = 10_080;

/// Who may read the held list, and the age threshold they asked for.
fn held_minutes(claims: &AuthClaims, q: &HeldQuery) -> Result<i64, StatusCode> {
    if !claims.has_permission(VENDORS_MANAGE) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(q.min_minutes.unwrap_or(DEFAULT_HELD_MINUTES).clamp(0, MAX_HELD_MINUTES))
}

fn held_row(r: HeldOrder, now: DateTime<Utc>) -> HeldRow {
    let since = r.claimed_at.unwrap_or(r.placed_at);
    HeldRow {
        id: r.id, placed_at: r.placed_at.to_rfc3339(), held_since: since.to_rfc3339(),
        minutes_held: (now - since).num_minutes().max(0),
        held_since_is_placed_at: r.claimed_at.is_none(),
        status: r.status, payment_method: r.payment_method, payment_status: r.payment_status,
        grand_total_cents: r.grand_total_cents, stops_total: r.stops_total,
        cod_amount_cents: r.cod_amount_cents,
        vendor_names: r.vendor_names, delivery_lat: r.delivery_lat, delivery_lng: r.delivery_lng,
        exception_open: r.exception_open,
    }
}

/// Orders a courier has held for a while, so ops can chase one who went quiet.
async fn list_held(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Query(q): Query<HeldQuery>,
) -> Result<Json<Vec<HeldRow>>, StatusCode> {
    let min_minutes = held_minutes(&claims, &q)?;
    let rows = st.orders.list_held(claims.tenant_id, min_minutes).await.map_err(|e| {
        tracing::error!(err = %e, "held order list failed");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let now = Utc::now();
    Ok(Json(rows.into_iter().map(|r| held_row(r, now)).collect()))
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

#[cfg(test)]
mod held_tests {
    use super::*;
    use chrono::{Duration, TimeZone};
    use logisticos_auth::claims::Claims;

    fn caller(permissions: &[&str]) -> AuthClaims {
        AuthClaims(Claims::new(
            Uuid::new_v4(), Uuid::new_v4(), "demo".into(), "internal".into(),
            "u@example.test".into(), Vec::new(),
            permissions.iter().map(|p| p.to_string()).collect(), 3600,
        ))
    }

    fn minutes(min_minutes: Option<i64>) -> Result<i64, StatusCode> {
        held_minutes(&caller(&[VENDORS_MANAGE]), &HeldQuery { min_minutes })
    }

    #[test]
    fn the_held_list_needs_the_same_permission_as_the_escalated_one() {
        let q = HeldQuery::default();
        assert_eq!(held_minutes(&caller(&["drivers:manage"]), &q), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn the_threshold_defaults_to_an_hour_and_is_kept_within_a_week() {
        assert_eq!(minutes(None), Ok(60));
        assert_eq!(minutes(Some(0)), Ok(0));
        assert_eq!(minutes(Some(-5)), Ok(0));
        assert_eq!(minutes(Some(1_000_000)), Ok(10_080));
    }

    fn held(claimed_at: Option<DateTime<Utc>>, placed_at: DateTime<Utc>) -> HeldOrder {
        HeldOrder {
            id: Uuid::new_v4(), placed_at, status: "collecting".into(),
            payment_method: "cod".into(), payment_status: "pending".into(),
            grand_total_cents: 1, cod_amount_cents: 1, delivery_lat: None, delivery_lng: None,
            stops_total: 1, vendor_names: "Store".into(), exception_open: false, claimed_at,
        }
    }

    #[test]
    fn the_age_counts_from_the_claim_and_says_when_it_cannot() {
        let now = Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap();
        let placed = now - Duration::minutes(200);
        let claimed = now - Duration::minutes(90);

        let row = held_row(held(Some(claimed), placed), now);
        assert_eq!((row.minutes_held, row.held_since_is_placed_at), (90, false));
        assert_eq!(row.held_since, claimed.to_rfc3339());

        let row = held_row(held(None, placed), now);
        assert_eq!((row.minutes_held, row.held_since_is_placed_at), (200, true));
        assert_eq!(row.held_since, placed.to_rfc3339());
    }
}
