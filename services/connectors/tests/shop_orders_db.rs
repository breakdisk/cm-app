//! A shop order is never lost and never booked twice. The real router and a
//! real Postgres, with stand-ins for identity and for an order-intake that can be made to fail.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService};
use logisticos_connectors::{
    api::http::{router, AppState},
    application::{order_worker, ConnectorService},
    domain::repositories::OrderInbox,
    infrastructure::{
        company_check::CompanyCheck,
        db::{PgCredentialsRepository, PgOrderInbox},
        order_intake_client::OrderIntakeClient,
    },
};
use logisticos_outbound::OutboundClient;

const SECRET: &str = "test-shop-secret";
const KEY: &str = "test-only-signing-key-0123456789abcdef";
/// Every test shares the table, and the sweep takes whatever is due.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Order-intake: one shipment per key, as the real one does.
#[derive(Default)]
struct Intake {
    /// Answered instead of booking, while set.
    refuses: Mutex<Option<(StatusCode, Value)>>,
    /// Booked, and then the answer is lost on the way back.
    loses_the_answer: Mutex<bool>,
    booked: Mutex<HashMap<String, Value>>,
}

async fn book(State(intake): State<Arc<Intake>>, Json(order): Json<Value>) -> Response {
    if let Some((status, body)) = intake.refuses.lock().unwrap().clone() {
        return (status, Json(body)).into_response();
    }
    let key = order["idempotency_key"].as_str().map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
    let mut booked = intake.booked.lock().unwrap();
    let number = booked.len() + 1;
    booked.entry(key).or_insert(order);
    if std::mem::take(&mut *intake.loses_the_answer.lock().unwrap()) {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    Json(json!({ "id": Uuid::new_v4(), "awb": format!("CM-TEST-{number}") })).into_response()
}

struct World {
    app: Router,
    svc: Arc<ConnectorService>,
    intake: Arc<Intake>,
    pool: PgPool,
    company: Uuid,
    _alone: tokio::sync::MutexGuard<'static, ()>,
}

async fn world() -> Option<World> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set; these tests must not be skipped here.");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let alone = ONE_AT_A_TIME.lock().await;
    let pool = PgPool::connect(&url).await.expect("connect");
    sqlx::query("CREATE SCHEMA IF NOT EXISTS connectors").execute(&pool).await.expect("schema");
    logisticos_common::migrations::run(&pool, "connectors", &sqlx::migrate!("./migrations")).await.expect("migrations");
    // A leftover of an interrupted run would be swept up with this test's.
    sqlx::query("UPDATE connectors.incoming_orders SET next_attempt_at = NOW() + INTERVAL '9 days' WHERE status = 'waiting'")
        .execute(&pool).await.expect("park");

    let intake = Arc::new(Intake::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let standing = || async { Json(json!({ "state": "active", "takes_new_work": true })) };
    let server = Router::new()
        .route("/v1/internal/shipments", post(book))
        .route("/v1/internal/companies/:id/standing", get(standing))
        .with_state(Arc::clone(&intake));
    tokio::spawn(async move { axum::serve(listener, server).await.expect("serve") });

    let svc = Arc::new(ConnectorService::new(
        Arc::new(PgCredentialsRepository::new(pool.clone())),
        Arc::new(PgOrderInbox::new(pool.clone())),
        Arc::new(OrderIntakeClient::new(url.clone())),
        Arc::new(CompanyCheck::new(url)),
    ));
    let app = router(AppState {
        svc: Arc::clone(&svc),
        jwt: Arc::new(JwtService::new(KEY, 3600, 86_400)),
        public_url: "http://localhost".into(),
        omnideliv: None,
        http: OutboundClient::new(Duration::from_secs(1)).expect("client"),
    });
    Some(World { app, svc, intake, pool, company: Uuid::new_v4(), _alone: alone })
}

fn pickup() -> Value {
    json!({ "line1": "1 Test Street", "city": "Makati", "province": "Metro Manila",
            "postal_code": "1200", "country_code": "PH" })
}

fn order(id: u64) -> Value {
    let address = json!({
        "first_name": "Test", "last_name": "Buyer", "phone": "09170000000",
        "address_1": "2 Test Street", "city": "Pasig"
    });
    json!({ "id": id, "number": format!("10{id}"), "status": "processing", "payment_method": "cod",
            "total": "10.00", "billing": address, "shipping": address })
}

impl World {
    async fn call(&self, company: Uuid, merchant: Uuid, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let claims = Claims::new(merchant, company, "demo".into(), "growth".into(), "u@test.invalid".into(),
            vec![], vec!["shipments:bulk".into()], 3600);
        let token = JwtService::new(KEY, 3600, 86_400).issue_access_token(claims).expect("token");
        let request = Request::builder().method(method).uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())).expect("request");
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    /// As the portal does: the keys, without a pickup address.
    async fn connect(&self, merchant: Uuid, shop: &str) {
        let body = json!({ "platform": "woocommerce", "webhook_secret": SECRET,
            "config": { "store_url": shop, "consumer_key": "k", "consumer_secret": "s" } });
        let (status, _) = self.call(self.company, merchant, "POST", "/v1/connectors/credentials", body).await;
        assert_eq!(status, StatusCode::CREATED);
    }

    async fn set_pickup(&self, address: Value) -> StatusCode {
        self.call(self.company, Uuid::new_v4(), "PUT", "/v1/connectors/credentials/woocommerce/pickup-address", address).await.0
    }

    async fn saved_pickup(&self) -> Value {
        let list = self.call(self.company, Uuid::new_v4(), "GET", "/v1/connectors/credentials", json!({})).await.1;
        list[0]["pickup_address"].clone()
    }

    async fn connected(&self) {
        self.connect(Uuid::new_v4(), "https://one.example").await;
        assert_eq!(self.set_pickup(pickup()).await, StatusCode::NO_CONTENT);
    }

    async fn send(&self, body: &[u8]) -> StatusCode {
        let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).expect("key");
        mac.update(body);
        let signature = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        let request = Request::builder().method("POST")
            .uri(format!("/v1/connectors/woocommerce/{}/webhook", self.company))
            .header("X-WC-Webhook-Topic", "order.created")
            .header("X-WC-Webhook-Signature", signature)
            .body(Body::from(body.to_vec())).expect("request");
        let status = self.app.clone().oneshot(request).await.expect("response").status();
        // The first attempt runs after the answer. It is over once it is written down.
        for _ in 0..500 {
            let running: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM connectors.incoming_orders
                  WHERE tenant_id = $1 AND status = 'waiting' AND reason IS NULL")
                .bind(self.company).fetch_one(&self.pool).await.expect("count");
            if running == 0 { return status; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the order was never tried");
    }

    async fn send_order(&self, id: u64) -> StatusCode {
        self.send(order(id).to_string().as_bytes()).await
    }

    /// As if the waiting time had passed.
    async fn later(&self) {
        sqlx::query("UPDATE connectors.incoming_orders SET next_attempt_at = NOW() WHERE tenant_id = $1 AND status = 'waiting'")
            .bind(self.company).execute(&self.pool).await.expect("later");
        order_worker::sweep(&self.svc).await;
    }

    fn outage(&self, on: bool) {
        *self.intake.refuses.lock().unwrap() = on.then(|| (StatusCode::SERVICE_UNAVAILABLE, json!({})));
    }

    fn shipments(&self) -> usize {
        self.intake.booked.lock().unwrap().len()
    }

    async fn open(&self) -> Vec<Value> {
        let (status, body) = self.call(self.company, Uuid::new_v4(), "GET", "/v1/connectors/orders", json!({})).await;
        assert_eq!(status, StatusCode::OK);
        body.as_array().expect("a list").clone()
    }

    async fn kept_bodies(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM connectors.incoming_orders WHERE tenant_id = $1 AND payload IS NOT NULL")
            .bind(self.company).fetch_one(&self.pool).await.expect("count")
    }
}

#[tokio::test]
async fn an_order_sent_during_an_outage_is_booked_afterwards() {
    let Some(w) = world().await else { return };
    w.connected().await;
    w.outage(true);
    assert_eq!(w.send_order(1).await, StatusCode::OK);
    assert_eq!(w.shipments(), 0);
    let open = w.open().await;
    assert_eq!((open.len(), &open[0]["status"], &open[0]["order_number"]), (1, &json!("waiting"), &json!("101")));

    w.later().await;
    assert_eq!((w.shipments(), w.open().await.len()), (0, 1), "still down, still kept");

    w.outage(false);
    w.later().await;
    assert_eq!((w.shipments(), w.open().await.len()), (1, 0));
    assert_eq!(w.kept_bodies().await, 0, "the buyer's details go once it is booked");
}

#[tokio::test]
async fn an_order_is_booked_once_however_often_it_is_sent() {
    let Some(w) = world().await else { return };
    w.connected().await;
    for _ in 0..3 {
        assert_eq!(w.send_order(1).await, StatusCode::OK);
    }
    assert_eq!(w.shipments(), 1);
}

#[tokio::test]
async fn an_order_whose_answer_was_lost_is_not_booked_again() {
    let Some(w) = world().await else { return };
    w.connected().await;
    *w.intake.loses_the_answer.lock().unwrap() = true;
    w.send_order(1).await;
    assert_eq!((w.shipments(), w.open().await.len()), (1, 1), "booked, but we do not know it");
    w.later().await;
    assert_eq!((w.shipments(), w.open().await.len()), (1, 0));
}

#[tokio::test]
async fn an_order_that_cannot_be_stored_is_asked_for_again() {
    let Some(w) = world().await else { return };
    w.connected().await;
    sqlx::query("ALTER TABLE connectors.incoming_orders RENAME TO incoming_orders_away").execute(&w.pool).await.expect("away");
    let body = order(1).to_string();
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).expect("key");
    mac.update(body.as_bytes());
    let signature = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    let request = Request::builder().method("POST")
        .uri(format!("/v1/connectors/woocommerce/{}/webhook", w.company))
        .header("X-WC-Webhook-Topic", "order.created").header("X-WC-Webhook-Signature", signature)
        .body(Body::from(body)).expect("request");
    let status = w.app.clone().oneshot(request).await.expect("response").status();
    sqlx::query("ALTER TABLE connectors.incoming_orders_away RENAME TO incoming_orders").execute(&w.pool).await.expect("back");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    assert_eq!(w.send_order(1).await, StatusCode::OK);
    assert_eq!(w.shipments(), 1);
}

#[tokio::test]
async fn a_shop_without_a_pickup_address_keeps_its_orders_until_there_is_one() {
    let Some(w) = world().await else { return };
    w.connect(Uuid::new_v4(), "https://one.example").await;
    assert_eq!(w.send_order(1).await, StatusCode::OK);
    let open = w.open().await;
    assert_eq!((w.shipments(), &open[0]["status"]), (0, &json!("needs_attention")));
    assert!(open[0]["reason"].as_str().unwrap().contains("pickup address"), "{}", open[0]["reason"]);
    w.later().await;
    assert_eq!(w.open().await[0]["attempts"], 1, "nothing changes by trying again by itself");

    let mut wrong = pickup();
    wrong["city"] = json!("  ");
    assert_eq!(w.set_pickup(wrong).await, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(w.set_pickup(pickup()).await, StatusCode::NO_CONTENT);

    let path = format!("/v1/connectors/orders/{}/retry", open[0]["id"].as_str().unwrap());
    assert_eq!(w.call(Uuid::new_v4(), Uuid::new_v4(), "POST", &path, json!({})).await.0, StatusCode::NOT_FOUND, "another company");
    assert_eq!(w.call(w.company, Uuid::new_v4(), "POST", &path, json!({})).await.0, StatusCode::NO_CONTENT);
    order_worker::sweep(&w.svc).await;
    assert_eq!((w.shipments(), w.open().await.len()), (1, 0));
}

#[tokio::test]
async fn reconnecting_keeps_the_pickup_address_for_the_same_person_only() {
    let Some(w) = world().await else { return };
    let (one, other) = (Uuid::new_v4(), Uuid::new_v4());
    w.connect(one, "https://one.example").await;
    w.set_pickup(pickup()).await;
    w.connect(one, "https://one.example").await;
    assert_eq!(w.saved_pickup().await, pickup());
    w.connect(other, "https://two.example").await;
    assert_eq!(w.saved_pickup().await, Value::Null);
}

#[tokio::test]
async fn a_refused_order_is_kept_with_the_reason_and_can_be_dismissed() {
    let Some(w) = world().await else { return };
    w.connected().await;
    *w.intake.refuses.lock().unwrap() =
        Some((StatusCode::UNPROCESSABLE_ENTITY, json!({ "error": { "message": "No service in this area" } })));
    w.send_order(1).await;
    let open = w.open().await;
    assert_eq!((&open[0]["status"], &open[0]["reason"]), (&json!("needs_attention"), &json!("No service in this area")));
    assert_eq!(w.kept_bodies().await, 1);

    let path = format!("/v1/connectors/orders/{}/dismiss", open[0]["id"].as_str().unwrap());
    assert_eq!(w.call(Uuid::new_v4(), Uuid::new_v4(), "POST", &path, json!({})).await.0, StatusCode::NOT_FOUND, "another company");
    assert_eq!(w.call(w.company, Uuid::new_v4(), "POST", &path, json!({})).await.0, StatusCode::NO_CONTENT);
    assert_eq!((w.open().await.len(), w.kept_bodies().await), (0, 0));

    *w.intake.refuses.lock().unwrap() = None;
    w.send_order(1).await;
    assert_eq!(w.shipments(), 0, "booked by hand already, so not again");
}

#[tokio::test]
async fn an_unreadable_order_is_kept() {
    let Some(w) = world().await else { return };
    w.connected().await;
    assert_eq!(w.send(b"{\"id\": 5, \"number\": \"1005\"}").await, StatusCode::OK);
    assert_eq!(w.send(b"\xff not json \x00").await, StatusCode::OK);
    let open = w.open().await;
    assert_eq!(open.len(), 2);
    assert!(open.iter().all(|o| o["status"] == "needs_attention"));
}

#[tokio::test]
async fn two_shops_may_use_the_same_order_number() {
    let Some(w) = world().await else { return };
    w.connected().await;
    w.send_order(1).await;
    w.connect(Uuid::new_v4(), "https://two.example/").await;
    w.set_pickup(pickup()).await;
    w.send_order(1).await;
    assert_eq!(w.shipments(), 2);
}

#[tokio::test]
async fn an_order_is_not_booked_with_another_shops_address() {
    let Some(w) = world().await else { return };
    w.connected().await;
    w.outage(true);
    w.send_order(1).await;
    w.connect(Uuid::new_v4(), "https://two.example").await;
    w.set_pickup(pickup()).await;
    w.outage(false);
    w.later().await;
    assert_eq!(w.shipments(), 0);
    assert!(w.open().await[0]["reason"].as_str().unwrap().contains("one.example"));
}

#[tokio::test]
async fn after_the_last_attempt_it_needs_attention() {
    let Some(w) = world().await else { return };
    w.connected().await;
    w.outage(true);
    w.send_order(1).await;
    sqlx::query("UPDATE connectors.incoming_orders SET attempts = 29 WHERE tenant_id = $1")
        .bind(w.company).execute(&w.pool).await.expect("attempts");
    w.later().await;
    assert_eq!(w.open().await[0]["status"], "needs_attention");
}

#[tokio::test]
async fn two_replicas_never_take_the_same_order() {
    let Some(w) = world().await else { return };
    w.connected().await;
    w.outage(true);
    for id in 1..=12 {
        w.send_order(id).await;
    }
    sqlx::query("UPDATE connectors.incoming_orders SET next_attempt_at = NOW() WHERE tenant_id = $1")
        .bind(w.company).execute(&w.pool).await.expect("due");
    let (a, b) = (PgOrderInbox::new(w.pool.clone()), PgOrderInbox::new(w.pool.clone()));
    let (a, b) = tokio::join!(a.claim_due(8), b.claim_due(8));
    let mut ids: Vec<Uuid> = a.expect("a").into_iter().chain(b.expect("b")).map(|o| o.id).collect();
    let claimed = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), claimed, "no order twice");
    let again = PgOrderInbox::new(w.pool.clone()).claim_due(50).await.expect("again");
    assert_eq!(claimed + again.len(), 12, "and none forgotten");
}
