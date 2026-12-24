//! `/v1/internal` — reads for our own services, which work for many tenants.
//!
//! The public routes take the tenant from the caller's token, so a service
//! holding one token could only ever read that tenant. Here the caller proves it
//! is one of ours with the internal secret and names the tenant in the query.

use axum::{
    extract::{Path, Query, State},
    response::Json,
    routing::get,
    Router,
};
use serde::Deserialize;
use uuid::Uuid;

use logisticos_errors::AppError;
use logisticos_types::TenantId;

use crate::domain::repositories::ProfileFilter;
use crate::AppState;

/// Routes only; `super::app` puts the secret in front of them.
pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/internal/customers",              get(list_profiles))
        .route("/v1/internal/customers/:external_id", get(get_profile))
        .route("/v1/internal/segments/membership",    get(get_membership))
}

#[derive(Deserialize)]
struct ListQuery {
    tenant_id:     Uuid,
    days_inactive: Option<u32>,
    limit:         Option<i64>,
    offset:        Option<i64>,
}

async fn list_profiles(
    State(state): State<AppState>,
    Query(q): Query<ListQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let filter = ProfileFilter {
        days_inactive: q.days_inactive,
        limit:         q.limit.unwrap_or(50).clamp(1, 200),
        offset:        q.offset.unwrap_or(0).max(0),
        ..Default::default()
    };
    let profiles = state.profile_svc.list(&TenantId::from_uuid(q.tenant_id), filter).await?;
    let count = profiles.len();
    Ok(Json(serde_json::json!({ "profiles": profiles, "count": count })))
}

#[derive(Deserialize)]
struct TenantQuery {
    tenant_id: Uuid,
}

async fn get_profile(
    State(state): State<AppState>,
    Path(external_id): Path<Uuid>,
    Query(q): Query<TenantQuery>,
) -> Result<impl axum::response::IntoResponse, AppError> {
    let profile = state
        .profile_svc
        .get_by_external_id(&TenantId::from_uuid(q.tenant_id), external_id)
        .await?;
    Ok(Json(profile))
}

#[derive(Deserialize)]
struct MembershipQuery {
    tenant_id:   Uuid,
    customer_id: Uuid,
}

async fn get_membership(
    State(state): State<AppState>,
    Query(q): Query<MembershipQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let segment_ids = state
        .segment_svc
        .membership(&TenantId::from_uuid(q.tenant_id), q.customer_id)
        .await?;
    Ok(Json(serde_json::json!({ "customer_id": q.customer_id, "segment_ids": segment_ids })))
}
