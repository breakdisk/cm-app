//! What partners are owed for card sales, read only.
//!
//! A partner reads its own rows, and is always the token's `pid`. The company
//! list is finance's, and refuses any partner or store token.

use std::sync::Arc;

use axum::{
    extract::{Query, State},
    routing::get,
    Json, Router,
};
use logisticos_auth::{
    claims::Claims,
    jwt::JwtService,
    middleware::AuthClaims,
    partner::{partner_access, PartnerAccess},
    rbac::permissions,
    require_permission,
};
use logisticos_errors::{AppError, AppResult};
use logisticos_types::PaginatedResponse;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::partner_ledger::{finance, pagination};
use crate::infrastructure::db::MarketplaceLedgerRepo;

type Repo = State<MarketplaceLedgerRepo>;

pub fn router(repo: MarketplaceLedgerRepo, jwt: Arc<JwtService>) -> Router {
    Router::new()
        .route("/v1/card-sales", get(partner_sales))
        .route("/v1/card-sales/me", get(my_sales))
        .route_layer(axum::middleware::from_fn_with_state(jwt, logisticos_auth::middleware::require_auth))
        .with_state(repo)
}

/// The partner the token is bound to.
fn own_partner(claims: &Claims) -> AppResult<Uuid> {
    require_permission!(claims, permissions::CARRIERS_READ);
    match partner_access(claims)? {
        PartnerAccess::Scoped(pid) => Ok(pid),
        PartnerAccess::Unscoped => Err(AppError::PartnerContextRequired),
    }
}

#[derive(Debug, Deserialize)]
struct PageQuery {
    page:     Option<u64>,
    per_page: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct PartnerQuery {
    carrier_id: Uuid,
    page:       Option<u64>,
    per_page:   Option<u64>,
}

async fn statement(
    repo: &MarketplaceLedgerRepo,
    tenant: Uuid,
    carrier: Uuid,
    page: Option<u64>,
    per_page: Option<u64>,
) -> AppResult<Json<Value>> {
    let page = pagination(page, per_page);
    let (entries, total) = repo.entries(tenant, carrier, &page).await?;
    let mut body = json!(PaginatedResponse::new(entries, total, &page));
    body["balances"] = json!(repo.balances(tenant, carrier).await?);
    Ok(Json(body))
}

async fn my_sales(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Query(q): Query<PageQuery>,
) -> AppResult<Json<Value>> {
    let partner = own_partner(&claims)?;
    statement(&repo, claims.tenant_id, partner, q.page, q.per_page).await
}

async fn partner_sales(
    AuthClaims(claims): AuthClaims,
    State(repo): Repo,
    Query(q): Query<PartnerQuery>,
) -> AppResult<Json<Value>> {
    finance(&claims)?;
    statement(&repo, claims.tenant_id, q.carrier_id, q.page, q.per_page).await
}

#[cfg(test)]
#[path = "card_sales_tests.rs"]
mod tests;
