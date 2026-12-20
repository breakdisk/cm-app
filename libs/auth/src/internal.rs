//! Shared-secret check for service-to-service (`/internal/`) routes.
//!
//! These routes carry no JWT. The gateway refuses to proxy them, but anything
//! that can open a socket to a service reaches them directly, so each one also
//! requires the secret every service in the stack is configured with.
//!
//! Server side: wrap the routes in [`protect`]. Client side: add
//! `.header(internal::HEADER, internal::secret())` to that one request. Never
//! make it a client default header: several clients also call third parties.

use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    Router,
};
use subtle::ConstantTimeEq;

pub const HEADER: &str = "x-internal-secret";
pub const SECRET_ENV: &str = "LOGISTICOS_INTERNAL_SECRET";
/// `report` logs a request that would be refused and lets it through. It exists
/// for the rollout, to show a caller that was missed before it breaks. Anything
/// else, including unset, enforces.
pub const MODE_ENV: &str = "INTERNAL_AUTH_MODE";

/// The secret to send on an internal call. Empty when unset, which every
/// enforcing service refuses.
pub fn secret() -> String {
    std::env::var(SECRET_ENV).unwrap_or_default()
}

#[derive(Clone)]
pub struct InternalGuard {
    secret: String,
    report_only: bool,
}

impl InternalGuard {
    pub fn new(secret: impl Into<String>, report_only: bool) -> Self {
        Self { secret: secret.into(), report_only }
    }

    pub fn from_env() -> Self {
        let report_only = std::env::var(MODE_ENV).is_ok_and(|m| m.trim().eq_ignore_ascii_case("report"));
        let guard = Self::new(secret(), report_only);
        if guard.secret.is_empty() {
            tracing::warn!("{SECRET_ENV} is not set: no internal caller can be verified");
        }
        if report_only {
            tracing::warn!("{MODE_ENV}=report: unverified internal calls are logged, NOT refused");
        }
        guard
    }

    /// An empty configured secret matches nothing.
    fn accepts(&self, provided: &str) -> bool {
        !self.secret.is_empty() && bool::from(provided.as_bytes().ct_eq(self.secret.as_bytes()))
    }
}

/// Require the shared secret on every route already added to `router`.
pub fn protect<S>(router: Router<S>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    protect_with(router, InternalGuard::from_env())
}

pub fn protect_with<S>(router: Router<S>, guard: InternalGuard) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    // route_layer, not layer: an unknown path stays a 404 and a fallback
    // belonging to the router this is merged into is left alone.
    router.route_layer(axum::middleware::from_fn_with_state(guard, require_internal_secret))
}

async fn require_internal_secret(State(guard): State<InternalGuard>, req: Request, next: Next) -> Response {
    let provided = req.headers().get(HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    if guard.accepts(provided) {
        return next.run(req).await;
    }
    tracing::warn!(
        method = %req.method(),
        path = %req.uri().path(),
        header_present = !provided.is_empty(),
        refused = !guard.report_only,
        "internal route called without a valid internal secret"
    );
    if guard.report_only {
        return next.run(req).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({ "error": { "code": "internal_secret_required" } })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, routing::get};
    use tower::ServiceExt;

    async fn call(guard: InternalGuard, path: &str, header: Option<&str>) -> StatusCode {
        let internal = protect_with(Router::new().route("/v1/internal/x", get(|| async { "ok" })), guard);
        let app: Router = Router::new().route("/health", get(|| async { "ok" })).merge(internal);
        let mut req = axum::http::Request::builder().uri(path);
        if let Some(h) = header {
            req = req.header(HEADER, h);
        }
        app.oneshot(req.body(Body::empty()).expect("request")).await.expect("response").status()
    }

    #[tokio::test]
    async fn only_the_right_secret_is_let_through() {
        let g = || InternalGuard::new("s3cret", false);
        assert_eq!(call(g(), "/v1/internal/x", Some("s3cret")).await, StatusCode::OK);
        assert_eq!(call(g(), "/v1/internal/x", None).await, StatusCode::UNAUTHORIZED);
        assert_eq!(call(g(), "/v1/internal/x", Some("s3creT")).await, StatusCode::UNAUTHORIZED);
        assert_eq!(call(g(), "/v1/internal/x", Some("s3cret-and-more")).await, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn an_unset_secret_refuses_everyone_including_an_empty_header() {
        let g = || InternalGuard::new("", false);
        assert_eq!(call(g(), "/v1/internal/x", None).await, StatusCode::UNAUTHORIZED);
        assert_eq!(call(g(), "/v1/internal/x", Some("")).await, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn report_mode_lets_an_unverified_call_through() {
        assert_eq!(call(InternalGuard::new("s3cret", true), "/v1/internal/x", None).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn routes_outside_the_guard_are_untouched() {
        let g = || InternalGuard::new("s3cret", false);
        assert_eq!(call(g(), "/health", None).await, StatusCode::OK);
        assert_eq!(call(g(), "/v1/internal/unknown", None).await, StatusCode::NOT_FOUND);
    }
}
