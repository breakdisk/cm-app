//! A rule reads customers and acts on shipments for the whole tenant, so only a
//! tenant's administrators may create or change one.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::default_permissions_for_role};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use super::{router, AppState};
use crate::application::services::RuleRepository;
use crate::infrastructure::db::PgRuleRepository;

const SECRET: &str = "business-logic-test-secret-long-enough-for-hs256";

/// The API with a database nothing listens on: a request that gets past the
/// permission check fails there, and one refused never reaches it.
fn app() -> Router {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(100))
        .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
        .expect("lazy pool");
    let jwt = Arc::new(JwtService::new(SECRET, 3600, 86400));
    router()
        .layer(axum::middleware::from_fn_with_state(Arc::clone(&jwt), logisticos_auth::middleware::require_auth))
        .with_state(AppState {
            rule_repo: Arc::new(RuleRepository::new(Vec::new())),
            pg_repo:   Arc::new(PgRuleRepository::new(pool)),
            jwt,
        })
}

fn token(role: &str) -> String {
    issue(role, false)
}

fn issue(role: &str, onboarding: bool) -> String {
    let permissions = default_permissions_for_role(role).into_iter().map(str::to_owned).collect();
    let claims = Claims::new(
        Uuid::new_v4(),
        Uuid::new_v4(),
        "tenant".into(),
        "business".into(),
        "someone@example.com".into(),
        vec![role.into()],
        permissions,
        3600,
    )
    .with_onboarding(onboarding);
    JwtService::new(SECRET, 3600, 86400).issue_access_token(claims).expect("token")
}

/// Every request that creates, changes or removes a rule.
fn changes() -> Vec<(&'static str, String, Value)> {
    let id = Uuid::new_v4();
    let rule = json!({
        "name": "r",
        "trigger": "DeliveryFailed",
        "actions": [{ "UpdateShipmentStatus": { "status": "cancelled" } }]
    });
    let tool = |name: &str, arguments: Value| {
        json!({ "method": "tools/call", "params": { "name": name, "arguments": arguments } })
    };
    vec![
        ("POST",   "/v1/rules".into(),                 rule.clone()),
        ("PUT",    format!("/v1/rules/{id}"),          rule.clone()),
        ("DELETE", format!("/v1/rules/{id}"),          Value::Null),
        ("PATCH",  format!("/v1/rules/{id}/toggle"),   json!({ "is_active": true })),
        ("POST",   "/v1/rules/reload".into(),          Value::Null),
        ("POST",   "/mcp".into(),                      tool("create_automation_rule", rule)),
        ("POST",   "/mcp".into(),                      tool("toggle_automation_rule", json!({ "rule_id": id, "is_active": true }))),
    ]
}

async fn status(role: &str, method: &str, uri: &str, body: &Value) -> StatusCode {
    status_with(&token(role), method, uri, body).await
}

async fn status_with(token: &str, method: &str, uri: &str, body: &Value) -> StatusCode {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    app().oneshot(request).await.expect("response").status()
}

#[tokio::test]
async fn other_roles_cannot_change_rules() {
    for role in ["customer", "driver", "merchant", "dispatcher", "readonly", "partner"] {
        for (method, uri, body) in changes() {
            assert_eq!(status(role, method, &uri, &body).await, StatusCode::FORBIDDEN, "{role} {method} {uri}");
        }
    }
}

#[tokio::test]
async fn tenant_administrators_still_can() {
    for role in ["admin", "tenant_admin"] {
        for (method, uri, body) in changes() {
            assert_ne!(status(role, method, &uri, &body).await, StatusCode::FORBIDDEN, "{role} {method} {uri}");
        }
    }
}

/// Someone still signing up holds the permission for their draft tenant's own
/// profile, and nothing more.
#[tokio::test]
async fn an_account_still_signing_up_cannot_change_rules() {
    let token = issue("tenant_admin", true);
    for (method, uri, body) in changes() {
        assert_eq!(status_with(&token, method, &uri, &body).await, StatusCode::FORBIDDEN, "{method} {uri}");
    }
}
