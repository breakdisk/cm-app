//! Axum middleware: validates Bearer JWT, injects Claims into request extensions.
//! Every service that needs auth mounts this layer on its router.

use axum::{
    extract::Request,
    http::{header::AUTHORIZATION, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use std::sync::Arc;
use crate::{claims::Claims, jwt::JwtService};

/// State injected into the middleware — holds the shared JwtService.
pub type AuthState = Arc<JwtService>;

/// Axum middleware that validates the Bearer token and adds Claims to extensions.
///
/// Usage — `ignore`, not `rust`: `Router`, the handler and the state are all
/// caller-supplied, so as a compiled doctest this could only ever fail, which
/// is what it was doing.
///
/// Note where `.layer` sits. It wraps everything chained before it, so
/// `/health` must be merged **after** this line or the probe gets a 401 — see
/// `scripts/check-health-endpoints.sh`, which exists because nine services had
/// it the other way round.
///
/// ```ignore
/// let app = Router::new()
///     .route("/shipments", get(list_shipments))
///     .layer(axum::middleware::from_fn_with_state(auth_state, require_auth))
///     .merge(observability_router());
/// ```
pub async fn require_auth(
    axum::extract::State(jwt): axum::extract::State<AuthState>,
    mut req: Request,
    next: Next,
) -> Response {
    match authenticate(&jwt, req.headers()) {
        Ok(claims) if claims.platform => rejection(
            StatusCode::FORBIDDEN,
            "PLATFORM_SESSION",
            "A platform session cannot be used here",
        ),
        Ok(claims) => {
            req.extensions_mut().insert(claims);
            next.run(req).await
        }
        Err(response) => response,
    }
}

/// The counterpart of [`require_auth`] for platform routes: admits platform
/// staff tokens only.
pub async fn require_platform_auth(
    axum::extract::State(jwt): axum::extract::State<AuthState>,
    mut req: Request,
    next: Next,
) -> Response {
    match authenticate(&jwt, req.headers()) {
        Ok(claims) if !claims.platform => rejection(
            StatusCode::FORBIDDEN,
            "COMPANY_SESSION",
            "A company session cannot be used here",
        ),
        Ok(claims) => {
            req.extensions_mut().insert(claims);
            next.run(req).await
        }
        Err(response) => response,
    }
}

// The `Err` is the finished response, returned once per refused request.
#[allow(clippy::result_large_err)]
fn authenticate(jwt: &JwtService, headers: &axum::http::HeaderMap) -> Result<Claims, Response> {
    let token = extract_bearer_token(headers).ok_or_else(|| {
        rejection(StatusCode::UNAUTHORIZED, "MISSING_TOKEN", "Authorization header required")
    })?;

    jwt.validate_any_access_token(token)
        .map(|data| data.claims)
        .map_err(|e| {
            let (code, msg) = match e {
                crate::error::AuthError::TokenExpired => ("TOKEN_EXPIRED", "Token has expired"),
                _ => ("TOKEN_INVALID", "Token is invalid"),
            };
            rejection(StatusCode::UNAUTHORIZED, code, msg)
        })
}

fn rejection(status: StatusCode, code: &'static str, msg: &'static str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": msg } }))).into_response()
}

/// Extractor: pulls validated Claims from request extensions.
/// Panics if `require_auth` middleware was not applied — this is intentional
/// (it means the route was misconfigured).
pub struct AuthClaims(pub Claims);

impl AuthClaims {
    /// Returns `Ok(())` if the token carries the given permission, otherwise
    /// `Err(AppError::Forbidden)`. Designed for use with the `?` operator inside handlers.
    pub fn require_permission(
        &self,
        permission: &'static str,
    ) -> Result<(), logisticos_errors::AppError> {
        if self.0.has_permission(permission) {
            Ok(())
        } else {
            Err(logisticos_errors::AppError::Forbidden { resource: permission.to_owned() })
        }
    }

    /// Returns `Ok(())` if the token carries **at least one** of the given
    /// permissions. Used where a broad permission and a narrower self-scoped
    /// variant both open the same route (e.g. `carriers:manage` vs
    /// `carriers:manage-own`) — the handler is then responsible for applying
    /// the narrower scope's row-level restriction.
    ///
    /// The 403 names the first (broadest) permission so the error stays stable
    /// for callers that were only ever going to hold that one.
    pub fn require_any_permission(
        &self,
        permissions: &[&'static str],
    ) -> Result<(), logisticos_errors::AppError> {
        if permissions.iter().any(|p| self.0.has_permission(p)) {
            Ok(())
        } else {
            Err(logisticos_errors::AppError::Forbidden {
                resource: permissions.first().copied().unwrap_or("").to_owned(),
            })
        }
    }
}

impl std::ops::Deref for AuthClaims {
    type Target = Claims;
    fn deref(&self) -> &Claims { &self.0 }
}

#[axum::async_trait]
impl<S: Send + Sync> axum::extract::FromRequestParts<S> for AuthClaims {
    type Rejection = (StatusCode, Json<serde_json::Value>);

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Claims>()
            .cloned()
            .map(AuthClaims)
            .ok_or_else(|| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": { "code": "AUTH_NOT_CONFIGURED", "message": "Auth middleware not mounted" } })),
                )
            })
    }
}

fn extract_bearer_token(headers: &axum::http::HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    value.strip_prefix("Bearer ")
}

/// CSRF guard header: every browser/mobile caller must stamp one of these
/// values. Server-to-server callers inside the mesh use `service`.
pub const CLIENT_HEADER: &str = "x-logisticos-client";
pub const CLIENT_WEB: &str = "web";
pub const CLIENT_MOBILE: &str = "mobile";
pub const CLIENT_SERVICE: &str = "service";

/// CSRF defense middleware: rejects requests missing a valid
/// `X-LogisticOS-Client` header. Cookie-bearing auth (portals) relies on this
/// SameOrigin-esque custom-header trick to block cross-site form posts —
/// attackers can't set custom headers on cross-origin `fetch`/form submissions
/// without a preflight that the browser will refuse unless our CORS policy
/// allows it (which it does not for third-party origins).
///
/// Fail-closed: any unrecognized value yields 403. Mount on any router that
/// accepts mutating traffic authenticated by cookies.
pub async fn require_client_header(req: Request, next: Next) -> Response {
    let Some(value) = req
        .headers()
        .get(CLIENT_HEADER)
        .and_then(|v| v.to_str().ok())
    else {
        return client_header_rejection("CLIENT_HEADER_MISSING", "X-LogisticOS-Client header required");
    };

    if !matches!(value, CLIENT_WEB | CLIENT_MOBILE | CLIENT_SERVICE) {
        return client_header_rejection("CLIENT_HEADER_INVALID", "Unrecognized X-LogisticOS-Client value");
    }

    next.run(req).await
}

fn client_header_rejection(code: &'static str, msg: &'static str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": { "code": code, "message": msg } })),
    )
        .into_response()
}

/// Guard macro: check permission inside a handler, return 403 if missing.
/// Usage: `require_permission!(claims, SHIPMENT_CREATE);`
#[macro_export]
macro_rules! require_permission {
    ($claims:expr, $permission:expr) => {
        if !$claims.has_permission($permission) {
            return Err(logisticos_errors::AppError::Forbidden {
                resource: $permission.to_owned(),
            });
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, middleware::from_fn_with_state, routing::get, Router};
    use tower::ServiceExt;
    use uuid::Uuid;

    fn jwt() -> AuthState {
        Arc::new(JwtService::new("test-secret", 600, 600))
    }

    fn company_token(permissions: &[&str]) -> String {
        let claims = Claims::new(
            Uuid::new_v4(), Uuid::new_v4(), "demo".into(), "growth".into(), "a@example.test".into(),
            vec!["admin".into()], permissions.iter().map(|p| (*p).to_owned()).collect(), 600,
        );
        jwt().issue_access_token(claims).unwrap()
    }

    fn platform_token() -> String {
        let claims = Claims::for_platform(Uuid::new_v4(), "s@example.test".into(), "owner", 600);
        jwt().issue_access_token(claims).unwrap()
    }

    fn company_app() -> Router {
        Router::new()
            .route("/", get(|claims: AuthClaims| async move { claims.sub.clone() }))
            .layer(from_fn_with_state(jwt(), require_auth))
    }

    fn platform_app() -> Router {
        Router::new()
            .route("/", get(|claims: AuthClaims| async move { claims.sub.clone() }))
            .layer(from_fn_with_state(jwt(), require_platform_auth))
    }

    /// Status and the error code, if the body carries one.
    async fn call(app: Router, token: Option<&str>) -> (StatusCode, Option<String>) {
        let mut req = Request::builder().uri("/");
        if let Some(t) = token {
            req = req.header(AUTHORIZATION, format!("Bearer {t}"));
        }
        let res = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        let status = res.status();
        let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let code = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"]["code"].as_str().map(str::to_owned));
        (status, code)
    }

    fn refused(status: StatusCode, code: &str) -> (StatusCode, Option<String>) {
        (status, Some(code.to_owned()))
    }

    #[tokio::test]
    async fn require_auth_refuses_a_platform_token() {
        let got = call(company_app(), Some(&platform_token())).await;
        assert_eq!(got, refused(StatusCode::FORBIDDEN, "PLATFORM_SESSION"));
    }

    #[tokio::test]
    async fn require_platform_auth_refuses_a_company_token() {
        for permissions in [&["shipments:read"][..], &["*"][..]] {
            let got = call(platform_app(), Some(&company_token(permissions))).await;
            assert_eq!(got, refused(StatusCode::FORBIDDEN, "COMPANY_SESSION"));
        }
    }

    #[tokio::test]
    async fn each_middleware_admits_its_own_kind() {
        assert_eq!(call(company_app(), Some(&company_token(&[]))).await.0, StatusCode::OK);
        assert_eq!(call(platform_app(), Some(&platform_token())).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn require_platform_auth_refuses_a_missing_or_bad_token() {
        assert_eq!(call(platform_app(), None).await, refused(StatusCode::UNAUTHORIZED, "MISSING_TOKEN"));
        assert_eq!(call(platform_app(), Some("nonsense")).await, refused(StatusCode::UNAUTHORIZED, "TOKEN_INVALID"));
    }

    #[tokio::test]
    async fn require_platform_auth_refuses_limited_tokens() {
        let table = Claims::for_table_session(Uuid::new_v4(), Uuid::new_v4(), "demo".into(), "growth".into(), 600);
        let onboarding = Claims::new(
            Uuid::new_v4(), Uuid::new_v4(), "draft".into(), "starter".into(), "a@example.test".into(),
            vec!["merchant".into()], vec!["tenants:update-self".into()], 600,
        )
        .with_onboarding(true);
        for claims in [table, onboarding] {
            let token = jwt().issue_access_token(claims).unwrap();
            let got = call(platform_app(), Some(&token)).await;
            assert_eq!(got, refused(StatusCode::FORBIDDEN, "COMPANY_SESSION"));
        }
    }

    #[tokio::test]
    async fn require_auth_refuses_a_missing_or_bad_token() {
        assert_eq!(call(company_app(), None).await, refused(StatusCode::UNAUTHORIZED, "MISSING_TOKEN"));
        assert_eq!(call(company_app(), Some("nonsense")).await, refused(StatusCode::UNAUTHORIZED, "TOKEN_INVALID"));
    }
}
