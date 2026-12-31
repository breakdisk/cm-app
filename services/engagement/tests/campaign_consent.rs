//! Marketing goes only to a customer with a stored yes: campaigns, the two
//! single-send routes, and the purpose a template is filed under.
//!
//! Tests that read or write rows need Postgres: skipped locally without
//! DATABASE_URL, fatal in CI. The ones over a store that fails do not.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService};
use logisticos_engagement::api::http::{internal_router, router, AppState};
use logisticos_engagement::application::services::event_consumer::{
    handle_campaign_triggered, notify_for_event, EngagementPublisher,
};
use logisticos_engagement::application::services::notification_service::NotificationService;
use logisticos_engagement::infrastructure::cache::Suppression;
use logisticos_engagement::infrastructure::channels::ChannelAdapter;
use logisticos_engagement::infrastructure::db::consent::{ConsentDb, NewConsent, Source};
use logisticos_engagement::infrastructure::db::NotificationDb;
use logisticos_engagement::infrastructure::job_participants::JobParticipants;
use logisticos_engagement::infrastructure::masked_calls::MaskedCalls;

const JWT_SECRET: &str = "test-jwt-secret";
const INTERNAL_SECRET: &str = "test-internal-secret";

/// Records what it was asked to send.
#[derive(Default)]
struct Outbox(Mutex<Vec<(String, String)>>);

#[async_trait]
impl ChannelAdapter for Outbox {
    async fn send(&self, to: &str, body: &str, _: Option<&str>, _: Option<&Value>) -> Result<String, String> {
        self.0.lock().expect("lock").push((to.into(), body.into()));
        Ok("provider-id".into())
    }
}

#[derive(Default)]
struct Published(Mutex<Vec<Value>>);

#[async_trait]
impl EngagementPublisher for Published {
    async fn publish(&self, _: &str, _: &str, payload: &[u8]) -> anyhow::Result<()> {
        self.0.lock().expect("lock").push(serde_json::from_slice(payload)?);
        Ok(())
    }
}

/// The customers with an open support ticket.
#[derive(Default)]
struct Tickets(Vec<Uuid>);

#[async_trait]
impl Suppression for Tickets {
    async fn is_suppressed(&self, customer_id: Uuid) -> bool {
        self.0.contains(&customer_id)
    }
}

async fn database() -> Option<PgPool> {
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
    Some(pool)
}

/// A pool nothing answers on: a store that fails.
fn unreachable() -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
        .expect("lazy pool")
}

fn service(outbox: &Arc<Outbox>) -> NotificationService {
    let adapter: Arc<dyn ChannelAdapter> = outbox.clone();
    NotificationService::new(
        adapter.clone(), adapter.clone(), adapter.clone(), adapter.clone(), adapter,
    )
}

/// A phone no other test uses: STOP reaches across companies.
fn phone() -> String {
    format!("+63{:010}", Uuid::new_v4().as_u128() % 10_000_000_000)
}

fn email() -> String {
    format!("{}@example.com", Uuid::new_v4().simple())
}

async fn answer(db: &ConsentDb, tenant: Uuid, phone: Option<&str>, email: Option<&str>, granted: bool) {
    db.record(NewConsent {
        tenant_id: tenant,
        account_id: None,
        phone: phone.map(Into::into),
        email: email.map(Into::into),
        granted,
        source: Source::App,
        wording: None,
        actor_id: None,
        ip_address: None,
        profile_phone: None,
    })
    .await
    .expect("record");
}

fn recipient(phone: Option<&str>, email: Option<&str>) -> Value {
    json!({ "customer_id": Uuid::new_v4(), "phone": phone, "email": email, "name": "Ana" })
}

fn campaign(tenant: Uuid, channel: &str, recipients: &[Value]) -> Value {
    json!({
        "campaign_id": Uuid::new_v4(),
        "tenant_id": tenant,
        "name": "Sale",
        "channel": channel,
        "variables": { "body": "Hi {{customer_name}}, 10% off" },
        "recipients": recipients,
    })
}

/// What one campaign did: what went out, and what was reported afterwards.
struct Ran {
    sent: Vec<String>,
    completed: Value,
}

async fn run(event: &Value, pool: PgPool, consents: PgPool, tickets: Tickets) -> Ran {
    let outbox = Arc::new(Outbox::default());
    let published = Published::default();
    handle_campaign_triggered(
        event,
        &NotificationDb::new(pool),
        &ConsentDb::new(consents),
        &service(&outbox),
        &tickets,
        &published,
    )
    .await;
    let sent = outbox.0.lock().expect("lock").iter().map(|(to, _)| to.clone()).collect();
    let completed = published.0.lock().expect("lock").pop().expect("CAMPAIGN_COMPLETED");
    Ran { sent, completed }
}

fn counts(completed: &Value) -> (u64, u64) {
    (
        completed["total_sent"].as_u64().expect("total_sent"),
        completed["total_skipped"].as_u64().expect("total_skipped"),
    )
}

async fn send_rows(pool: &PgPool, event: &Value) -> Vec<(Option<String>, Option<String>)> {
    let id: Uuid = event["campaign_id"].as_str().expect("id").parse().expect("uuid");
    sqlx::query_as("SELECT inbox_address, inbox_title FROM engagement.campaign_sends WHERE campaign_id = $1")
        .bind(id)
        .fetch_all(pool)
        .await
        .expect("rows")
}

// ── Campaigns ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_lookup_that_fails_sends_nothing() {
    let event = campaign(Uuid::new_v4(), "sms", &[
        json!({ "phone": phone() }),
        json!({ "phone": phone() }),
    ]);

    let ran = run(&event, unreachable(), unreachable(), Tickets::default()).await;

    assert!(ran.sent.is_empty());
    assert_eq!(counts(&ran.completed), (0, 2));
}

#[tokio::test]
async fn a_social_channel_has_no_address_to_say_yes_for() {
    let event = campaign(Uuid::new_v4(), "telegram", &[
        json!({ "platform_id": "639170000000", "phone": phone() }),
    ]);

    let ran = run(&event, unreachable(), unreachable(), Tickets::default()).await;

    assert!(ran.sent.is_empty());
    assert_eq!(counts(&ran.completed), (0, 1));
}

#[tokio::test]
async fn a_push_recipient_known_only_by_id_is_skipped() {
    let event = campaign(Uuid::new_v4(), "push", &[json!({ "customer_id": Uuid::new_v4() })]);

    let ran = run(&event, unreachable(), unreachable(), Tickets::default()).await;

    assert!(ran.sent.is_empty());
    assert_eq!(counts(&ran.completed), (0, 1));
}

#[tokio::test]
async fn an_open_ticket_is_not_counted_as_a_missing_yes() {
    let held = Uuid::new_v4();
    let event = campaign(Uuid::new_v4(), "sms", &[json!({ "customer_id": held, "phone": phone() })]);

    let ran = run(&event, unreachable(), unreachable(), Tickets(vec![held])).await;

    assert!(ran.sent.is_empty());
    assert_eq!(counts(&ran.completed), (0, 0));
}

#[tokio::test]
async fn only_a_yes_is_sent_to_and_the_others_find_nothing() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let (tenant, yes, no, silent) = (Uuid::new_v4(), phone(), phone(), phone());
    answer(&db, tenant, Some(&yes), None, true).await;
    answer(&db, tenant, Some(&no), None, false).await;
    // A yes to another company.
    answer(&db, Uuid::new_v4(), Some(&silent), None, true).await;
    let event = campaign(tenant, "sms", &[
        recipient(Some(&yes), None),
        recipient(Some(&no), None),
        recipient(Some(&silent), None),
    ]);

    let ran = run(&event, pool.clone(), pool.clone(), Tickets::default()).await;

    assert_eq!(ran.sent, std::slice::from_ref(&yes));
    assert_eq!(counts(&ran.completed), (1, 2));
    assert_eq!(
        send_rows(&pool, &event).await,
        [(Some(yes.trim_start_matches('+').to_owned()), Some("Sale".to_owned()))],
    );
    let id: Uuid = event["campaign_id"].as_str().expect("id").parse().expect("uuid");
    let read = NotificationDb::new(pool).find_campaign_by_id(id, tenant).await.expect("read").expect("campaign");
    assert_eq!((&read["total_sent"], &read["total_skipped"]), (&json!(1), &json!(2)));
}

#[tokio::test]
async fn a_campaign_does_not_log_who_it_went_to() {
    let Some(pool) = database().await else { return };
    support::capture_logs();
    let (tenant, mail) = (Uuid::new_v4(), email());
    answer(&ConsentDb::new(pool.clone()), tenant, None, Some(&mail), true).await;
    let event = campaign(tenant, "email", &[recipient(None, Some(&mail))]);

    let ran = run(&event, pool.clone(), pool, Tickets::default()).await;

    assert_eq!(ran.sent, std::slice::from_ref(&mail));
    assert!(support::logs().contains("Campaign send dispatched"));
    assert_eq!(support::lines_with(&mail), Vec::<String>::new());
}

#[tokio::test]
async fn a_stop_between_two_campaigns_holds_back_the_second() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let (tenant, number) = (Uuid::new_v4(), phone());
    answer(&db, tenant, Some(&number), None, true).await;
    let first = campaign(tenant, "whatsapp", &[recipient(Some(&number), None)]);
    assert_eq!(counts(&run(&first, pool.clone(), pool.clone(), Tickets::default()).await.completed), (1, 0));

    db.stop_everywhere(&number).await.expect("stop");
    let second = campaign(tenant, "whatsapp", &[recipient(Some(&number), None)]);
    let ran = run(&second, pool.clone(), pool.clone(), Tickets::default()).await;

    // Everybody skipped: the campaign still completes.
    assert!(ran.sent.is_empty());
    assert_eq!(counts(&ran.completed), (0, 1));
    assert!(send_rows(&pool, &second).await.is_empty());
    let id: Uuid = second["campaign_id"].as_str().expect("id").parse().expect("uuid");
    let status: String = sqlx::query_scalar("SELECT status FROM engagement.campaigns WHERE id = $1")
        .bind(id).fetch_one(&pool).await.expect("status");
    assert_eq!(status, "completed");
}

#[tokio::test]
async fn a_push_goes_only_to_the_address_that_said_yes() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let (tenant, number, mail) = (Uuid::new_v4(), phone(), email());
    answer(&db, tenant, None, Some(&mail), true).await;
    let event = campaign(tenant, "push", &[recipient(Some(&number), Some(&mail))]);

    let ran = run(&event, pool.clone(), pool.clone(), Tickets::default()).await;

    assert_eq!(counts(&ran.completed), (1, 0));
    assert_eq!(ran.sent, [format!("contact:{tenant}::{mail}")]);
    assert_eq!(send_rows(&pool, &event).await, [(Some(mail), Some("Sale".to_owned()))]);
}

#[tokio::test]
async fn a_no_under_either_address_holds_back_both() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let (tenant, number, mail) = (Uuid::new_v4(), phone(), email());
    answer(&db, tenant, Some(&number), Some(&mail), true).await;
    // As when staff stop the phone alone.
    answer(&db, tenant, Some(&number), None, false).await;
    let to_the_email = campaign(tenant, "email", &[recipient(Some(&number), Some(&mail))]);
    assert_eq!(counts(&run(&to_the_email, pool.clone(), pool.clone(), Tickets::default()).await.completed), (0, 1));

    // A yes under the email alone is not one for the phone.
    answer(&db, tenant, None, Some(&mail), true).await;
    let to_the_phone = campaign(tenant, "sms", &[recipient(Some(&number), Some(&mail))]);
    assert_eq!(counts(&run(&to_the_phone, pool.clone(), pool, Tickets::default()).await.completed), (0, 1));
}

#[tokio::test]
async fn an_order_message_still_reaches_a_customer_who_said_no() {
    let Some(pool) = database().await else { return };
    let (tenant, number) = (Uuid::new_v4(), phone());
    answer(&ConsentDb::new(pool.clone()), tenant, Some(&number), None, false).await;
    let outbox = Arc::new(Outbox::default());
    let event = json!({
        "tenant_id": tenant,
        "data": { "shipment_id": Uuid::new_v4(), "customer_phone": number, "tracking_number": "AWB-1" },
    });

    notify_for_event(
        logisticos_events::topics::DELIVERY_COMPLETED,
        &event,
        &NotificationDb::new(pool),
        &service(&outbox),
    )
    .await;

    let sent = outbox.0.lock().expect("lock").clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, number);
}

// ── Single sends and template purpose ───────────────────────────────────────

struct App {
    url: String,
    outbox: Arc<Outbox>,
}

/// The authenticated and the internal routes, served on a free port.
async fn app(pool: PgPool) -> App {
    let outbox = Arc::new(Outbox::default());
    let state = AppState {
        notification_svc: Arc::new(service(&outbox)),
        db: pool,
        job_participants: Arc::new(JobParticipants::new(String::new(), String::new())),
        masked_calls: Arc::new(MaskedCalls::from_env()),
    };
    // The router reads it as it is built, so build one at a time.
    static ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _env = ENV.lock().await;
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL_SECRET);
    let jwt = Arc::new(JwtService::new(JWT_SECRET, 3600, 86400));
    let routes = router(state.clone())
        .layer(axum::middleware::from_fn_with_state(jwt, logisticos_auth::middleware::require_auth))
        .merge(internal_router(state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, routes).await });
    App { url, outbox }
}

fn admin(tenant: Uuid) -> String {
    let permissions = logisticos_auth::rbac::default_permissions_for_role("admin")
        .iter()
        .map(|p| p.to_string())
        .collect();
    let claims = Claims::new(
        Uuid::new_v4(), tenant, "t".into(), "business".into(), "staff@example.com".into(),
        vec!["admin".into()], permissions, 3600,
    );
    JwtService::new(JWT_SECRET, 3600, 86400).issue_access_token(claims).expect("token")
}

async fn call(app: &App, method: &str, path: &str, tenant: Uuid, body: Option<Value>) -> (StatusCode, Value) {
    let method = reqwest::Method::from_bytes(method.as_bytes()).expect("method");
    let mut req = reqwest::Client::new()
        .request(method, format!("{}{path}", app.url))
        .bearer_auth(admin(tenant))
        .header(logisticos_auth::internal::HEADER, INTERNAL_SECRET);
    if let Some(body) = body {
        req = req.json(&body);
    }
    let res = req.send().await.expect("response");
    let status = StatusCode::from_u16(res.status().as_u16()).expect("status");
    (status, res.json().await.unwrap_or(Value::Null))
}

fn template(purpose: Option<&str>) -> Value {
    let mut body = json!({
        "name": format!("t_{}", Uuid::new_v4().simple()),
        "channel": "sms",
        "body_template": "Hello",
        "variables": [],
    });
    if let Some(purpose) = purpose {
        body["purpose"] = purpose.into();
    }
    body
}

fn sends(app: &App) -> usize {
    app.outbox.0.lock().expect("lock").len()
}

#[tokio::test]
async fn a_template_must_say_what_it_is_for() {
    let app = app(unreachable()).await;

    for purpose in [None, Some("offer")] {
        let (status, body) = call(&app, "POST", "/v1/templates", Uuid::new_v4(), Some(template(purpose))).await;

        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{purpose:?}");
        let text = body.to_string();
        assert!(text.contains("'order'") && text.contains("'marketing'"), "{text}");
    }
}

#[tokio::test]
async fn a_templates_purpose_is_kept_shown_and_changeable() {
    let Some(pool) = database().await else { return };
    let app = app(pool).await;
    let tenant = Uuid::new_v4();

    let (status, made) = call(&app, "POST", "/v1/templates", tenant, Some(template(Some("marketing")))).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["purpose"], "marketing");
    let path = format!("/v1/templates/{}", made["id"].as_str().expect("id"));

    // Left alone unless it is named.
    let (_, kept) = call(&app, "PUT", &path, tenant, Some(json!({ "subject": "s" }))).await;
    assert_eq!(kept["purpose"], "marketing");
    let (status, _) = call(&app, "PUT", &path, tenant, Some(json!({ "purpose": "offer" }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, _) = call(&app, "PUT", &path, tenant, Some(json!({ "purpose": "order" }))).await;
    assert_eq!(status, StatusCode::OK);
    let (_, read) = call(&app, "GET", &path, tenant, None).await;
    assert_eq!(read["purpose"], "order");
}

async fn made(app: &App, tenant: Uuid, purpose: &str) -> String {
    let (status, body) = call(app, "POST", "/v1/templates", tenant, Some(template(Some(purpose)))).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["id"].as_str().expect("id").to_owned()
}

fn send_body(template: &str, to: &str) -> Value {
    json!({
        "customer_id": Uuid::new_v4(),
        "channel": "sms",
        "template_id": template,
        "template_vars": { "recipient": to },
    })
}

async fn stored(pool: &PgPool, tenant: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM engagement.notifications WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(pool)
        .await
        .expect("count")
}

#[tokio::test]
async fn a_single_marketing_send_needs_a_yes() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let app = app(pool.clone()).await;
    let (tenant, number) = (Uuid::new_v4(), phone());
    let id = made(&app, tenant, "marketing").await;
    let path = "/v1/notifications/send";

    let (status, body) = call(&app, "POST", path, tenant, Some(send_body(&id, &number))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "status": "skipped", "reason": "no_consent" }));
    assert_eq!((sends(&app), stored(&pool, tenant).await), (0, 0));

    answer(&db, tenant, Some(&number), None, true).await;
    let (status, _) = call(&app, "POST", path, tenant, Some(send_body(&id, &number))).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!((sends(&app), stored(&pool, tenant).await), (1, 1));
}

#[tokio::test]
async fn an_internal_marketing_send_that_is_skipped_claims_nothing() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let app = app(pool.clone()).await;
    let (tenant, number) = (Uuid::new_v4(), phone());
    let request = json!({
        "id": Uuid::new_v4(),
        "tenant_id": tenant,
        "customer_id": Uuid::new_v4(),
        "channel": "sms",
        "template_id": made(&app, tenant, "marketing").await,
        "recipient": number,
    });
    let path = "/v1/internal/notifications/send";

    let (status, body) = call(&app, "POST", path, tenant, Some(request.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "status": "skipped", "reason": "no_consent" }));
    assert_eq!((sends(&app), stored(&pool, tenant).await), (0, 0));

    // The same id is still free.
    answer(&db, tenant, Some(&number), None, true).await;
    let (status, body) = call(&app, "POST", path, tenant, Some(request)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "Sent");
    assert_eq!((sends(&app), stored(&pool, tenant).await), (1, 1));
}

#[tokio::test]
async fn an_order_template_is_sent_to_a_customer_who_said_no() {
    let Some(pool) = database().await else { return };
    let app = app(pool.clone()).await;
    let (tenant, number) = (Uuid::new_v4(), phone());
    answer(&ConsentDb::new(pool), tenant, Some(&number), None, false).await;
    let id = made(&app, tenant, "order").await;

    let (status, _) = call(&app, "POST", "/v1/notifications/send", tenant, Some(send_body(&id, &number))).await;

    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(sends(&app), 1);
}
