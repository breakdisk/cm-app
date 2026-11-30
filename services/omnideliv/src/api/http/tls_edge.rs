//! Mesh-internal endpoints the edge uses to decide which vendor domains may
//! receive a TLS certificate.
//!
//! Never public:
//!
//! 1. The API gateway refuses any path containing `/internal/`.
//! 2. These routes sit behind `require_auth` AND demand the narrow
//!    `omnideliv:tls_domains:read` permission, which only the edge's service
//!    token carries. Same pattern as `catalog:ingest`.
//!
//! The list is verified + `public_enabled` domains only; there is no catch-all
//! and no way to enumerate unverified claims.

use std::sync::Arc;

use axum::{
    extract::{Query, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use logisticos_auth::middleware::AuthClaims;
use serde::{Deserialize, Serialize};

use crate::api::http::AppState;
use crate::application::services::domain_verification::TLS_DOMAINS_PERMISSION;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/omnideliv/internal/tls/domains", get(list_domains))
        .route("/v1/omnideliv/internal/tls/ask", get(ask))
}

#[derive(Debug, Serialize)]
pub struct DomainList {
    pub domains: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct AskQuery {
    pub domain: Option<String>,
}

fn gate(claims: &AuthClaims) -> Result<(), (StatusCode, String)> {
    if claims.has_permission(TLS_DOMAINS_PERMISSION) {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            format!("this token may not read TLS domains (needs {TLS_DOMAINS_PERMISSION})"),
        ))
    }
}

/// `GET /v1/omnideliv/internal/tls/domains` -> `{"domains": ["menu.kanto.ph"]}`
async fn list_domains(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
) -> Result<Json<DomainList>, (StatusCode, String)> {
    gate(&claims)?;
    let domains = st.vendors.list_verified_domains().await.map_err(|e| {
        tracing::error!(err = %e, "verified-domain listing failed");
        (StatusCode::INTERNAL_SERVER_ERROR, "could not list domains".to_string())
    })?;
    Ok(Json(DomainList { domains }))
}

/// `GET /v1/omnideliv/internal/tls/ask?domain=menu.kanto.ph` -> 200 or 404.
async fn ask(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Query(q): Query<AskQuery>,
) -> Result<StatusCode, (StatusCode, String)> {
    gate(&claims)?;
    let domain = q
        .domain
        .map(|d| d.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .ok_or((StatusCode::BAD_REQUEST, "domain is required".to_string()))?;

    let ok = st.vendors.is_verified_domain(&domain).await.map_err(|e| {
        tracing::error!(err = %e, "verified-domain check failed");
        (StatusCode::INTERNAL_SERVER_ERROR, "could not check domain".to_string())
    })?;
    Ok(if ok { StatusCode::OK } else { StatusCode::NOT_FOUND })
}
