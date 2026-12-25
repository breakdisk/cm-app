//! Store routes. Administration refuses any partner-bound token, whatever the
//! partner-scope rollout switch says. A store is always the token's `pid`.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::Json,
    routing::{delete, get, post},
    Router,
};
use logisticos_auth::{
    middleware::AuthClaims,
    partner::{partner_access, require_unscoped, require_unscoped_when, PartnerAccess},
    rbac::permissions,
};
use logisticos_errors::{AppError, AppResult};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::service::{NewRate, NewStore, StorePatch, StoreService};

type Svc = State<Arc<StoreService>>;

pub fn router<S>(service: Arc<StoreService>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/v1/store-partners", get(list_stores).post(create_store))
        .route("/v1/store-partners/me", get(my_store))
        .route("/v1/store-partners/directory", get(directory))
        .route("/v1/store-partners/:id", get(get_store).patch(update_store))
        .route("/v1/store-partners/:id/status", post(set_status))
        .route("/v1/store-partners/:id/rates", get(list_rates).post(add_rate))
        .route("/v1/store-partners/:id/members", get(list_members).post(add_member))
        .route("/v1/store-partners/:id/members/:user_id", delete(remove_member))
        .with_state(service)
}

fn admin(claims: &AuthClaims) -> AppResult<()> {
    claims.require_permission(permissions::CARRIERS_MANAGE)?;
    require_unscoped_when(&claims.0, true, "MicroHub administration")
}

#[derive(Debug, Deserialize)]
struct Page {
    status: Option<String>,
    limit:  Option<i64>,
    offset: Option<i64>,
}

fn data<T: serde::Serialize>(value: T) -> Json<Value> {
    Json(json!({ "data": value }))
}

async fn list_stores(State(svc): Svc, claims: AuthClaims, Query(q): Query<Page>) -> AppResult<Json<Value>> {
    admin(&claims)?;
    let stores = svc
        .list(claims.0.tenant_id, q.status, q.limit.unwrap_or(50), q.offset.unwrap_or(0))
        .await?;
    Ok(data(stores))
}

async fn create_store(
    State(svc): Svc,
    claims: AuthClaims,
    Json(body): Json<NewStore>,
) -> AppResult<(StatusCode, Json<Value>)> {
    admin(&claims)?;
    let (store, created) = svc.create(claims.0.tenant_id, claims.0.user_id, body).await?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, data(store)))
}

async fn my_store(State(svc): Svc, claims: AuthClaims) -> AppResult<Json<Value>> {
    claims.require_permission(permissions::TOTES_READ)?;
    let PartnerAccess::Scoped(pid) = partner_access(&claims.0)? else {
        return Err(AppError::PartnerContextRequired);
    };
    Ok(data(svc.get(claims.0.tenant_id, pid).await?))
}

#[derive(Debug, Deserialize)]
struct DirectoryQuery {
    q:      Option<String>,
    status: Option<String>,
}

/// Tenant staff only. Partners and store users also hold some of these
/// permissions, so every partner-bound token is refused.
async fn directory(State(svc): Svc, claims: AuthClaims, Query(q): Query<DirectoryQuery>) -> AppResult<Json<Value>> {
    claims.require_any_permission(&[
        permissions::CARRIERS_READ,
        permissions::SHIPMENT_UPDATE,
        permissions::PAYMENTS_RECONCILE,
    ])?;
    require_unscoped(&claims.0, "the MicroHub directory")?;
    // Also with the rollout switch off: a partner-role token without a pid.
    require_unscoped_when(&claims.0, true, "the MicroHub directory")?;
    Ok(data(svc.directory(claims.0.tenant_id, q.q.as_deref(), q.status).await?))
}

async fn get_store(State(svc): Svc, claims: AuthClaims, Path(id): Path<Uuid>) -> AppResult<Json<Value>> {
    admin(&claims)?;
    Ok(data(svc.get(claims.0.tenant_id, id).await?))
}

async fn update_store(
    State(svc): Svc,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<StorePatch>,
) -> AppResult<Json<Value>> {
    admin(&claims)?;
    Ok(data(svc.update(claims.0.tenant_id, claims.0.user_id, id, body).await?))
}

#[derive(Debug, Deserialize)]
struct StatusBody {
    status: String,
    reason: String,
}

async fn set_status(
    State(svc): Svc,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<StatusBody>,
) -> AppResult<Json<Value>> {
    admin(&claims)?;
    let store = svc
        .set_status(claims.0.tenant_id, claims.0.user_id, id, &body.status, &body.reason)
        .await?;
    Ok(data(store))
}

async fn list_rates(
    State(svc): Svc,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Query(q): Query<Page>,
) -> AppResult<Json<Value>> {
    admin(&claims)?;
    let rates = svc
        .rates(claims.0.tenant_id, id, q.limit.unwrap_or(50), q.offset.unwrap_or(0))
        .await?;
    Ok(data(rates))
}

async fn add_rate(
    State(svc): Svc,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<NewRate>,
) -> AppResult<(StatusCode, Json<Value>)> {
    admin(&claims)?;
    let rate = svc
        .add_rate(claims.0.tenant_id, claims.0.user_id, id, claims.0.currency.as_deref(), body)
        .await?;
    Ok((StatusCode::CREATED, data(rate)))
}

async fn list_members(State(svc): Svc, claims: AuthClaims, Path(id): Path<Uuid>) -> AppResult<Json<Value>> {
    admin(&claims)?;
    Ok(data(svc.members(claims.0.tenant_id, id).await?))
}

#[derive(Debug, Deserialize)]
struct MemberBody {
    user_id: Uuid,
    role:    String,
}

async fn remove_member(
    State(svc): Svc,
    claims: AuthClaims,
    Path((id, user_id)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    admin(&claims)?;
    svc.remove_member(claims.0.tenant_id, claims.0.user_id, id, user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_member(
    State(svc): Svc,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<MemberBody>,
) -> AppResult<Json<Value>> {
    admin(&claims)?;
    let member = svc
        .link_member(claims.0.tenant_id, claims.0.user_id, id, body.user_id, &body.role)
        .await?;
    Ok(data(member))
}
