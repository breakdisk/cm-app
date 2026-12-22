//! Internal (no JWT, shared internal secret) routes the carrier service calls
//! to hold a shipment for a marketplace booking and to dispatch it to one of
//! the carrier's own drivers.
//!
//! Refusals carry a machine-readable `code` in the service's AppError envelope
//! shape: `{"error":{"code","message"}}`. Holds refuse with 409, driver/hold
//! checks with 422.

use axum::{extract::State, http::StatusCode, response::{IntoResponse, Response}, Json};
use serde_json::json;
use std::sync::Arc;

use logisticos_errors::AppError;
use logisticos_types::TenantId;

use crate::{
    api::http::AppState,
    application::{
        commands::MarketplaceDispatchRequest,
        services::{MarketplaceAssignError, MarketplaceRefusal},
    },
    infrastructure::db::{CanEnd, EndedRelease, HoldOutcome},
};

fn coded(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

fn refusal(r: MarketplaceRefusal) -> Response {
    coded(StatusCode::UNPROCESSABLE_ENTITY, r.code(), &format!("Marketplace dispatch refused: {}", r.code()))
}

fn assign_error(e: MarketplaceAssignError) -> Response {
    match e {
        MarketplaceAssignError::Refused(r) => refusal(r),
        MarketplaceAssignError::Other(e) => e.into_response(),
    }
}

/// POST /v1/internal/marketplace/holds
pub async fn place_hold(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MarketplaceDispatchRequest>,
) -> Result<Response, AppError> {
    let outcome = state.queue_repo
        .place_marketplace_hold(req.tenant_id, req.shipment_id, req.booking_id)
        .await
        .map_err(AppError::Internal)?;
    let code = match outcome {
        HoldOutcome::Held => {
            return Ok(Json(json!({ "data": { "status": "held" } })).into_response());
        }
        HoldOutcome::AlreadyBooked => "ALREADY_BOOKED",
        HoldOutcome::AlreadyDispatched => "ALREADY_DISPATCHED",
        HoldOutcome::ShipmentCancelled => "SHIPMENT_CANCELLED",
        HoldOutcome::NotInDispatch => "NOT_IN_DISPATCH",
    };
    Ok(coded(StatusCode::CONFLICT, code, &format!("Shipment cannot be held: {code}")))
}

/// POST /v1/internal/marketplace/holds/release
pub async fn release_hold(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MarketplaceDispatchRequest>,
) -> Result<Response, AppError> {
    let released = if req.include_dispatched {
        let outcome = state.queue_repo
            .release_ended_marketplace_booking(req.tenant_id, req.shipment_id, req.booking_id)
            .await
            .map_err(AppError::Internal)?;
        match outcome {
            EndedRelease::Released => true,
            // Not an error, so a retry after a lost response succeeds.
            EndedRelease::NothingHeld => false,
            EndedRelease::DriverActive => {
                return Ok(coded(
                    StatusCode::CONFLICT,
                    "DRIVER_ACTIVE",
                    "The driver is still assigned to this shipment",
                ));
            }
        }
    } else {
        state.queue_repo
            .release_marketplace_hold(req.tenant_id, req.shipment_id, req.booking_id)
            .await
            .map_err(AppError::Internal)?
    };
    Ok(Json(json!({ "data": { "released": released } })).into_response())
}

/// POST /v1/internal/marketplace/holds/can-end
///
/// Read-only: asked before an operator cancels an accepted booking.
pub async fn can_end(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MarketplaceDispatchRequest>,
) -> Result<Response, AppError> {
    let outcome = state.queue_repo
        .can_end_marketplace_booking(req.tenant_id, req.shipment_id, req.booking_id)
        .await
        .map_err(AppError::Internal)?;
    let (code, message) = match outcome {
        CanEnd::Clear => return Ok(Json(json!({ "data": { "can_end": true } })).into_response()),
        CanEnd::DriverActive => ("DRIVER_ACTIVE", "The driver is still assigned to this shipment"),
        CanEnd::AlreadyCollected => ("ALREADY_COLLECTED", "The cargo has already been collected"),
    };
    Ok(coded(StatusCode::CONFLICT, code, message))
}

fn require_driver_and_carrier(req: &MarketplaceDispatchRequest) -> Result<(), AppError> {
    if req.driver_id.is_none() || req.carrier_id.is_none() {
        return Err(AppError::Validation("driver_id and carrier_id are required".into()));
    }
    Ok(())
}

/// POST /v1/internal/marketplace/assignments/validate
pub async fn validate_assignment(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MarketplaceDispatchRequest>,
) -> Result<Response, AppError> {
    require_driver_and_carrier(&req)?;
    match state.dispatch_service
        .validate_marketplace_driver(TenantId::from_uuid(req.tenant_id), &req)
        .await
    {
        Ok(()) => Ok(Json(json!({ "data": { "ok": true } })).into_response()),
        Err(e) => Ok(assign_error(e)),
    }
}

/// POST /v1/internal/marketplace/assignments
pub async fn assign(
    State(state): State<Arc<AppState>>,
    Json(req): Json<MarketplaceDispatchRequest>,
) -> Result<Response, AppError> {
    require_driver_and_carrier(&req)?;
    match state.dispatch_service
        .assign_marketplace_driver(TenantId::from_uuid(req.tenant_id), &req)
        .await
    {
        Ok(a) => Ok(Json(json!({
            "data": { "assignment_id": a.assignment_id, "driver_id": a.driver_id }
        })).into_response()),
        Err(e) => Ok(assign_error(e)),
    }
}
