//! Neighborhood store earnings and their payout.
//!
//! A store reads its own rows only, and is always the token's `pid`. Finance
//! routes need `payments:reconcile` and refuse any partner or store token.
//! Nothing here moves money: finance pays by bank and records the reference.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use logisticos_auth::{
    claims::Claims,
    jwt::JwtService,
    middleware::AuthClaims,
    partner::{partner_access, PartnerAccess, PartnerScope},
    rbac::permissions,
    require_permission,
};
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{PaginatedResponse, Pagination};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::domain::entities::partner_ledger::{
    is_currency, NewAdjustment, NewSettlement, Settlement, Unsettled, MAX_ADJUSTMENT_CENTS,
};
use crate::infrastructure::db::PartnerLedgerRepo;

type Repo = State<PartnerLedgerRepo>;

pub fn router(repo: PartnerLedgerRepo, jwt: Arc<JwtService>) -> Router {
    Router::new()
        .route("/v1/partner-ledger/me", get(my_ledger))
        .route("/v1/partner-ledger/adjustments", post(create_adjustment))
        .route("/v1/partner-ledger/unsettled", get(unsettled))
        .route("/v1/partner-settlements/me", get(my_settlements))
        .route("/v1/partner-settlements/me/:id", get(my_settlement))
        .route("/v1/partner-settlements", get(list_settlements).post(create_settlement))
        .route("/v1/partner-settlements/:id", get(get_settlement))
        .route("/v1/partner-settlements/:id/approve", post(approve_settlement))
        .route("/v1/partner-settlements/:id/pay", post(pay_settlement))
        .route("/v1/partner-settlements/:id/cancel", post(cancel_settlement))
        .route_layer(axum::middleware::from_fn_with_state(jwt, logisticos_auth::middleware::require_auth))
        .with_state(repo)
}

/// The store the token is bound to.
fn own_store(claims: &Claims) -> AppResult<Uuid> {
    require_permission!(claims, permissions::STORE_LEDGER_READ);
    match partner_access(claims)? {
        PartnerAccess::Scoped(pid) => Ok(pid),
        PartnerAccess::Unscoped => Err(AppError::PartnerContextRequired),
    }
}

pub(super) fn finance(claims: &Claims) -> AppResult<()> {
    // Independent of the partner-scope rollout switch.
    if claims.partner_scope() != PartnerScope::NotPartner {
        return Err(AppError::Forbidden { resource: "tenant finance".into() });
    }
    require_permission!(claims, permissions::PAYMENTS_RECONCILE);
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
pub struct PageQuery {
    page:     Option<u64>,
    per_page: Option<u64>,
}

pub(super) fn pagination(page: Option<u64>, per_page: Option<u64>) -> Pagination {
    let default = Pagination::default();
    Pagination {
        page:     page.unwrap_or(default.page).clamp(1, 1_000_000),
        per_page: per_page.unwrap_or(default.per_page).clamp(1, 100),
    }
}

async fn my_ledger(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Query(q): Query<PageQuery>,
) -> AppResult<Json<Value>> {
    let store = own_store(&claims)?;
    let page = pagination(q.page, q.per_page);
    let (entries, total) = repo.entries(claims.tenant_id, store, &page).await?;
    let balances = repo.balances(claims.tenant_id, store).await?;
    let mut body = json!(PaginatedResponse::new(entries, total, &page));
    body["balances"] = json!(balances);
    Ok(Json(body))
}

async fn unsettled(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Query(q): Query<PageQuery>,
) -> AppResult<Json<PaginatedResponse<Unsettled>>> {
    finance(&claims)?;
    let page = pagination(q.page, q.per_page);
    let (rows, total) = repo.unsettled(claims.tenant_id, &page).await?;
    Ok(Json(PaginatedResponse::new(rows, total, &page)))
}

async fn my_settlements(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Query(q): Query<PageQuery>,
) -> AppResult<Json<PaginatedResponse<Settlement>>> {
    let store = own_store(&claims)?;
    let page = pagination(q.page, q.per_page);
    let (rows, total) = repo.settlements(claims.tenant_id, Some(store), None, &page).await?;
    let rows = rows.into_iter().map(Settlement::for_store).collect();
    Ok(Json(PaginatedResponse::new(rows, total, &page)))
}

/// A settlement and one page of the entries it pays.
async fn detail(repo: &PartnerLedgerRepo, tenant: Uuid, s: Settlement, q: PageQuery) -> AppResult<Json<Value>> {
    let page = pagination(q.page, q.per_page);
    let (entries, total) = repo.settlement_entries(tenant, s.id, &page).await?;
    Ok(Json(json!({ "data": s, "entries": PaginatedResponse::new(entries, total, &page) })))
}

async fn get_settlement(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Path(id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> AppResult<Json<Value>> {
    finance(&claims)?;
    let s = repo.settlement(claims.tenant_id, id, None).await?;
    detail(&repo, claims.tenant_id, s, q).await
}

async fn my_settlement(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Path(id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> AppResult<Json<Value>> {
    let store = own_store(&claims)?;
    let s = repo.settlement(claims.tenant_id, id, Some(store)).await?;
    detail(&repo, claims.tenant_id, s.for_store(), q).await
}

#[derive(Debug, Deserialize)]
pub struct SettlementQuery {
    carrier_id: Option<Uuid>,
    status:     Option<String>,
    page:       Option<u64>,
    per_page:   Option<u64>,
}

async fn list_settlements(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Query(q): Query<SettlementQuery>,
) -> AppResult<Json<PaginatedResponse<Settlement>>> {
    finance(&claims)?;
    let page = pagination(q.page, q.per_page);
    let (rows, total) = repo
        .settlements(claims.tenant_id, q.carrier_id, q.status.as_deref(), &page)
        .await?;
    Ok(Json(PaginatedResponse::new(rows, total, &page)))
}

#[derive(Debug, Deserialize)]
pub struct CreateSettlement {
    carrier_id:   Uuid,
    currency:     String,
    period_start: DateTime<Utc>,
    period_end:   DateTime<Utc>,
}

fn valid_currency(c: &str) -> AppResult<()> {
    if is_currency(c) {
        Ok(())
    } else {
        Err(AppError::Validation("currency must be a three-letter ISO 4217 code".into()))
    }
}

async fn create_settlement(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Json(body): Json<CreateSettlement>,
) -> AppResult<(StatusCode, Json<Value>)> {
    finance(&claims)?;
    valid_currency(&body.currency)?;
    if body.period_start >= body.period_end || body.period_end > Utc::now() {
        return Err(AppError::Validation(
            "period_start must be before period_end, and period_end must not be in the future".into(),
        ));
    }
    let (settlement, created) = repo
        .create_draft(&NewSettlement {
            tenant_id:    claims.tenant_id,
            carrier_id:   body.carrier_id,
            currency:     body.currency,
            period_start: body.period_start,
            period_end:   body.period_end,
            actor_id:     claims.user_id,
        })
        .await?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(json!({ "data": settlement }))))
}

async fn approve_settlement(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    finance(&claims)?;
    Ok(match repo.approve(claims.tenant_id, id, claims.user_id).await? {
        Some(s) => Json(json!({ "data": s })).into_response(),
        // Its own code, so a client can tell this from the other conflicts.
        None => {
            let message = "Someone who did not draft or adjust this settlement must approve it.";
            let error = json!({ "error": { "code": "second_person_required", "message": message } });
            (StatusCode::CONFLICT, Json(error)).into_response()
        }
    })
}

#[derive(Debug, Deserialize)]
pub struct PaySettlement {
    bank_reference: String,
}

async fn pay_settlement(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Path(id): Path<Uuid>,
    Json(body): Json<PaySettlement>,
) -> AppResult<Json<Value>> {
    finance(&claims)?;
    let reference = text("bank_reference", &body.bank_reference, 100)?;
    let s = repo.pay(claims.tenant_id, id, claims.user_id, &reference).await?;
    Ok(Json(json!({ "data": s })))
}

async fn cancel_settlement(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    finance(&claims)?;
    let s = repo.cancel(claims.tenant_id, id, claims.user_id).await?;
    Ok(Json(json!({ "data": s })))
}

/// Trimmed, required, and at most `max` characters.
fn text(field: &str, value: &str, max: usize) -> AppResult<String> {
    let v = value.trim();
    if v.is_empty() || v.chars().count() > max {
        return Err(AppError::Validation(format!("{field} is required, at most {max} characters")));
    }
    Ok(v.to_owned())
}

#[derive(Debug, Deserialize)]
pub struct CreateAdjustment {
    carrier_id:      Uuid,
    amount_cents:    i64,
    currency:        String,
    reason:          String,
    idempotency_key: String,
    #[serde(default)]
    shipment_id:     Option<Uuid>,
}

async fn create_adjustment(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Json(body): Json<CreateAdjustment>,
) -> AppResult<(StatusCode, Json<Value>)> {
    finance(&claims)?;
    valid_currency(&body.currency)?;
    if body.amount_cents == 0 || body.amount_cents.unsigned_abs() > MAX_ADJUSTMENT_CENTS.unsigned_abs() {
        return Err(AppError::Validation("amount_cents must be non-zero and within limits".into()));
    }
    let (entry, created) = repo
        .adjust(&NewAdjustment {
            tenant_id:       claims.tenant_id,
            carrier_id:      body.carrier_id,
            amount_cents:    body.amount_cents,
            currency:        body.currency,
            reason:          text("reason", &body.reason, 500)?,
            idempotency_key: text("idempotency_key", &body.idempotency_key, 100)?,
            shipment_id:     body.shipment_id,
            actor_id:        claims.user_id,
        })
        .await?;
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    Ok((status, Json(json!({ "data": entry }))))
}

#[cfg(test)]
#[path = "partner_ledger_tests.rs"]
mod tests;
