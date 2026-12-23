//! A `WebhookCall` URL is typed in by a tenant, so a rule that points anywhere
//! but the public internet is refused when it is saved.

use std::sync::Arc;

use axum::{body::Body, http::Request, middleware::from_fn_with_state};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::permissions};
use logisticos_business_logic::{
    api::http::{router, AppState},
    application::services::RuleRepository,
    infrastructure::db::PgRuleRepository,
};

/// Sends `body` to the rules API. The database is never reached: a bad action
/// is refused first, and nothing listens on the pool's address.
async fn send(method: &str, path: &str, body: Value) -> (u16, String) {
    let jwt = Arc::new(JwtService::new("test-secret-that-is-long-enough", 3600, 86400));
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .unwrap();
    let token = jwt
        .issue_access_token(Claims::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            "demo".into(),
            "business".into(),
            "admin@example.com".into(),
            Vec::new(),
            vec![permissions::TENANT_UPDATE_SELF.to_owned()],
            3600,
        ))
        .unwrap();
    let app = router()
        .layer(from_fn_with_state(jwt.clone(), logisticos_auth::middleware::require_auth))
        .with_state(AppState {
            rule_repo: Arc::new(RuleRepository::new(vec![])),
            pg_repo: Arc::new(PgRuleRepository::new(pool)),
            jwt,
        });
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 65_536).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn rule(url: &str, method: &str) -> Value {
    json!({
        "name": "r",
        "trigger": "DeliveryFailed",
        "actions": [{ "WebhookCall": { "url": url, "method": method } }],
    })
}

const BAD: [(&str, &str); 4] = [
    ("http://127.0.0.1/", "POST"),
    ("http://order-intake:8003/v1/internal/shipments", "POST"),
    ("file:///etc/passwd", "GET"),
    ("https://example.com/", "CONNECT"),
];

fn assert_refused(status: u16, body: &str) {
    assert!((400..500).contains(&status), "{status}: {body}");
    assert!(body.contains("WebhookCall"), "{body}");
}

#[tokio::test]
async fn a_bad_webhook_action_is_refused_at_create() {
    for (url, method) in BAD {
        let (status, body) = send("POST", "/v1/rules", rule(url, method)).await;
        assert_refused(status, &body);
    }
}

#[tokio::test]
async fn a_bad_webhook_action_is_refused_at_update() {
    let path = format!("/v1/rules/{}", Uuid::new_v4());
    for (url, method) in BAD {
        let (status, body) = send("PUT", &path, rule(url, method)).await;
        assert_refused(status, &body);
    }
}

#[tokio::test]
async fn a_bad_webhook_action_is_refused_through_mcp() {
    for (url, method) in BAD {
        let call = json!({
            "method": "tools/call",
            "params": { "name": "create_automation_rule", "arguments": rule(url, method) },
        });
        let (status, body) = send("POST", "/mcp", call).await;
        assert_refused(status, &body);
    }
}

/// A good rule gets as far as the database, which is not there.
#[tokio::test]
async fn a_public_webhook_action_is_accepted() {
    for method in ["GET", "post", "PUT", "PATCH", "DELETE"] {
        let (status, body) = send("POST", "/v1/rules", rule("https://example.com/h", method)).await;
        assert_eq!(status, 500, "{method}: {body}");
    }
}
