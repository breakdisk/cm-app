use axum::{extract::{Path, Query, State}, Json};
use chrono::NaiveDate;
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;
use logisticos_auth::{middleware::AuthClaims, require_permission};
use logisticos_errors::AppError;
use logisticos_types::{TenantId, DriverId};
use crate::{
    api::http::AppState,
    application::commands::{StartTaskCommand, CompleteTaskCommand, FailTaskCommand, LeaveTaskCommand},
    domain::entities::TaskType,
};
use validator::Validate;

pub async fn list_my_tasks(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let driver_id = DriverId::from_uuid(claims.user_id);
    let tasks = state.task_service.list_my_tasks(&driver_id).await?;
    Ok(Json(serde_json::json!({ "data": tasks })))
}

#[derive(Debug, Deserialize)]
pub struct EarningsQuery {
    /// Window start (inclusive). Defaults to 30 days ago.
    #[serde(default)]
    pub from: Option<chrono::DateTime<chrono::Utc>>,
    /// Window end (exclusive). Defaults to now.
    #[serde(default)]
    pub to: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

/// `GET /v1/drivers/me/earnings?from&to&limit&offset`
///
/// Earnings history for the authenticated driver: Today / This Week totals,
/// daily series (sparkline), and paginated per-task entries. Reads the
/// contractual `payout_cents` snapshot — completed delivery tasks only.
pub async fn my_earnings(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Query(q): Query<EarningsQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let driver_id = DriverId::from_uuid(claims.user_id);
    let now    = chrono::Utc::now();
    let from   = q.from.unwrap_or(now - chrono::Duration::days(30));
    let to     = q.to.unwrap_or(now);
    let limit  = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);

    let view = state.task_service.my_earnings(&driver_id, from, to, limit, offset).await?;
    Ok(Json(serde_json::json!({ "data": view })))
}

#[derive(Debug, Deserialize)]
pub struct ManifestQuery {
    /// Target date in YYYY-MM-DD. Required; we intentionally do not default
    /// to "today" so the caller is forced to think about timezone semantics.
    pub date: NaiveDate,
    /// Optional — when set, only include drivers with `drivers.carrier_id
    /// = carrier_id`. Falls back to the entire tenant when omitted.
    #[serde(default)]
    pub carrier_id: Option<Uuid>,
}

/// `GET /v1/tasks/manifest?date=YYYY-MM-DD&carrier_id=<uuid>`
///
/// Aggregated daily manifest per (driver, task_type). Used by the partner
/// portal's /manifests page; admins can call with no carrier_id to see the
/// whole-tenant view.
pub async fn list_manifest(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
    Query(q): Query<ManifestQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    // A token bound to a partner gets that partner's manifest whatever
    // `carrier_id` it asked for; an unbound token needs a fleet or carrier
    // permission. This used to take any caller's `carrier_id` and check nothing.
    let carrier_id = crate::api::http::partner_scope::manifest_scope(&claims, q.carrier_id)?;
    let tenant_id = TenantId::from_uuid(claims.tenant_id);
    let entries = state.task_service.list_manifest(&tenant_id, carrier_id, q.date).await?;
    Ok(Json(serde_json::json!({
        "data":       entries,
        "date":       q.date,
        "carrier_id": carrier_id,
    })))
}

/// GET /v1/tasks/history
///
/// Returns completed and failed tasks for the authenticated driver.
/// Useful for the driver app's history tab and the admin audit view.
pub async fn list_task_history(
    AuthClaims(claims): AuthClaims,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let driver_id = DriverId::from_uuid(claims.user_id);
    let all_tasks = state.task_service.list_all_tasks(&driver_id).await?;
    // Filter to terminal statuses (completed / failed / cancelled)
    let history: Vec<_> = all_tasks
        .into_iter()
        .filter(|t| {
            matches!(
                t.status.as_str(),
                "completed" | "failed" | "cancelled" | "handed_to_hub"
            )
        })
        .collect();
    let count = history.len();
    Ok(Json(serde_json::json!({ "data": history, "count": count })))
}

/// `GET /v1/drivers/:id/tasks/history`
///
/// Admin variant — returns completed/failed/cancelled tasks for any driver by UUID.
/// Requires `FLEET_VIEW` permission (dispatcher / admin role).
pub async fn admin_list_driver_task_history(
    AuthClaims(claims): AuthClaims,
    Path(driver_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_permission!(claims, logisticos_auth::rbac::permissions::FLEET_VIEW);
    let driver_id = DriverId::from_uuid(driver_id);
    let all_tasks = state.task_service.list_all_tasks(&driver_id).await?;
    let history: Vec<_> = all_tasks
        .into_iter()
        .filter(|t| {
            matches!(
                t.status.as_str(),
                "completed" | "failed" | "cancelled" | "handed_to_hub"
            )
        })
        .collect();
    let count = history.len();
    Ok(Json(serde_json::json!({ "data": history, "count": count })))
}

pub async fn start_task(
    AuthClaims(claims): AuthClaims,
    Path(task_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<axum::http::StatusCode, AppError> {
    let driver_id = DriverId::from_uuid(claims.user_id);
    state.task_service.start_task(&driver_id, StartTaskCommand { task_id }).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn complete_task(
    AuthClaims(claims): AuthClaims,
    Path(task_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<CompleteTaskCommand>,
) -> Result<axum::http::StatusCode, AppError> {
    let driver_id = DriverId::from_uuid(claims.user_id);
    let tenant_id = TenantId::from_uuid(claims.tenant_id);
    // Use the path parameter as authoritative task_id (ignore body's task_id if any)
    let cmd = CompleteTaskCommand { task_id, ..cmd };
    state.task_service.complete_task(&driver_id, &tenant_id, cmd).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub async fn fail_task(
    AuthClaims(claims): AuthClaims,
    Path(task_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<FailTaskCommand>,
) -> Result<axum::http::StatusCode, AppError> {
    let driver_id = DriverId::from_uuid(claims.user_id);
    let tenant_id = TenantId::from_uuid(claims.tenant_id);
    let cmd = FailTaskCommand { task_id, ..cmd };
    state.task_service.fail_task(&driver_id, &tenant_id, cmd).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// `GET /v1/internal/shipments/:shipment_id/driver-contact` — mesh-internal,
/// no JWT: the gateway refuses every `/internal/` path, and Istio asserts the
/// caller. Engagement asks it for the driver's line only after it has checked
/// that its own caller owns the shipment, and never passes the number on.
pub async fn internal_driver_contact(
    Path(shipment_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    match state.task_service.driver_phone_on_shipment(shipment_id).await? {
        Some(phone) => Ok(Json(serde_json::json!({ "data": { "phone": phone } }))),
        None => Err(AppError::NotFound { resource: "Driver on shipment", id: shipment_id.to_string() }),
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Leg {
    Pickup,
    Delivery,
}

#[derive(Debug, Deserialize)]
pub struct HolderQuery {
    pub tenant_id: Uuid,
    pub driver_id: Uuid,
    pub leg: Leg,
    pub task_id: Option<Uuid>,
}

/// `GET /v1/internal/shipments/:shipment_id/holder` — mesh-internal. POD asks it
/// before a driver opens a proof. "No" is `holds: false`, never a 404.
pub async fn internal_job_holder(
    Path(shipment_id): Path<Uuid>,
    Query(q): Query<HolderQuery>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let leg = match q.leg {
        Leg::Pickup => TaskType::Pickup,
        Leg::Delivery => TaskType::Delivery,
    };
    let holds = state.task_service
        .driver_holds_job(q.tenant_id, q.driver_id, shipment_id, leg, q.task_id)
        .await?;
    Ok(Json(serde_json::json!({ "data": { "holds": holds } })))
}

/// `POST /v1/tasks/:id/arrive` — the driver is at the stop. Starts the grace
/// clock if their fix puts them inside the geofence and it is not running yet;
/// answers with the leave quote either way.
pub async fn arrive(
    AuthClaims(claims): AuthClaims,
    Path(task_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let driver_id = DriverId::from_uuid(claims.user_id);
    let quote = state.task_service.arrive(&driver_id, task_id).await?;
    Ok(Json(serde_json::json!({ "data": quote })))
}

/// `GET /v1/tasks/:id/leave` — what leaving this job would cost, before the
/// driver commits: drop (fee) or release (free, paid for the wait). When it
/// cannot be left this way, `mode` is null and `refusal` says why; the grace
/// clock is there either way.
pub async fn leave_quote(
    AuthClaims(claims): AuthClaims,
    Path(task_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, AppError> {
    let driver_id = DriverId::from_uuid(claims.user_id);
    let quote = state.task_service.leave_quote(&driver_id, task_id).await?;
    Ok(Json(serde_json::json!({ "data": quote })))
}

/// `POST /v1/tasks/:id/leave` — leave the job. The server decides drop or
/// release from its own clock; the response is the quote as applied.
pub async fn leave(
    AuthClaims(claims): AuthClaims,
    Path(task_id): Path<Uuid>,
    State(state): State<Arc<AppState>>,
    Json(cmd): Json<LeaveTaskCommand>,
) -> Result<Json<serde_json::Value>, AppError> {
    cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;
    let driver_id = DriverId::from_uuid(claims.user_id);
    let tenant_id = TenantId::from_uuid(claims.tenant_id);
    let applied = state.task_service.leave(&driver_id, &tenant_id, task_id, cmd).await?;
    Ok(Json(serde_json::json!({ "data": applied })))
}
