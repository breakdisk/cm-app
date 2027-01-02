//! HTTP route handlers for the connectors service.
//!
//! Two route groups:
//! - **Unauthenticated**: `/v1/connectors/{platform}/{tenant_id}/webhook`
//!   Secured by HMAC — no JWT. 200 once the order is stored, 503 when it could not be.
//! - **Authenticated**: `/v1/connectors/credentials`
//!   JWT-protected CRUD for managing per-tenant connector credentials.

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json},
    routing::{delete, get, post, put},
    Router,
};
use logisticos_auth::middleware::AuthClaims;
use logisticos_errors::AppError;
use logisticos_outbound::OutboundClient;
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    application::{connector_service::check_shop_addresses, ConnectorService},
    domain::entities::{PickupAddress, Platform},
};

// ── AppState ─────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct AppState {
    pub svc:        Arc<ConnectorService>,
    pub jwt:        Arc<logisticos_auth::jwt::JwtService>,
    pub public_url: String,  // base URL used to build webhook URLs shown to merchants
    /// `None` when this deployment runs no OmniDeliv tier. The catalog sync
    /// route then answers 501 rather than 500 — "this platform does not do
    /// that" reads differently from "this platform is broken".
    pub omnideliv:  Option<Arc<crate::infrastructure::omnideliv_client::OmniDelivClient>>,
    /// One pooled client for outbound calls to merchant storefronts. Building a
    /// `reqwest::Client` per request throws away the connection pool, which for
    /// a paginated catalog sync means a fresh TLS handshake per page.
    pub http:       OutboundClient,
}

// ── Unauthenticated webhook handlers ─────────────────────────────────────────

/// POST /v1/connectors/shopify/{tenant_id}/webhook
async fn shopify_webhook(
    State(state): State<AppState>, Path(tenant_id): Path<Uuid>, headers: HeaderMap, body: Bytes,
) -> StatusCode {
    take_in(&state, Platform::Shopify, tenant_id, &headers, &body, "X-Shopify-Topic", "X-Shopify-Hmac-Sha256").await
}

/// POST /v1/connectors/woocommerce/{tenant_id}/webhook
async fn woocommerce_webhook(
    State(state): State<AppState>, Path(tenant_id): Path<Uuid>, headers: HeaderMap, body: Bytes,
) -> StatusCode {
    take_in(&state, Platform::Woocommerce, tenant_id, &headers, &body, "X-WC-Webhook-Topic", "X-WC-Webhook-Signature").await
}

async fn take_in(
    state: &AppState,
    platform: Platform,
    tenant_id: Uuid,
    headers: &HeaderMap,
    body: &Bytes,
    topic: &str,
    signature: &str,
) -> StatusCode {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    let name = platform.as_str();
    match state.svc.receive(platform, tenant_id, header(topic), body, header(signature)).await {
        Ok(()) => StatusCode::OK,
        Err(AppError::Unauthorized(msg)) => {
            tracing::warn!(company_id = %tenant_id, platform = name, msg, "webhook refused");
            StatusCode::UNAUTHORIZED
        }
        // Not stored: the shop sends it again only if it is told so.
        Err(e) => {
            tracing::error!(error = ?e, company_id = %tenant_id, platform = name, "webhook could not be stored");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

// ── Authenticated credentials management ─────────────────────────────────────

#[derive(Deserialize)]
struct UpsertCredentialsBody {
    platform:       String,
    webhook_secret: String,
    config:         serde_json::Value,
}

/// GET /v1/connectors/credentials — list all active connectors for this tenant
async fn list_credentials(
    State(state): State<AppState>,
    claims: AuthClaims,
) -> impl IntoResponse {
    let result = state.svc.list_credentials(claims.tenant_id, &state.public_url).await;
    match result {
        Ok(list) => Ok::<_, AppError>((StatusCode::OK, Json(list))),
        Err(e)   => Err(e),
    }
}

/// POST /v1/connectors/credentials — create or update connector credentials
async fn upsert_credentials(
    State(state): State<AppState>,
    claims: AuthClaims,
    Json(body): Json<UpsertCredentialsBody>,
) -> impl IntoResponse {
    use crate::domain::entities::ConnectorCredentials;
    use chrono::Utc;

    let platform = Platform::from_str(&body.platform).ok_or_else(|| {
        AppError::Validation(format!("Unknown platform '{}'. Supported: shopify, woocommerce", body.platform))
    })?;

    check_shop_addresses(&body.config)?;

    let creds = ConnectorCredentials {
        id:             uuid::Uuid::new_v4(),
        tenant_id:      claims.tenant_id,
        merchant_id:    claims.user_id,
        tenant_slug:    claims.tenant_slug.clone(),
        platform,
        webhook_secret: body.webhook_secret,
        config:         body.config,
        is_active:      true,
        // Neither is written by `upsert` — reconnecting a shop must not erase
        // when it last synced or silently drop it off the schedule.
        last_synced_at: None,
        sync_interval_mins: None,
        created_at:     Utc::now(),
    };

    state.svc.creds_repo.upsert(&creds).await?;

    let summary = crate::application::connector_service::CredentialsSummary {
        id:          creds.id,
        platform:    creds.platform.as_str().to_string(),
        is_active:   true,
        webhook_url: format!(
            "{}/v1/connectors/{}/{}/webhook",
            state.public_url.trim_end_matches('/'),
            creds.platform.as_str(),
            creds.tenant_id,
        ),
        // Only the saved row knows it: reconnecting keeps the earlier address.
        pickup_address: None,
        // A connection that was just created has, by definition, never synced.
        last_synced_at: None,
        sync_interval_mins: None,
        created_at: creds.created_at,
    };

    Ok::<_, AppError>((StatusCode::CREATED, Json(summary)))
}

/// POST /v1/connectors/catalog/sync — pull this merchant's products into their
/// OmniDeliv storefront.
///
/// Explicitly triggered rather than scheduled. A cron would need a scheduler,
/// a per-tenant cadence and a backfill story, and none of that is worth
/// inventing before a single merchant has synced once; a "Sync now" button and
/// a later cron calling this same route are the same endpoint.
///
/// It confirms nothing. Everything it writes lands unconfirmed and shows up in
/// the vendor's console as needing a human — which is the whole reason the
/// ingest port exists rather than each adapter writing to the catalog directly.
async fn sync_catalog(
    State(state): State<AppState>,
    claims: AuthClaims,
    Query(q): Query<SyncQuery>,
) -> impl IntoResponse {
    let client = state.omnideliv.as_ref().ok_or_else(|| AppError::Validation(
        "this deployment has no OmniDeliv tier configured (OMNIDELIV__INTERNAL_URL)".into(),
    ))?;

    // Which shop to pull from. Resolved rather than defaulted: a merchant with
    // both connectors and no `platform` would otherwise silently get whichever
    // one this code happened to try first, and a Woo menu would quietly
    // overwrite a Shopify one every sync.
    let creds = match q.platform.as_deref() {
        Some(p) => {
            let p = p.to_lowercase();
            if p != "shopify" && p != "woocommerce" {
                return Err(AppError::Validation(format!(
                    "cannot sync a catalog from '{p}' — supported: shopify, woocommerce"
                )));
            }
            state.svc.creds_repo.find(claims.tenant_id, &p).await?.ok_or_else(|| {
                AppError::Validation(format!("no active {p} connector for this tenant"))
            })?
        }
        None => {
            let mut linked: Vec<_> = state
                .svc
                .creds_repo
                .list_for_tenant(claims.tenant_id)
                .await?
                .into_iter()
                .filter(|c| {
                    c.omnideliv_vendor_id().is_some()
                        && matches!(c.platform.as_str(), "shopify" | "woocommerce")
                })
                .collect();

            match linked.len() {
                0 => return Err(AppError::Validation(
                    "no shop is linked to an OmniDeliv store — connect Shopify or \
                     WooCommerce and set `omnideliv_vendor_id` on it".into(),
                )),
                1 => linked.remove(0),
                _ => return Err(AppError::Validation(
                    "more than one shop is linked to a store — say which with \
                     ?platform=shopify or ?platform=woocommerce".into(),
                )),
            }
        }
    };

    // The association a person has to make: which storefront this shop's menu
    // belongs to. A parcel merchant has a connector and no storefront, and that
    // is a normal state rather than a failure.
    let vendor_id = creds.omnideliv_vendor_id().ok_or_else(|| AppError::Validation(
        "this connector is not linked to an OmniDeliv store — set \
         `omnideliv_vendor_id` in its config".into(),
    ))?;

    let platform = creds.platform.as_str();
    // Each adapter's only job is to produce these. Everything about what a sync
    // may overwrite — and what it may never assert — lives in omnideliv.
    let (items, deferred, unpriced) = match platform {
        "shopify" => {
            let items = crate::adapters::shopify_catalog::fetch_products(&state.http, &creds).await?;
            (items, 0usize, 0usize)
        }
        "woocommerce" => {
            let m = crate::adapters::woocommerce_catalog::fetch_products(&state.http, &creds).await?;
            (m.items, m.deferred_variable, m.unpriced)
        }
        other => return Err(AppError::Validation(format!(
            "the {other} connector has no catalog adapter"
        ))),
    };
    let fetched = items.len();

    let report = client
        .ingest_catalog(claims.tenant_id, &claims.tenant_slug, vendor_id, platform, &items)
        .await?;

    tracing::info!(
        tenant_id = %claims.tenant_id, vendor_id = %vendor_id, platform, fetched,
        created = report.created, updated = report.updated, rejected = report.rejected,
        deferred, unpriced,
        "catalog sync complete",
    );

    Ok::<_, AppError>((
        StatusCode::OK,
        Json(serde_json::json!({
            "platform": platform,
            "fetched":  fetched,
            "created":  report.created,
            "updated":  report.updated,
            "rejected": report.rejected,
            // Reported, never merely logged. A sync that dropped rows must not
            // be able to look like a complete one.
            "deferred": deferred,
            "unpriced": unpriced,
            // Said out loud because it is the surprising part: a merchant who
            // syncs 200 items and expects to be selling needs to know why
            // nothing is orderable yet.
            "confirmed": 0,
            "next_step": "Open your Storefront and confirm stock — imported items \
                          are substituted until a person confirms them.",
        })),
    ))
}

#[derive(Deserialize)]
struct SyncQuery {
    platform: Option<String>,
}

/// DELETE /v1/connectors/credentials/:platform — revoke a connector
async fn delete_credentials(
    State(state):    State<AppState>,
    claims: AuthClaims,
    Path(platform):  Path<String>,
) -> impl IntoResponse {
    state.svc.delete_credentials(claims.tenant_id, &platform).await?;
    Ok::<_, AppError>(StatusCode::NO_CONTENT)
}

/// PUT /v1/connectors/credentials/:platform/pickup-address
async fn set_pickup_address(
    State(state): State<AppState>,
    claims: AuthClaims,
    Path(platform): Path<String>,
    Json(address): Json<PickupAddress>,
) -> Result<StatusCode, AppError> {
    state.svc.set_pickup_address(claims.tenant_id, &platform, &address).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /v1/connectors/orders — shop orders that are not shipments yet
async fn open_orders(State(state): State<AppState>, claims: AuthClaims) -> Result<impl IntoResponse, AppError> {
    Ok(Json(state.svc.inbox.open_orders(claims.tenant_id).await?))
}

/// POST /v1/connectors/orders/:id/retry
async fn retry_order(
    State(state): State<AppState>, claims: AuthClaims, Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    found(id, state.svc.inbox.retry(claims.tenant_id, id).await?)
}

/// POST /v1/connectors/orders/:id/dismiss
async fn dismiss_order(
    State(state): State<AppState>, claims: AuthClaims, Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    found(id, state.svc.inbox.dismiss(claims.tenant_id, id).await?)
}

fn found(id: Uuid, done: bool) -> Result<StatusCode, AppError> {
    if done {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::NotFound { resource: "Order needing attention", id: id.to_string() })
    }
}

/// A shop connection belongs to the whole company, so it takes a role that
/// ships for the company. A vendor runs one store and has none.
async fn require_shop_permission(
    claims: AuthClaims,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if !claims.has_permission(logisticos_auth::rbac::permissions::SHIPMENT_BULK) {
        return AppError::Forbidden { resource: "shop connections".into() }.into_response();
    }
    next.run(request).await
}

// ── Router assembly ───────────────────────────────────────────────────────────

pub fn router(state: AppState) -> Router {
    let auth_layer = axum::middleware::from_fn_with_state(
        Arc::clone(&state.jwt),
        logisticos_auth::middleware::require_auth,
    );

    // Webhook routes — no JWT, HMAC is the security boundary
    let webhook_routes = Router::new()
        .route("/shopify/:tenant_id/webhook",     post(shopify_webhook))
        .route("/woocommerce/:tenant_id/webhook", post(woocommerce_webhook));

    // Credential management routes — JWT required
    let credential_routes = Router::new()
        .route("/credentials",           post(upsert_credentials).get(list_credentials))
        .route("/credentials/:platform", delete(delete_credentials))
        .route("/credentials/:platform/pickup-address", put(set_pickup_address))
        .route("/orders",             get(open_orders))
        .route("/orders/:id/retry",   post(retry_order))
        .route("/orders/:id/dismiss", post(dismiss_order))
        .route("/catalog/sync",          post(sync_catalog))
        .layer(axum::middleware::from_fn(require_shop_permission))
        .layer(auth_layer);

    Router::new()
        .nest("/v1/connectors", webhook_routes.merge(credential_routes))
        .with_state(state)
}
