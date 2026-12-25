//! Store delivery: the hub's reservation call, and the store's own routes.
//! A store is always the token's partner id, never a field in the request.

use std::{collections::HashSet, sync::Arc};

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use logisticos_auth::{
    middleware::AuthClaims,
    partner::{partner_access, PartnerAccess},
    rbac::permissions,
    require_permission,
};
use logisticos_errors::AppError;
use logisticos_types::{DriverId, PaginatedResponse, Pagination};

use crate::{
    api::http::AppState,
    application::services::PartnerDelivery,
    domain::entities::partner_job::{JobStatus, MAX_BATCH},
    infrastructure::db::{BatchOutcome, BatchRefusal, StoreReserveOutcome, StoreReserveRequest, ReleaseOutcome, UnassignOutcome},
};

pub(super) fn coded(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

pub(super) fn delivery(state: &AppState) -> Result<&PartnerDelivery, AppError> {
    state
        .partner
        .as_deref()
        .ok_or_else(|| AppError::ServiceUnavailable("MicroHub delivery is not wired here".into()))
}

/// The store the token acts for. Refused without one, whatever the rollout switch says.
fn store_of(access: PartnerAccess) -> Result<Uuid, AppError> {
    match access {
        PartnerAccess::Scoped(pid) => Ok(pid),
        PartnerAccess::Unscoped => Err(AppError::PartnerContextRequired),
    }
}

#[derive(Debug, Deserialize)]
pub struct ReserveBody {
    pub tenant_id: Uuid,
    pub shipment_id: Uuid,
    pub awb: String,
    pub carrier_id: Uuid,
    pub hub_id: Uuid,
}

/// POST /v1/internal/partner-jobs/reserve
pub async fn reserve(
    State(state): State<Arc<AppState>>,
    Json(b): Json<ReserveBody>,
) -> Result<Response, AppError> {
    if b.awb.is_empty() || b.awb.len() > 64 {
        return Err(AppError::Validation("awb is required".into()));
    }
    let delivery = delivery(&state)?;
    let outcome = delivery
        .jobs
        .reserve(&StoreReserveRequest {
            tenant_id: b.tenant_id,
            shipment_id: b.shipment_id,
            awb: b.awb,
            carrier_id: b.carrier_id,
            hub_id: b.hub_id,
        })
        .await
        .map_err(AppError::Internal)?;
    Ok(match outcome {
        StoreReserveOutcome::Reserved { job_id, status, max_attempts } => {
            delivery.kick();
            Json(json!({ "job_id": job_id, "status": status.as_str(), "max_attempts": max_attempts }))
                .into_response()
        }
        StoreReserveOutcome::Refused(r) => coded(StatusCode::CONFLICT, r.code(), r.message()),
    })
}

#[derive(Debug, Deserialize)]
pub struct ReleaseBody {
    pub tenant_id: Uuid,
}

/// POST /v1/internal/partner-jobs/:job_id/release
pub async fn release(
    Path(job_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(b): Json<ReleaseBody>,
) -> Result<Response, AppError> {
    let delivery = delivery(&state)?;
    let outcome = delivery.jobs.release(b.tenant_id, job_id).await.map_err(AppError::Internal)?;
    Ok(match outcome {
        ReleaseOutcome::Released => {
            delivery.kick();
            Json(json!({ "job_id": job_id, "status": JobStatus::Cancelled.as_str() })).into_response()
        }
        ReleaseOutcome::NotFound => coded(StatusCode::NOT_FOUND, "job_not_found", "No such job"),
        ReleaseOutcome::TooLate => {
            coded(StatusCode::CONFLICT, "job_not_releasable", "The parcel has already moved on")
        }
    })
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub status: Option<String>,
    pub page: Option<u64>,
    pub per_page: Option<u64>,
}

/// GET /v1/partner-delivery/jobs
pub async fn list_jobs(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Query(q): Query<ListQuery>,
) -> Result<Response, AppError> {
    require_permission!(claims, permissions::TOTES_READ);
    let store = store_of(partner_access(&claims)?)?;
    let status = q
        .status
        .as_deref()
        .map(|s| JobStatus::parse(s).ok_or_else(|| AppError::Validation(format!("unknown status {s:?}"))))
        .transpose()?;
    let page = Pagination {
        page: q.page.unwrap_or(1).clamp(1, 100_000),
        per_page: q.per_page.unwrap_or(50).clamp(1, 100),
    };
    // A manager sees recipients; counter staff see AWB and state.
    let contacts = claims.has_permission(permissions::STORE_BATCHES_ASSIGN);
    let (rows, total) = delivery(&state)?
        .jobs
        .list(
            claims.tenant_id,
            store,
            status,
            contacts,
            i64::try_from(page.per_page).unwrap_or(100),
            i64::try_from((page.page - 1) * page.per_page).unwrap_or(0),
        )
        .await
        .map_err(AppError::Internal)?;
    let shown = rows.iter().filter(|r| r.recipient_name.is_some()).count();
    if shown > 0 {
        tracing::info!(user_id = %claims.user_id, tenant_id = %claims.tenant_id, store = %store, shown,
            "audit: store read recipient contacts");
    }
    let total = u64::try_from(total).unwrap_or(0);
    Ok(Json(PaginatedResponse::new(rows, total, &page)).into_response())
}

#[derive(Debug, Deserialize)]
pub struct BatchBody {
    pub rider_user_id: Uuid,
    pub job_ids: Vec<Uuid>,
}

/// POST /v1/partner-delivery/batches
pub async fn create_batch(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Json(b): Json<BatchBody>,
) -> Result<Response, AppError> {
    require_permission!(claims, permissions::STORE_BATCHES_ASSIGN);
    let store = store_of(partner_access(&claims)?)?;
    let distinct: HashSet<&Uuid> = b.job_ids.iter().collect();
    if b.job_ids.is_empty() || b.job_ids.len() > MAX_BATCH || distinct.len() != b.job_ids.len() {
        return Err(AppError::Validation(format!("job_ids takes 1 to {MAX_BATCH} distinct jobs")));
    }
    if !state.dispatch_service.driver_is_assignable(&DriverId::from_uuid(b.rider_user_id)).await {
        return Ok(coded(StatusCode::CONFLICT, "rider_not_cleared", "This rider is not cleared for work"));
    }
    let delivery = delivery(&state)?;
    let outcome = delivery
        .jobs
        .create_batch(claims.tenant_id, store, b.rider_user_id, &b.job_ids, delivery.sequencer.as_ref())
        .await
        .map_err(AppError::Internal)?;
    Ok(match outcome {
        BatchOutcome::Assigned { route_id, assignment_id, stops } => {
            delivery.kick();
            tracing::info!(user_id = %claims.user_id, store = %store, %route_id, stops = stops.len(),
                "store batch assigned");
            (
                StatusCode::CREATED,
                Json(json!({ "data": {
                    "route_id": route_id,
                    "assignment_id": assignment_id,
                    "job_ids": stops,
                    "distance_basis": "direct",
                } })),
            )
                .into_response()
        }
        BatchOutcome::Refused(r) => match r {
            BatchRefusal::JobNotFound => coded(StatusCode::NOT_FOUND, "job_not_found", "No such job"),
            BatchRefusal::JobNotAssignable(id) => coded(
                StatusCode::CONFLICT,
                "job_not_assignable",
                &format!("Job {id} is not on the shelf"),
            ),
            BatchRefusal::RiderNotInStore => coded(
                StatusCode::CONFLICT,
                "rider_not_in_store",
                "The rider is not an active rider of this MicroHub",
            ),
            BatchRefusal::RiderBusy => {
                coded(StatusCode::CONFLICT, "rider_busy", "The rider already has a batch")
            }
            BatchRefusal::StoreNotActive => {
                coded(StatusCode::CONFLICT, "store_not_active", "This MicroHub is not set up yet")
            }
        },
    })
}

/// POST /v1/partner-delivery/jobs/:id/unassign
pub async fn unassign(
    AuthClaims(claims): AuthClaims,
    Path(job_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Response, AppError> {
    require_permission!(claims, permissions::STORE_BATCHES_ASSIGN);
    let store = store_of(partner_access(&claims)?)?;
    let delivery = delivery(&state)?;
    let outcome = delivery
        .jobs
        .unassign(claims.tenant_id, store, job_id)
        .await
        .map_err(AppError::Internal)?;
    Ok(match outcome {
        UnassignOutcome::Unassigned => {
            delivery.kick();
            tracing::info!(user_id = %claims.user_id, store = %store, %job_id, "store job unassigned");
            Json(json!({ "data": { "job_id": job_id, "status": "at_store" } })).into_response()
        }
        UnassignOutcome::NotFound => coded(StatusCode::NOT_FOUND, "job_not_found", "No such job"),
        UnassignOutcome::NotAssigned => coded(
            StatusCode::CONFLICT,
            "job_not_assigned",
            "Only a parcel a rider has not scanned out can be taken back",
        ),
    })
}
