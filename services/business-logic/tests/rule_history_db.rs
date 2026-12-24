//! A rule's run history over HTTP and MCP, against a real database, in a scratch
//! database of its own. Skipped locally without DATABASE_URL, fatal in CI.

use std::sync::Arc;

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    Router,
};
use chrono::Utc;
use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::permissions};
use logisticos_business_logic::api::http::{router, AppState};
use logisticos_business_logic::application::services::RuleRepository;
use logisticos_business_logic::domain::entities::rule::failed_delivery_rule;
use logisticos_business_logic::infrastructure::db::PgRuleRepository;
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};
use tower::ServiceExt;
use uuid::Uuid;

const SECRET: &str = "business-logic-test-secret-long-enough-for-hs256";

fn token(tenant: Uuid) -> String {
    let claims = Claims::new(
        Uuid::new_v4(),
        tenant,
        "tenant".into(),
        "business".into(),
        "someone@example.com".into(),
        vec!["admin".into()],
        vec![permissions::TENANT_UPDATE_SELF.into()],
        3600,
    );
    JwtService::new(SECRET, 3600, 86400).issue_access_token(claims).expect("token")
}

async fn send(app: &Router, tenant: Uuid, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {}", token(tenant)))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.expect("body");
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// The companies whose runs `tenant` is shown over HTTP.
async fn over_http(app: &Router, tenant: Uuid, rule: Uuid, query: &str) -> (StatusCode, Vec<String>) {
    let uri = format!("/v1/rules/{rule}/executions{query}");
    let (status, body) = send(app, tenant, "GET", &uri, Value::Null).await;
    (status, companies(&body["data"]))
}

/// The same over the MCP tool.
async fn over_mcp(app: &Router, tenant: Uuid, rule: Uuid) -> (StatusCode, Vec<String>, Value) {
    let call = json!({
        "method": "tools/call",
        "params": { "name": "get_rule_executions", "arguments": { "rule_id": rule } }
    });
    let (status, body) = send(app, tenant, "POST", "/mcp", call).await;
    let rows = body["content"][0]["text"]
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    (status, companies(&rows), body)
}

fn companies(rows: &Value) -> Vec<String> {
    rows.as_array()
        .map(|rows| rows.iter().filter_map(|r| r["tenant_id"].as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

/// The service on a migrated database of its own.
struct Scratch {
    admin: PgPool,
    name:  String,
    pool:  PgPool,
    repo:  Arc<PgRuleRepository>,
    app:   Router,
}

/// `None` when there is no database to test against.
async fn scratch() -> Option<Scratch> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return None;
    };
    let base: PgConnectOptions = url.parse().expect("DATABASE_URL parses");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(base.clone())
        .await
        .expect("connect admin");
    let name = format!("bl_{}", Uuid::new_v4().simple());
    sqlx::query(&format!(r#"CREATE DATABASE "{name}""#))
        .execute(&admin)
        .await
        .expect("create scratch database");
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _meta| Box::pin(async move {
            sqlx::query("SET search_path TO business_logic, public").execute(&mut *conn).await?;
            Ok(())
        }))
        .connect_with(base.database(&name))
        .await
        .expect("connect scratch");
    logisticos_common::migrations::run(&pool, "business_logic", &sqlx::migrate!("./migrations"))
        .await
        .expect("migrate business_logic");

    let repo = Arc::new(PgRuleRepository::new(pool.clone()));
    let app = router()
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(JwtService::new(SECRET, 3600, 86400)),
            logisticos_auth::middleware::require_auth,
        ))
        .with_state(AppState {
            rule_repo: Arc::new(RuleRepository::new(Vec::new())),
            pg_repo:   repo.clone(),
            jwt:       Arc::new(JwtService::new(SECRET, 3600, 86400)),
        });
    Some(Scratch { admin, name, pool, repo, app })
}

impl Scratch {
    async fn drop(self) {
        self.pool.close().await;
        sqlx::query(&format!(r#"DROP DATABASE "{}" WITH (FORCE)"#, self.name))
            .execute(&self.admin)
            .await
            .expect("drop scratch database");
    }
}

#[tokio::test]
async fn a_company_sees_only_its_own_runs() {
    let Some(db) = scratch().await else { return };
    let (repo, app) = (&db.repo, &db.app);
    let (ours, theirs) = (Uuid::new_v4(), Uuid::new_v4());
    let own_rule = failed_delivery_rule(ours);
    let mut platform_rule = failed_delivery_rule(Uuid::nil());
    platform_rule.name = "platform".into();
    for rule in [&own_rule, &platform_rule] {
        repo.create(rule).await.expect("create rule");
    }
    for (rule, tenant) in [(own_rule.id, ours), (platform_rule.id, ours), (platform_rule.id, theirs)] {
        repo.log_execution(rule, tenant, "topic", None, true, &[], "success", None, Utc::now())
            .await
            .expect("log run");
    }

    // A platform rule: each company is shown its own run, with and without a cursor.
    for tenant in [ours, theirs] {
        for query in ["", "?cursor=2999-01-01T00:00:00Z"] {
            let (status, seen) = over_http(app, tenant, platform_rule.id, query).await;
            assert_eq!((status, seen), (StatusCode::OK, vec![tenant.to_string()]), "{query}");
        }
        let (status, seen, _) = over_mcp(app, tenant, platform_rule.id).await;
        assert_eq!((status, seen), (StatusCode::OK, vec![tenant.to_string()]));
    }

    // A company's own rule.
    let (status, seen) = over_http(app, ours, own_rule.id, "").await;
    assert_eq!((status, seen), (StatusCode::OK, vec![ours.to_string()]));
    let (status, seen, _) = over_mcp(app, ours, own_rule.id).await;
    assert_eq!((status, seen), (StatusCode::OK, vec![ours.to_string()]));

    let (status, _) = over_http(app, theirs, own_rule.id, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = over_mcp(app, theirs, own_rule.id).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], format!("rule {} not found", own_rule.id));

    db.drop().await;
}

#[tokio::test]
async fn a_rule_that_has_run_can_be_deleted_and_its_runs_stay() {
    let Some(db) = scratch().await else { return };
    let company = Uuid::new_v4();
    let rule = failed_delivery_rule(company);
    db.repo.create(&rule).await.expect("create rule");
    db.repo
        .log_execution(rule.id, company, "topic", None, true, &[], "success", None, Utc::now())
        .await
        .expect("log run");

    let uri = format!("/v1/rules/{}", rule.id);
    let (status, _) = send(&db.app, company, "DELETE", &uri, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = send(&db.app, company, "GET", &uri, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let runs = db.repo.list_executions(rule.id, company, 10, None).await.expect("runs");
    assert_eq!(runs.len(), 1, "the run is still on record, under the rule's id");

    db.drop().await;
}
