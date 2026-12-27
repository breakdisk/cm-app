//! `POST /v1/internal/notifications/send`, the route an automation rule sends
//! through. Needs Postgres: skipped locally without DATABASE_URL, fatal in CI.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::{json, Value};
use uuid::Uuid;

use logisticos_engagement::api::http::{internal_router, AppState};
use logisticos_engagement::application::services::notification_service::NotificationService;
use logisticos_engagement::infrastructure::channels::ChannelAdapter;
use logisticos_engagement::infrastructure::job_participants::JobParticipants;
use logisticos_engagement::infrastructure::masked_calls::MaskedCalls;

const SECRET: &str = "test-internal-secret";
const PATH: &str = "/v1/internal/notifications/send";

/// Records what it was asked to send; fails while `down` is set.
#[derive(Default)]
struct Outbox {
    sent: Mutex<Vec<(String, String)>>,
    down: Mutex<bool>,
}

#[async_trait]
impl ChannelAdapter for Outbox {
    async fn send(&self, to: &str, body: &str, _: Option<&str>, _: Option<&Value>) -> Result<String, String> {
        // Long enough for a concurrent repeat to arrive while this one is out.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if *self.down.lock().expect("lock") {
            return Err("provider down".into());
        }
        self.sent.lock().expect("lock").push((to.into(), body.into()));
        Ok("provider-id".into())
    }
}

/// The base URL of the internal routes, served on a free port.
async fn app() -> Option<(String, Arc<Outbox>, sqlx::PgPool)> {
    app_with(SECRET).await
}

/// The same, with the server's secret set to `secret` ("" for none). The
/// service is in report mode throughout, as it is deployed.
async fn app_with(secret: &str) -> Option<(String, Arc<Outbox>, sqlx::PgPool)> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO engagement, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(&url).await.expect("connect");
    static MIGRATED: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    {
        let _one = MIGRATED.lock().await;
        // As in repeats.rs.
        let built_elsewhere: bool = sqlx::query_scalar(
            "SELECT to_regclass('engagement.notifications') IS NOT NULL
                AND to_regclass('engagement._sqlx_migrations') IS NULL",
        )
        .fetch_one(&pool).await.expect("inspect schema");
        if !built_elsewhere {
            logisticos_common::migrations::run(&pool, "engagement", &sqlx::migrate!("./migrations"))
                .await.expect("migrate");
        }
    }

    // The router reads both as it is built, so build one at a time.
    static ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _env = ENV.lock().await;
    std::env::set_var(logisticos_auth::internal::MODE_ENV, "report");
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, secret);
    let outbox = Arc::new(Outbox::default());
    let adapter: Arc<dyn ChannelAdapter> = outbox.clone();
    let svc = Arc::new(NotificationService::new(
        adapter.clone(), adapter.clone(), adapter.clone(), adapter.clone(), adapter,
    ));
    let router = internal_router(AppState {
        notification_svc: svc,
        db: pool.clone(),
        job_participants: Arc::new(JobParticipants::new(String::new(), String::new())),
        masked_calls: Arc::new(MaskedCalls::from_env()),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, router).await });
    Some((url, outbox, pool))
}

/// What business-logic sends for a failed delivery.
fn request(id: Uuid, tenant: Uuid) -> Value {
    json!({
        "id": id,
        "tenant_id": tenant,
        "customer_id": Uuid::new_v4(),
        "channel": "whatsapp",
        "template_id": "delivery_failed_reschedule",
        "recipient": "+639170000000",
        "variables": { "tracking_number": "AWB-1", "reason": "nobody home", "attempt": 2 },
    })
}

async fn post(app: &str, secret: Option<&str>, body: &Value) -> (StatusCode, Value) {
    let mut req = reqwest::Client::new().post(format!("{app}{PATH}")).json(body);
    if let Some(s) = secret {
        req = req.header(logisticos_auth::internal::HEADER, s);
    }
    let res = req.send().await.expect("response");
    let status = StatusCode::from_u16(res.status().as_u16()).expect("status");
    (status, res.json().await.unwrap_or(Value::Null))
}

fn sent(outbox: &Outbox) -> Vec<(String, String)> {
    outbox.sent.lock().expect("lock").clone()
}

#[tokio::test]
async fn the_rules_template_is_rendered_and_sent_and_recorded_for_its_tenant() {
    let Some((app, outbox, pool)) = app().await else { return };
    let (id, tenant) = (Uuid::new_v4(), Uuid::new_v4());

    let (status, body) = post(&app, Some(SECRET), &request(id, tenant)).await;

    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let sent = sent(&outbox);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "+639170000000");
    for part in ["Customer", "AWB-1", "nobody home", "/AWB-1"] {
        assert!(sent[0].1.contains(part), "{part} missing from {}", sent[0].1);
    }
    let row: (Uuid, String) = sqlx::query_as("SELECT tenant_id, status FROM notifications WHERE id = $1")
        .bind(id).fetch_one(&pool).await.expect("row");
    assert_eq!(row, (tenant, "sent".into()));
}

#[tokio::test]
async fn without_the_right_secret_nothing_is_sent_even_in_report_mode() {
    let Some((app, outbox, _)) = app().await else { return };
    for secret in [None, Some(""), Some("wrong")] {
        let (status, _) = post(&app, secret, &request(Uuid::new_v4(), Uuid::new_v4())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{secret:?}");
    }
    assert!(sent(&outbox).is_empty());
}

#[tokio::test]
async fn a_server_with_no_secret_configured_sends_nothing() {
    let Some((app, outbox, _)) = app_with("").await else { return };
    for secret in [None, Some(""), Some(SECRET)] {
        let (status, _) = post(&app, secret, &request(Uuid::new_v4(), Uuid::new_v4())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{secret:?}");
    }
    assert!(sent(&outbox).is_empty());
}

#[tokio::test]
async fn a_repeat_is_sent_once_even_while_the_first_is_still_going_out() {
    let Some((app, outbox, _)) = app().await else { return };
    let body = request(Uuid::new_v4(), Uuid::new_v4());

    let (a, b) = tokio::join!(post(&app, Some(SECRET), &body), post(&app, Some(SECRET), &body));
    let c = post(&app, Some(SECRET), &body).await;

    assert_eq!([a.0, b.0, c.0], [StatusCode::ACCEPTED; 3]);
    assert_eq!(sent(&outbox).len(), 1);
}

#[tokio::test]
async fn a_send_that_failed_says_so_and_may_be_tried_again() {
    let Some((app, outbox, _)) = app().await else { return };
    let body = request(Uuid::new_v4(), Uuid::new_v4());
    *outbox.down.lock().expect("lock") = true;
    let (status, _) = post(&app, Some(SECRET), &body).await;
    assert!(status.is_server_error(), "{status}");

    *outbox.down.lock().expect("lock") = false;
    let (status, _) = post(&app, Some(SECRET), &body).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(sent(&outbox).len(), 1);
}

#[tokio::test]
async fn another_tenants_template_is_not_used() {
    let Some((app, outbox, pool)) = app().await else { return };
    let owner = Uuid::new_v4();
    let slug = format!("private_{}", owner.simple());
    sqlx::query(
        "INSERT INTO notification_templates (tenant_id, template_id, channel, body, purpose)
         VALUES ($1, $2, 'whatsapp', 'theirs', 'order')",
    )
    .bind(owner).bind(&slug).execute(&pool).await.expect("template");
    let mut body = request(Uuid::new_v4(), Uuid::new_v4());
    body["template_id"] = slug.clone().into();

    let (status, _) = post(&app, Some(SECRET), &body).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(sent(&outbox).is_empty());

    body["tenant_id"] = owner.to_string().into();
    let (status, _) = post(&app, Some(SECRET), &body).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(sent(&outbox)[0].1, "theirs");
}
