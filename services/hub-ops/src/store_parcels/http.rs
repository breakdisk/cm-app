//! `/v1/store-parcels`. A store is always the token's `pid`, never a field of
//! the request; hub routes refuse a token that carries one.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use logisticos_auth::{
    claims::Claims,
    middleware::AuthClaims,
    partner::{self, partner_access, PartnerAccess},
    rbac::permissions,
};
use logisticos_errors::AppError;
use logisticos_types::{PaginatedResponse, Pagination};
use serde::Deserialize;
use uuid::Uuid;

use super::{
    service::{Actor, Assign, Scan, Stamp},
    HubView, Status, StoreError, StoreParcels, StoreView,
};
use crate::api::http::driver_scope;

const MAX_PER_PAGE: u64 = 100;
type Reply = Result<Json<serde_json::Value>, StoreError>;
type Stores = State<Arc<StoreParcels>>;

pub fn routes(stores: Arc<StoreParcels>) -> Router {
    Router::new()
        .route("/v1/store-parcels", get(list).post(assign))
        .route("/v1/store-parcels/dispatch", post(dispatch))
        .route("/v1/store-parcels/receive", post(receive))
        .route("/v1/store-parcels/release", post(release))
        .route("/v1/store-parcels/return", post(return_to_hub))
        .route("/v1/store-parcels/:id/report", post(report))
        .with_state(stores)
}

fn hub_actor(claims: &AuthClaims, permission: &'static str) -> Result<Actor, StoreError> {
    claims.require_permission(permission)?;
    partner::require_unscoped(claims, "hub operations")?;
    // Whatever the rollout switch says, a partner-bound token is not the hub.
    if claims.pid.is_some() {
        return Err(AppError::Forbidden { resource: "hub operations".to_owned() }.into());
    }
    Ok(actor(claims, None))
}

/// `access` is the token's partner scope. A store route with none is refused.
fn store_actor(
    claims: &AuthClaims,
    access: PartnerAccess,
    permission: &'static str,
) -> Result<Actor, StoreError> {
    claims.require_permission(permission)?;
    match access {
        PartnerAccess::Scoped(store) => Ok(actor(claims, Some(store))),
        PartnerAccess::Unscoped => Err(AppError::PartnerContextRequired.into()),
    }
}

fn actor(claims: &Claims, store: Option<Uuid>) -> Actor {
    Actor { tenant_id: claims.tenant_id, user_id: claims.user_id, store }
}

fn required(name: &str, value: &str, max: usize) -> Result<String, StoreError> {
    let value = value.trim();
    if value.is_empty() || value.len() > max {
        return Err(AppError::Validation(format!("{name} must be 1 to {max} characters")).into());
    }
    Ok(value.to_owned())
}

#[derive(Deserialize)]
struct AssignBody {
    hub_id: Uuid,
    carrier_id: Uuid,
    awb: String,
    client_ref: String,
    #[serde(default)]
    device_timestamp: Option<DateTime<Utc>>,
}

async fn assign(
    State(stores): Stores,
    claims: AuthClaims,
    Json(body): Json<AssignBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), StoreError> {
    let actor = hub_actor(&claims, permissions::SHIPMENT_UPDATE)?;
    let req = Assign {
        hub_id: body.hub_id,
        carrier_id: body.carrier_id,
        awb: required("awb", &body.awb, 64)?,
        stamp: Stamp {
            client_ref: required("client_ref", &body.client_ref, 100)?,
            device_timestamp: body.device_timestamp,
        },
    };
    let parcel = stores.assign(actor, req).await?;
    Ok((StatusCode::CREATED, Json(stores.view(actor, parcel).await?)))
}

#[derive(Deserialize)]
struct ScanBody {
    awb: String,
    client_ref: String,
    device_timestamp: DateTime<Utc>,
}

#[derive(Deserialize)]
struct ReleaseBody {
    #[serde(flatten)]
    scan: ScanBody,
    rider_user_id: Uuid,
}

async fn run(stores: &StoreParcels, actor: Actor, scan: Scan, body: ScanBody) -> Reply {
    let awb = required("awb", &body.awb, 64)?;
    let stamp = Stamp {
        client_ref: required("client_ref", &body.client_ref, 100)?,
        device_timestamp: Some(body.device_timestamp),
    };
    let parcel = stores.scan(actor, &awb, scan, stamp).await?;
    Ok(Json(stores.view(actor, parcel).await?))
}

async fn dispatch(State(stores): Stores, claims: AuthClaims, Json(body): Json<ScanBody>) -> Reply {
    let actor = hub_actor(&claims, permissions::SHIPMENT_UPDATE)?;
    run(&stores, actor, Scan::Dispatch, body).await
}

async fn return_to_hub(State(stores): Stores, claims: AuthClaims, Json(body): Json<ScanBody>) -> Reply {
    let actor = hub_actor(&claims, permissions::SHIPMENT_UPDATE)?;
    run(&stores, actor, Scan::Return, body).await
}

async fn receive(State(stores): Stores, claims: AuthClaims, Json(body): Json<ScanBody>) -> Reply {
    let actor = store_actor(&claims, partner_access(&claims)?, permissions::TOTES_RECEIVE)?;
    run(&stores, actor, Scan::Receive, body).await
}

async fn release(State(stores): Stores, claims: AuthClaims, Json(body): Json<ReleaseBody>) -> Reply {
    let actor = store_actor(&claims, partner_access(&claims)?, permissions::TOTES_RELEASE)?;
    run(&stores, actor, Scan::Release { rider: body.rider_user_id }, body.scan).await
}

#[derive(Deserialize)]
struct ReportBody {
    kind: String,
    client_ref: String,
    device_timestamp: DateTime<Utc>,
    #[serde(default)]
    note: Option<String>,
}

async fn report(
    State(stores): Stores,
    claims: AuthClaims,
    Path(id): Path<Uuid>,
    Json(body): Json<ReportBody>,
) -> Reply {
    let access = partner_access(&claims)?;
    let actor = if claims.pid.is_some() {
        store_actor(&claims, access, permissions::TOTES_RECEIVE)?
    } else {
        hub_actor(&claims, permissions::SHIPMENT_UPDATE)?
    };
    let kind = match body.kind.as_str() {
        "missing" => Status::Missing,
        "damaged" => Status::Damaged,
        _ => return Err(AppError::Validation("kind must be missing or damaged".to_owned()).into()),
    };
    let note = body.note.as_deref().map(|n| required("note", n, 500)).transpose()?;
    let stamp = Stamp {
        client_ref: required("client_ref", &body.client_ref, 100)?,
        device_timestamp: Some(body.device_timestamp),
    };
    let parcel = stores.report(actor, id, kind, stamp, note.as_deref()).await?;
    Ok(Json(stores.view(actor, parcel).await?))
}

#[derive(Deserialize)]
struct ListQuery {
    page: Option<u64>,
    per_page: Option<u64>,
    /// One status, or several separated by commas.
    status: Option<String>,
}

fn statuses(raw: &str) -> Result<Vec<Status>, AppError> {
    raw.split(',')
        .map(|s| {
            serde_json::from_value(serde_json::Value::from(s.trim()))
                .map_err(|_| AppError::Validation("status is not a parcel status".to_owned()))
        })
        .collect()
}

async fn list(State(stores): Stores, claims: AuthClaims, Query(q): Query<ListQuery>) -> Reply {
    let access = partner_access(&claims)?;
    let actor = if claims.pid.is_some() {
        store_actor(&claims, access, permissions::TOTES_READ)?
    } else {
        driver_scope::require_office(&claims)?;
        hub_actor(&claims, permissions::SHIPMENT_READ)?
    };
    let default = Pagination::default();
    let page = Pagination {
        // Bounded so the offset cannot overflow.
        page: q.page.unwrap_or(default.page).clamp(1, 1_000_000),
        per_page: q.per_page.unwrap_or(default.per_page).clamp(1, MAX_PER_PAGE),
    };
    let wanted = q.status.as_deref().map(statuses).transpose()?;
    let (rows, total) = stores.list(actor.tenant_id, actor.store, wanted.as_deref(), &page).await?;
    let data = rows
        .into_iter()
        .map(|(parcel, name)| {
            if actor.store.is_some() {
                serde_json::to_value(StoreView::from(parcel))
            } else {
                serde_json::to_value(HubView::new(parcel, name))
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AppError::internal(e.into()))?;
    serde_json::to_value(PaginatedResponse::new(data, total, &page))
        .map(Json)
        .map_err(|e| AppError::internal(e.into()).into())
}
