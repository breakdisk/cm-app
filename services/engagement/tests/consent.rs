//! Marketing consent: what is kept, who may change it, and a WhatsApp STOP.
//!
//! Tests that read or write rows need Postgres: skipped locally without
//! DATABASE_URL, fatal in CI. The refusals and the failed store do not.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService};
use logisticos_engagement::api::http::webhook::{webhook_router, WebhookState};
use logisticos_engagement::api::http::{router, AppState};
use logisticos_engagement::application::services::event_consumer::EngagementPublisher;
use logisticos_engagement::application::services::notification_service::NotificationService;
use logisticos_engagement::infrastructure::channels::ChannelAdapter;
use logisticos_engagement::infrastructure::db::consent::{ConsentDb, NewConsent, Source};
use logisticos_engagement::infrastructure::db::NotificationDb;
use logisticos_engagement::infrastructure::job_participants::JobParticipants;
use logisticos_engagement::infrastructure::masked_calls::MaskedCalls;

const SECRET: &str = "test-jwt-secret";
const APP_SECRET: &str = "test-app-secret";
const ANSWER: &str = "You will get no more offers. Messages about your orders continue.";

#[derive(Default)]
struct Outbox {
    sent: Mutex<Vec<(String, String)>>,
    down: Mutex<bool>,
}

#[async_trait]
impl ChannelAdapter for Outbox {
    async fn send(&self, to: &str, body: &str, _: Option<&str>, _: Option<&Value>) -> Result<String, String> {
        if *self.down.lock().expect("lock") {
            return Err("provider down".into());
        }
        self.sent.lock().expect("lock").push((to.into(), body.into()));
        Ok("provider-id".into())
    }
}

#[derive(Default)]
struct Published(Mutex<Vec<String>>);

#[async_trait]
impl EngagementPublisher for Published {
    async fn publish(&self, topic: &str, _: &str, _: &[u8]) -> anyhow::Result<()> {
        self.0.lock().expect("lock").push(topic.into());
        Ok(())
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

/// A pool nothing answers on: for refusals, and for a store that fails.
fn unreachable() -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_secs(1))
        .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
        .expect("lazy pool")
}

struct App {
    url: String,
    outbox: Arc<Outbox>,
    published: Arc<Published>,
}

/// The authenticated routes and the webhooks, served on a free port.
async fn app(pool: PgPool) -> App {
    app_with(pool, APP_SECRET).await
}

async fn app_with(pool: PgPool, app_secret: &str) -> App {
    let outbox = Arc::new(Outbox::default());
    let published = Arc::new(Published::default());
    let adapter: Arc<dyn ChannelAdapter> = outbox.clone();
    let svc = Arc::new(NotificationService::new(
        adapter.clone(), adapter.clone(), adapter.clone(), adapter.clone(), adapter.clone(),
    ));
    let jwt = Arc::new(JwtService::new(SECRET, 3600, 86400));
    let protected = router(AppState {
        notification_svc: svc,
        db: pool.clone(),
        job_participants: Arc::new(JobParticipants::new(String::new(), String::new())),
        masked_calls: Arc::new(MaskedCalls::from_env()),
    })
    .layer(axum::middleware::from_fn_with_state(jwt, logisticos_auth::middleware::require_auth));
    let webhooks = webhook_router(WebhookState {
        app_secret: app_secret.into(),
        verify_token: String::new(),
        twilio_token: String::new(),
        publisher: published.clone(),
        db: Arc::new(NotificationDb::new(pool.clone())),
        consents: ConsentDb::new(pool),
        whatsapp: adapter,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, protected.merge(webhooks)).await });
    App { url, outbox, published }
}

/// A signed-in person. `number` and `email` are what identity put on the token.
fn token(tenant: Uuid, user: Uuid, role: &str, email: &str, number: Option<&str>) -> String {
    let permissions = logisticos_auth::rbac::default_permissions_for_role(role)
        .iter()
        .map(|p| p.to_string())
        .collect();
    let mut claims = Claims::new(
        user, tenant, "t".into(), "business".into(), email.into(), vec![role.into()], permissions, 3600,
    );
    claims.phone = number.map(Into::into);
    JwtService::new(SECRET, 3600, 86400).issue_access_token(claims).expect("token")
}

async fn call(app: &App, method: &str, path: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let method = reqwest::Method::from_bytes(method.as_bytes()).expect("method");
    let mut req = reqwest::Client::new()
        .request(method, format!("{}{path}", app.url))
        .bearer_auth(token)
        .header("x-forwarded-for", " 203.0.113.7 , 10.0.0.1");
    if let Some(body) = body {
        req = req.json(&body);
    }
    let res = req.send().await.expect("response");
    let status = StatusCode::from_u16(res.status().as_u16()).expect("status");
    (status, res.json().await.unwrap_or(Value::Null))
}

/// Delivers one inbound text the way Meta does.
async fn whatsapp(app: &App, message_id: &str, from: &str, text: &str) -> u16 {
    let body = json!({ "entry": [{ "changes": [{ "field": "messages", "value": {
        "metadata": { "phone_number_id": "1" },
        "messages": [{ "id": message_id, "from": from, "type": "text", "text": { "body": text } }],
    } }] }] });
    let body = body.to_string();
    let mut mac = Hmac::<Sha256>::new_from_slice(APP_SECRET.as_bytes()).expect("key");
    mac.update(body.as_bytes());
    let signature: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
    reqwest::Client::new()
        .post(format!("{}/v1/webhooks/whatsapp", app.url))
        .header("x-hub-signature-256", format!("sha256={signature}"))
        .body(body)
        .send().await.expect("response")
        .status().as_u16()
}

/// A phone no other test uses: STOP reaches across companies.
fn phone() -> String {
    format!("63{:010}", Uuid::new_v4().as_u128() % 10_000_000_000)
}

fn email() -> String {
    format!("{}@example.com", Uuid::new_v4().simple())
}

fn message_id() -> String {
    format!("wamid.{}", Uuid::new_v4().simple())
}

fn said(tenant: Uuid, account: Uuid, phone: &str, email: Option<&str>, granted: bool) -> NewConsent {
    NewConsent {
        tenant_id: tenant,
        account_id: Some(account),
        phone: Some(phone.into()),
        email: email.map(Into::into),
        granted,
        source: Source::App,
        wording: None,
        actor_id: None,
        ip_address: None,
        profile_phone: None,
    }
}

async fn allowed(db: &ConsentDb, tenant: Uuid, address: &str) -> bool {
    db.allowed(tenant, &[address.to_owned()]).await.expect("allowed")
}

async fn rows(pool: &PgPool, phone: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM engagement.marketing_consents WHERE phone = $1")
        .bind(phone)
        .fetch_one(pool)
        .await
        .expect("count")
}

fn sent(app: &App) -> Vec<(String, String)> {
    app.outbox.sent.lock().expect("lock").clone()
}

fn published(app: &App) -> usize {
    app.published.0.lock().expect("lock").len()
}

// ── What is kept ────────────────────────────────────────────────────────────

#[tokio::test]
async fn nothing_said_is_not_a_yes() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool);
    assert!(!allowed(&db, Uuid::new_v4(), &phone()).await);
    assert!(!db.allowed(Uuid::new_v4(), &[]).await.expect("no address"));
}

#[tokio::test]
async fn the_last_word_counts_and_only_in_its_company() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool);
    let (a, b, number) = (Uuid::new_v4(), Uuid::new_v4(), phone());
    let typed = format!("+{number}");

    db.record(said(a, Uuid::new_v4(), &typed, None, true)).await.expect("yes");
    assert!(allowed(&db, a, &number).await);
    assert!(allowed(&db, a, &typed).await, "looked up in the same form it is stored");
    assert!(!allowed(&db, b, &number).await, "a yes to one company is not a yes to another");

    // A second account on the same phone.
    db.record(said(a, Uuid::new_v4(), &number, None, false)).await.expect("no");
    assert!(!allowed(&db, a, &number).await);
}

// ── STOP ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_stop_reaches_every_company_and_the_email_beside_the_phone() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let app = app(pool.clone()).await;
    let (a, b, number, mail, account) =
        (Uuid::new_v4(), Uuid::new_v4(), phone(), email(), Uuid::new_v4());
    db.record(said(a, account, &number, Some(&mail), true)).await.expect("yes a");
    db.record(said(b, Uuid::new_v4(), &number, None, true)).await.expect("yes b");

    assert_eq!(whatsapp(&app, &message_id(), &number, "stop. ").await, 200);

    for tenant in [a, b] {
        assert!(!allowed(&db, tenant, &number).await);
    }
    assert!(!allowed(&db, a, &mail).await, "a campaign to the email is held back too");
    assert_eq!(sent(&app), vec![(number.clone(), ANSWER.to_owned())]);
    assert_eq!(published(&app), 0, "a STOP is not passed on as a message");
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT source FROM engagement.marketing_consents WHERE phone = $1 AND NOT granted",
    )
    .bind(&number).fetch_all(&pool).await.expect("sources");
    assert_eq!(sources, ["reply"]);

    db.record(said(a, account, &number, Some(&mail), true)).await.expect("yes again");
    assert!(allowed(&db, a, &number).await, "a later yes in the app allows again");
    assert!(!allowed(&db, b, &number).await);
}

#[tokio::test]
async fn the_same_message_twice_is_stored_and_answered_once() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let app = app(pool.clone()).await;
    let (tenant, account, number, id) = (Uuid::new_v4(), Uuid::new_v4(), phone(), message_id());
    db.record(said(tenant, account, &number, None, true)).await.expect("yes");

    assert_eq!(whatsapp(&app, &id, &number, "STOP").await, 200);
    db.record(said(tenant, account, &number, None, true)).await.expect("yes again");
    assert_eq!(whatsapp(&app, &id, &number, "STOP").await, 200);

    assert_eq!(sent(&app).len(), 1);
    assert!(allowed(&db, tenant, &number).await, "a repeat does not undo a later yes");
    assert_eq!(rows(&pool, &number).await, 3);
}

#[tokio::test]
async fn a_stop_from_an_unknown_number_is_answered_and_stores_nothing() {
    let Some(pool) = database().await else { return };
    let app = app(pool.clone()).await;
    let number = phone();

    assert_eq!(whatsapp(&app, &message_id(), &number, "Unsubscribe!").await, 200);

    assert_eq!(sent(&app).len(), 1);
    assert_eq!(rows(&pool, &number).await, 0);
}

#[tokio::test]
async fn an_answer_that_fails_does_not_undo_the_stop() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let app = app(pool).await;
    let (tenant, number) = (Uuid::new_v4(), phone());
    db.record(said(tenant, Uuid::new_v4(), &number, None, true)).await.expect("yes");
    *app.outbox.down.lock().expect("lock") = true;

    assert_eq!(whatsapp(&app, &message_id(), &number, "إلغاء").await, 200);

    assert!(!allowed(&db, tenant, &number).await);
}

#[tokio::test]
async fn a_stop_that_cannot_be_stored_gets_no_answer() {
    let app = app(unreachable()).await;

    assert_eq!(whatsapp(&app, &message_id(), &phone(), "STOP").await, 503);

    assert!(sent(&app).is_empty());
    assert_eq!(published(&app), 0);
}

#[tokio::test]
async fn a_stop_is_refused_while_its_sender_cannot_be_checked() {
    let app = app_with(unreachable(), "").await;

    assert_eq!(whatsapp(&app, &message_id(), &phone(), "STOP").await, 503);

    assert!(sent(&app).is_empty());
}

#[tokio::test]
async fn a_message_that_only_mentions_stop_is_passed_on() {
    let app = app(unreachable()).await;

    assert_eq!(whatsapp(&app, &message_id(), &phone(), "please stop").await, 200);

    assert_eq!(published(&app), 1);
    assert!(sent(&app).is_empty());
}

// ── The routes ──────────────────────────────────────────────────────────────

const ME: &str = "/v1/engagement/consent/me";

fn customer(tenant: Uuid, number: &str, mail: &str) -> String {
    token(tenant, Uuid::new_v4(), "customer", mail, Some(number))
}

fn staff(tenant: Uuid) -> String {
    token(tenant, Uuid::new_v4(), "admin", "staff@example.com", None)
}

#[tokio::test]
async fn a_customer_cannot_use_the_staff_routes() {
    let app = app(unreachable()).await;
    let me = customer(Uuid::new_v4(), &phone(), &email());

    let (status, _) = call(&app, "GET", "/v1/engagement/consent?phone=639170000000", &me, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let stop = json!({ "phone": "+639170000000" });
    let (status, _) = call(&app, "POST", "/v1/engagement/consent/stop", &me, Some(stop)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn staff_cannot_answer_as_a_customer() {
    let app = app(unreachable()).await;
    let me = staff(Uuid::new_v4());

    let (status, _) = call(&app, "GET", ME, &me, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let yes = json!({ "granted": true, "wording": "2026-12-27" });
    let (status, _) = call(&app, "PUT", ME, &me, Some(yes)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_yes_needs_the_current_wording() {
    let app = app(unreachable()).await;
    let me = customer(Uuid::new_v4(), &phone(), &email());

    for body in [json!({ "granted": true }), json!({ "granted": true, "wording": "2020-01-01" })] {
        let (status, _) = call(&app, "PUT", ME, &me, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[tokio::test]
async fn staff_must_give_the_country_code() {
    let app = app(unreachable()).await;
    let me = staff(Uuid::new_v4());

    let body = json!({ "phone": "09170000000" });
    let (status, answer) = call(&app, "POST", "/v1/engagement/consent/stop", &me, Some(body)).await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(answer.to_string().contains("Use the full number with the country code"), "{answer}");
}

#[tokio::test]
async fn a_customers_answer_is_kept_under_the_phone_that_signed_in() {
    let Some(pool) = database().await else { return };
    let app = app(pool.clone()).await;
    let (tenant, number, other) = (Uuid::new_v4(), phone(), phone());
    let me = customer(tenant, &format!("+{number}"), &format!("{number}@customer.logisticos.app"));

    let (status, body) = call(&app, "GET", ME, &me, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "data": { "granted": false, "at": null, "wording": null } }));

    let yes = json!({ "granted": true, "wording": "2026-12-27", "phone": other, "email": "a@b.co" });
    let (status, body) = call(&app, "PUT", ME, &me, Some(yes)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["granted"], true);
    assert_eq!(body["data"]["wording"], "2026-12-27");
    assert!(body["data"]["at"].is_string());

    let row: (Uuid, Option<String>, Option<String>, String, Option<String>) = sqlx::query_as(
        "SELECT tenant_id, phone, email, source, ip_address
           FROM engagement.marketing_consents WHERE phone = $1",
    )
    .bind(&number).fetch_one(&pool).await.expect("row");
    assert_eq!(row, (tenant, Some(number), None, "app".into(), Some("203.0.113.7".into())));
    assert_eq!(rows(&pool, &other).await, 0, "contacts in the body are ignored");
}

#[tokio::test]
async fn a_yes_counts_only_for_the_address_that_signed_in() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let app = app(pool).await;
    let (tenant, typed, mail) = (Uuid::new_v4(), phone(), email());
    let me = customer(tenant, &format!("+{typed}"), &mail.to_uppercase());

    let yes = json!({ "granted": true, "wording": "2026-12-27" });
    let (status, body) = call(&app, "PUT", ME, &me, Some(yes)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(allowed(&db, tenant, &mail).await);
    assert!(!allowed(&db, tenant, &typed).await);

    // A no covers it.
    db.record(said(tenant, Uuid::new_v4(), &typed, None, true)).await.expect("yes");
    let (status, body) = call(&app, "PUT", ME, &me, Some(json!({ "granted": false }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["granted"], false);
    assert!(!allowed(&db, tenant, &mail).await);
    assert!(!allowed(&db, tenant, &typed).await);
}

#[tokio::test]
async fn a_stop_from_the_profiles_phone_stops_the_email_too() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let app = app(pool).await;
    let (tenant, number, mail) = (Uuid::new_v4(), phone(), email());
    let me = customer(tenant, &format!("+{number}"), &mail);
    let yes = json!({ "granted": true, "wording": "2026-12-27" });
    let (status, body) = call(&app, "PUT", ME, &me, Some(yes)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(allowed(&db, tenant, &mail).await);

    assert_eq!(whatsapp(&app, &message_id(), &number, "STOP").await, 200);

    assert!(!allowed(&db, tenant, &mail).await);
    let (_, body) = call(&app, "GET", ME, &me, None).await;
    assert_eq!(body["data"]["granted"], false);
}

#[tokio::test]
async fn staff_can_only_stop_and_only_in_their_company() {
    let Some(pool) = database().await else { return };
    let db = ConsentDb::new(pool.clone());
    let app = app(pool.clone()).await;
    let (tenant, other, number, actor) = (Uuid::new_v4(), Uuid::new_v4(), phone(), Uuid::new_v4());
    let me = token(tenant, actor, "admin", "staff@example.com", None);
    db.record(said(other, Uuid::new_v4(), &number, None, true)).await.expect("yes elsewhere");

    let stop = json!({ "phone": format!("+{number}"), "granted": true });
    let (status, body) = call(&app, "POST", "/v1/engagement/consent/stop", &me, Some(stop)).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) =
        call(&app, "GET", &format!("/v1/engagement/consent?phone={number}"), &me, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["granted"], false);
    assert_eq!(body["data"]["source"], "staff");
    let by: Option<Uuid> = sqlx::query_scalar(
        "SELECT actor_id FROM engagement.marketing_consents WHERE tenant_id = $1 AND phone = $2",
    )
    .bind(tenant).bind(&number).fetch_one(&pool).await.expect("row");
    assert_eq!(by, Some(actor));
    assert!(allowed(&db, other, &number).await);
}
