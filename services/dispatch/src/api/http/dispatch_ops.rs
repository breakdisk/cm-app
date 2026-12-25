use axum::{extract::{Path, Query, State}, http::StatusCode, Json};
use std::sync::Arc;
use serde::Deserialize;
use uuid::Uuid;
use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::require_permission;
use logisticos_errors::AppError;
use logisticos_types::{Coordinates, DriverId, TenantId};
use crate::{api::http::AppState, application::commands::QuickDispatchCommand, infrastructure::db::CancelOutcome};

pub async fn quick_dispatch(
    AuthClaims(claims): AuthClaims,
    Path(shipment_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_permission!(claims, logisticos_auth::rbac::permissions::DISPATCH_ASSIGN);
    let tenant_id = TenantId::from_uuid(claims.tenant_id);

    let preferred_driver_id = body.get("preferred_driver_id")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<Uuid>().ok());

    let cmd = QuickDispatchCommand { shipment_id, preferred_driver_id };
    let assignment = state.dispatch_service.quick_dispatch(tenant_id, cmd).await?;

    Ok(Json(serde_json::json!({
        "data": {
            "assignment_id": assignment.id,
            "driver_id": assignment.driver_id.inner(),
            "status": "pending"
        }
    })))
}

/// Internal: POST /v1/internal/shipments/:shipment_id/requeue
///
/// Re-queues a delivery-failed shipment back to `pending` so the dispatch
/// engine can assign a new driver. Called by the business-logic ECA engine
/// when a `DELIVERY_FAILED` event fires the failed-delivery rule.
/// No auth required — only callable from inside the service mesh.
pub async fn requeue_shipment(
    Path(shipment_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, AppError> {
    state.queue_repo
        .reset_to_pending(shipment_id)
        .await
        .map_err(AppError::Internal)?;
    tracing::info!(shipment_id = %shipment_id, "Shipment requeued for dispatch retry via internal endpoint");
    Ok(StatusCode::NO_CONTENT)
}

/// Internal (no JWT): POST /v1/internal/shipments/:shipment_id/assign
///
/// Called by the AI layer's `assign_driver` MCP tool within the service mesh.
/// Accepts an optional `driver_id` to override heuristic selection.
/// Istio mTLS gates caller identity — no JWT required.
pub async fn internal_assign(
    Path(shipment_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, AppError> {
    let tenant_id_str = body["tenant_id"].as_str().unwrap_or("");
    let tenant_id = tenant_id_str
        .parse::<Uuid>()
        .map(TenantId::from_uuid)
        .map_err(|_| AppError::Validation("tenant_id is required and must be a valid UUID".into()))?;

    let preferred_driver_id = body["driver_id"]
        .as_str()
        .and_then(|s| s.parse::<Uuid>().ok());

    let cmd = QuickDispatchCommand { shipment_id, preferred_driver_id };
    let assignment = state.dispatch_service.assign_for_agent(tenant_id, cmd).await?;

    Ok(Json(serde_json::json!({
        "data": {
            "assignment_id": assignment.id,
            "driver_id":     assignment.driver_id.inner(),
            "status":        "pending"
        }
    })))
}

/// Internal (no JWT): GET /v1/internal/home-reservations/:shipment_id
///
/// The lead who reserved a whole-home move, for order-intake to tell the
/// customer "Team {lead}". 404 until a lead claims it.
pub async fn internal_home_reservation(
    Path(shipment_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let home = state.home.as_ref().ok_or_else(|| AppError::ServiceUnavailable("Home moves are not wired here".into()))?;
    let view = home
        .reservation(shipment_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or_else(|| AppError::NotFound { resource: "Home reservation", id: shipment_id.to_string() })?;
    Ok(Json(serde_json::json!({ "data": view })))
}

#[derive(Debug, Deserialize)]
pub struct SideSlotsRequest {
    pub tenant_id: Uuid,
    /// support | emergency
    pub slot: String,
    #[serde(default = "one")]
    pub count: usize,
    /// Each lead's net pay for their truck, after commission.
    pub payout_cents: Option<i64>,
    /// How long the offer stands. An emergency truck is needed now.
    #[serde(default = "default_side_ttl_minutes")]
    pub ttl_minutes: i64,
}

fn one() -> usize { 1 }
fn default_side_ttl_minutes() -> i64 { 15 }

#[derive(Debug, Deserialize)]
pub struct OpsSlotsRequest {
    /// support | emergency
    pub slot: String,
    #[serde(default = "one")]
    pub count: usize,
    /// Each lead's net pay for their truck. Left out, the offer shows none.
    #[serde(default)]
    pub payout_cents: Option<i64>,
    #[serde(default = "default_side_ttl_minutes")]
    pub ttl_minutes: i64,
}

/// Ops console: POST /v1/home-moves/:shipment_id/slots
///
/// Offer a home move's second truck again - a joint mission whose support
/// slot nobody took, or an extra truck an addendum needs. The automatic
/// paths (a captain's claim, a paid addendum) do this by themselves; this is
/// how ops does it when one went unfilled.
pub async fn ops_side_slots(
    AuthClaims(claims): AuthClaims,
    Path(shipment_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<OpsSlotsRequest>,
) -> Result<(axum::http::StatusCode, Json<serde_json::Value>), AppError> {
    require_permission!(claims, logisticos_auth::rbac::permissions::DISPATCH_ASSIGN);
    if !(1..=4).contains(&req.count) {
        return Err(AppError::Validation("One to four trucks at a time".into()));
    }
    let ttl = req.ttl_minutes.clamp(5, 24 * 60) * 60;
    let offers = state
        .offer_service
        .broadcast_side_slots(TenantId::from_uuid(claims.tenant_id), shipment_id, &req.slot, req.count, req.payout_cents, ttl)
        .await?;
    tracing::info!(%shipment_id, slot = %req.slot, by = %claims.user_id, offers = offers.len(), "ops offered a home-move slot");
    Ok((axum::http::StatusCode::CREATED, Json(serde_json::json!({ "data": { "offers": offers } }))))
}

/// Internal (no JWT): POST /v1/internal/home-moves/:shipment_id/slots
///
/// order-intake asks for more trucks on a home move: an Emergency Secondary
/// Dispatch when a paid addendum outgrows the trucks booked, or a support
/// slot offered again. 201 with the offers made; 422 when no lead can fill it.
pub async fn internal_side_slots(
    Path(shipment_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(req): Json<SideSlotsRequest>,
) -> Result<(axum::http::StatusCode, Json<serde_json::Value>), AppError> {
    if !(1..=4).contains(&req.count) {
        return Err(AppError::Validation("One to four trucks at a time".into()));
    }
    let ttl = req.ttl_minutes.clamp(5, 24 * 60) * 60;
    let offers = state
        .offer_service
        .broadcast_side_slots(TenantId::from_uuid(req.tenant_id), shipment_id, &req.slot, req.count, req.payout_cents, ttl)
        .await?;
    Ok((axum::http::StatusCode::CREATED, Json(serde_json::json!({ "data": { "offers": offers } }))))
}

/// Internal (no JWT): GET /v1/internal/drivers/available
///
/// Called by the AI layer's `get_available_drivers` MCP tool.
/// Returns online, unassigned drivers near the given lat/lng within radius_km.
#[derive(Debug, Deserialize)]
pub struct AvailableDriversQuery {
    lat:       f64,
    lng:       f64,
    radius_km: Option<f64>,
    tenant_id: Uuid,
}

pub async fn internal_available_drivers(
    Query(q): Query<AvailableDriversQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let tenant_id = TenantId::from_uuid(q.tenant_id);
    let anchor    = Coordinates { lat: q.lat, lng: q.lng };
    let radius_km = q.radius_km.unwrap_or(10.0).clamp(1.0, 50.0);

    let drivers = state
        .dispatch_service
        .list_available_drivers(&tenant_id, anchor, radius_km)
        .await?;

    let data: Vec<serde_json::Value> = drivers.iter().map(|d| serde_json::json!({
        "driver_id":        d.driver_id.inner(),
        "name":             d.name,
        "distance_km":      d.distance_km,
        "active_stop_count": d.active_stop_count,
        "vehicle_type":     d.vehicle_type,
        "location": {
            "lat": d.location.lat,
            "lng": d.location.lng,
        }
    })).collect();

    Ok(Json(serde_json::json!({ "drivers": data, "count": data.len() })))
}

/// Admin: POST /v1/queue/:shipment_id/cancel-dispatch
///
/// Takes a dispatched shipment off its driver (assignment and tasks) and returns
/// it to `pending` so the dispatcher can reassign. Scoped to the caller's
/// tenant. Refused once the driver has the parcel.
pub async fn cancel_queue_dispatch(
    AuthClaims(claims): AuthClaims,
    Path(shipment_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<axum::response::Response, AppError> {
    use axum::response::IntoResponse;
    require_permission!(claims, logisticos_auth::rbac::permissions::DISPATCH_ASSIGN);

    let outcome = state.dispatch_service
        .cancel_dispatch(&TenantId::from_uuid(claims.tenant_id), shipment_id)
        .await?;

    let (code, message) = match outcome {
        CancelOutcome::Released(_) => {
            tracing::info!(
                shipment_id = %shipment_id,
                tenant_id   = %claims.tenant_id,
                "Dispatch cancelled by ops — shipment returned to pending queue"
            );
            return Ok(Json(serde_json::json!({
                "data": {
                    "shipment_id": shipment_id,
                    "status":      "pending",
                    "message":     "Dispatch cancelled — shipment returned to queue"
                }
            })).into_response());
        }
        CancelOutcome::NotDispatched => return Err(AppError::NotFound {
            resource: "Dispatched shipment",
            id: shipment_id.to_string(),
        }),
        CancelOutcome::MarketplaceBooking => (
            "MARKETPLACE_BOOKING",
            "This shipment is managed by a truck booking and cannot be returned to the dispatch queue here",
        ),
        CancelOutcome::AlreadyDelivered => (
            "ALREADY_DELIVERED",
            "This shipment has been delivered — there is no dispatch to cancel",
        ),
        CancelOutcome::ParcelWithDriver => (
            "PARCEL_WITH_DRIVER",
            "The driver has the parcel — the dispatch cannot be cancelled",
        ),
    };
    Ok((
        StatusCode::CONFLICT,
        Json(serde_json::json!({ "error": { "code": code, "message": message } })),
    ).into_response())
}

/// Admin: POST /v1/drivers/:id/cancel-assignment
///
/// Cancels any active (`pending` / `accepted`) dispatch assignment for the
/// driver, re-entering them into the auto-dispatch candidate pool.
/// `:id` is the driver's `drivers.id` UUID (from the dispatch service's
/// driver profile, visible in the dispatch queue `/v1/drivers` list).
pub async fn cancel_driver_assignment(
    AuthClaims(claims): AuthClaims,
    Path(id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_permission!(claims, logisticos_auth::rbac::permissions::DISPATCH_ASSIGN);
    let tenant_id = TenantId::from_uuid(claims.tenant_id);
    let driver_id = DriverId::from_uuid(id);

    let cancelled = state.dispatch_service
        .admin_cancel_driver_assignment(driver_id, &tenant_id)
        .await?;

    Ok(Json(serde_json::json!({
        "data": {
            "driver_id": id,
            "assignment_cancelled": cancelled
        }
    })))
}
