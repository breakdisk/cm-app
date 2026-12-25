//! `POST /v1/shipments/:id/stop-and-return` through the real router, against a
//! real database and a stand-in for dispatch.
//!
//! Needs Postgres with order-intake's migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::{
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{body::Body, http::Request, Router};
use chrono::Utc;
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower::ServiceExt as _;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::default_permissions_for_role};
use logisticos_order_intake::{
    api::http::{router, AppState},
    application::{
        queries::ShipmentQueryService,
        services::shipment_service::{EventPublisher, ShipmentRepository, ShipmentService},
    },
    domain::{
        entities::shipment::{PaymentRequirement, Shipment},
        value_objects::{AwbGenerator, AwbGeneratorError, GeocodingRecord, ServiceType, ShipmentWeight},
    },
    infrastructure::{db::PgShipmentRepository, external::PassthroughNormalizer},
};
use logisticos_types::{
    awb::{Awb, ServiceCode, TenantCode},
    Address, CustomerId, MerchantId, ShipmentId, ShipmentStatus, TenantId,
};

const JWT_SECRET: &str = "stop-and-return-test-secret";

fn shipment(tenant: Uuid) -> Shipment {
    let addr = Address {
        line1: "1 Seed Street".into(),
        line2: None,
        barangay: None,
        city: "Manila".into(),
        province: "Metro Manila".into(),
        postal_code: "1000".into(),
        country_code: "PH".into(),
        coordinates: None,
    };
    let now = Utc::now();
    let tenant_code = TenantCode::new("TST").expect("tenant code");
    Shipment {
        id: ShipmentId::new(),
        tenant_id: TenantId::from_uuid(tenant),
        merchant_id: MerchantId::from_uuid(Uuid::new_v4()),
        customer_id: CustomerId::new(),
        customer_name: "Test Customer".into(),
        customer_phone: "+639171234567".into(),
        customer_email: None,
        booked_by_customer: false,
        auto_dispatch: true,
        awb: Awb::generate(&tenant_code, ServiceCode::Standard, Uuid::new_v4().as_u128() as u32 % 9_000_000 + 1),
        piece_count: 1,
        status: ShipmentStatus::Pending,
        service_type: ServiceType::Standard,
        origin: addr.clone(),
        destination: addr,
        weight: ShipmentWeight::from_grams(1000),
        dimensions: None,
        declared_value: None,
        cod_amount: None,
        special_instructions: None,
        external_order_id: None,
        merchant_reference: None,
        source_platform: None,
        payment_intent_id: None,
        payment_status: PaymentRequirement::NotRequired,
        pending_dispatch_events: None,
        idempotency_key: None,
        created_at: now,
        updated_at: now,
        scheduled_pickup_at: None,
        sla_due_at: None,
        cancellation_policy_version: None,
        booking_amount_cents: None,
        booking_currency: None,
        dest_geocoding: GeocodingRecord::unknown(),
        dest_parts: Default::default(),
    }
}

#[derive(Default)]
struct Topics(Mutex<Vec<String>>);

impl EventPublisher for Topics {
    fn publish<'a>(
        &'a self,
        topic: &'a str,
        _key: &'a str,
        _payload: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        self.0.lock().expect("topics").push(topic.to_string());
        Box::pin(async { Ok(()) })
    }
}

struct NoAwb;

#[async_trait::async_trait]
impl AwbGenerator for NoAwb {
    async fn next_awb(&self, _: &TenantCode, _: ServiceCode) -> Result<Awb, AwbGeneratorError> {
        unreachable!("nothing is booked here")
    }
}

/// What the stand-in dispatch answers, and what it was asked.
#[derive(Default)]
struct Dispatch {
    answer: Mutex<(u16, String, u64)>,
    asked: Mutex<Vec<(String, bool, Value)>>,
}

impl Dispatch {
    fn answers(&self, status: u16, body: Value) {
        *self.answer.lock().expect("answer") = (status, body.to_string(), 0);
    }

    fn calls(&self) -> usize {
        self.asked.lock().expect("asked").len()
    }

    async fn serve(self: &Arc<Self>) -> String {
        let me = Arc::clone(self);
        let app = Router::new().fallback(move |req: Request<Body>| {
            let me = Arc::clone(&me);
            async move {
                let path = req.uri().path().to_string();
                let signed = req.headers().contains_key(logisticos_auth::internal::HEADER);
                let body = axum::body::to_bytes(req.into_body(), 1 << 16).await.expect("body");
                let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                me.asked.lock().expect("asked").push((path, signed, body));
                let (status, body, wait) = me.answer.lock().expect("answer").clone();
                tokio::time::sleep(Duration::from_secs(wait)).await;
                (axum::http::StatusCode::from_u16(status).expect("status"), body)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }
}

struct Env {
    pool: PgPool,
    app: Router,
    dispatch: Arc<Dispatch>,
    topics: Arc<Topics>,
    tenant: Uuid,
    user: Uuid,
}

fn app(pool: &PgPool, topics: Arc<Topics>, dispatch_url: Option<String>) -> Router {
    let repo: Arc<dyn ShipmentRepository> = Arc::new(PgShipmentRepository { pool: pool.clone() });
    let svc = ShipmentService::new(
        Arc::clone(&repo),
        topics,
        Arc::new(PassthroughNormalizer),
        Arc::new(NoAwb),
        None,
        None,
        Default::default(),
        Default::default(),
    )
    .with_dispatch_stop(dispatch_url);
    router(AppState {
        svc: Arc::new(svc),
        query: Arc::new(ShipmentQueryService::new(repo)),
        jwt: Arc::new(JwtService::new(JWT_SECRET, 3600, 86400)),
        pool: pool.clone(),
        box_repo: std::sync::Arc::new(logisticos_order_intake::infrastructure::db::box_orders::PgBoxOrderRepository {
            pool: sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy pool"),
        }),
    })
}

async fn env() -> Option<Env> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect");
    let dispatch = Arc::new(Dispatch::default());
    let topics = Arc::new(Topics::default());
    let app = app(&pool, Arc::clone(&topics), Some(dispatch.serve().await));
    Some(Env { pool, app, dispatch, topics, tenant: Uuid::new_v4(), user: Uuid::new_v4() })
}

fn token(tenant: Uuid, user: Uuid, role: &str, pid: Option<Uuid>) -> String {
    let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        user, tenant, "test-tenant".into(), "starter".into(), "u@test.local".into(),
        vec![role.to_string()], permissions, 3600,
    )
    .with_partner(pid);
    JwtService::new(JWT_SECRET, 3600, 86400).issue_access_token(claims).expect("token")
}

async fn send(app: &Router, method: &str, uri: &str, token: &str, body: Value) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let res = app.clone().oneshot(req).await.expect("response");
    let status = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("body");
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn damaged() -> Value {
    json!({ "reason_code": "damaged", "note": "PRIVATE NOTE" })
}

impl Env {
    async fn shipment(&self, status: &str) -> Uuid {
        let s = shipment(self.tenant);
        let id = s.id.inner();
        PgShipmentRepository { pool: self.pool.clone() }.save(&s).await.expect("seed shipment");
        self.set_status(id, status).await;
        id
    }

    async fn set_status(&self, id: Uuid, status: &str) {
        sqlx::query("UPDATE order_intake.shipments SET status = $2 WHERE id = $1")
            .bind(id)
            .bind(status)
            .execute(&self.pool)
            .await
            .expect("status");
    }

    async fn status(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM order_intake.shipments WHERE id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .expect("status")
    }

    async fn stop(&self, id: Uuid) -> (u16, Value) {
        self.stop_with(id, &token(self.tenant, self.user, "admin", None), damaged()).await
    }

    async fn stop_with(&self, id: Uuid, token: &str, body: Value) -> (u16, Value) {
        send(&self.app, "POST", &format!("/v1/shipments/{id}/stop-and-return"), token, body).await
    }

    async fn timeline(&self, id: Uuid) -> Vec<Value> {
        let token = token(self.tenant, self.user, "admin", None);
        let (status, body) =
            send(&self.app, "GET", &format!("/v1/shipments/{id}/events"), &token, Value::Null).await;
        assert_eq!(status, 200, "{body}");
        body["events"].as_array().expect("events").clone()
    }

    async fn actors(&self, id: Uuid) -> Vec<(Option<Uuid>, Option<String>)> {
        sqlx::query_as("SELECT actor_id, actor_type FROM order_intake.shipment_events WHERE shipment_id = $1")
            .bind(id)
            .fetch_all(&self.pool)
            .await
            .expect("actors")
    }
}

fn code(answer: &(u16, Value)) -> (u16, &str) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or(""))
}

fn ok(held_by: &str, status: &str) -> (u16, Value) {
    (200, json!({ "data": { "held_by": held_by, "status": status } }))
}

#[tokio::test]
async fn a_parcel_at_the_hub_is_returned_with_the_actor_and_reason_but_never_the_note() {
    let Some(e) = env().await else { return };
    let id = e.shipment("at_hub").await;
    e.dispatch.answers(200, json!({ "held_by": "hub" }));

    assert_eq!(e.stop(id).await, ok("hub", "returned"));
    assert_eq!(e.status(id).await, "returned");
    let (path, signed, asked) = e.dispatch.asked.lock().expect("asked")[0].clone();
    assert_eq!(path, format!("/v1/internal/shipments/{id}/stop"));
    assert!(signed, "the internal secret goes with it");
    assert_eq!(
        asked,
        json!({ "tenant_id": e.tenant, "actor_id": e.user, "reason_code": "damaged",
                "note": "PRIVATE NOTE", "at_hub": true })
    );

    let timeline = e.timeline(id).await;
    assert_eq!(timeline.len(), 1, "{timeline:?}");
    assert_eq!(timeline[0]["from_status"], "at_hub");
    assert_eq!(timeline[0]["to_status"], "returned");
    assert_eq!(timeline[0]["metadata"]["reason_code"], "damaged");
    assert_eq!(timeline[0]["metadata"]["held_by"], "hub");
    assert!(!timeline[0].to_string().contains("PRIVATE"), "{timeline:?}");
    assert_eq!(e.actors(id).await, vec![(Some(e.user), Some("user".to_string()))]);

    // Again: the same answer from the timeline, without asking dispatch.
    assert_eq!(e.stop(id).await, ok("hub", "returned"));
    assert_eq!(e.dispatch.calls(), 1);
    assert_eq!(e.timeline(id).await.len(), 1);
    assert!(e.topics.0.lock().expect("topics").is_empty(), "nothing is published, least of all a cancellation");
}

#[tokio::test]
async fn a_parcel_at_a_store_is_only_noted_once_until_the_hub_scans_it_back() {
    let Some(e) = env().await else { return };
    let id = e.shipment("out_for_delivery").await;
    e.dispatch.answers(200, json!({ "held_by": "store" }));

    let (a, b) = tokio::join!(e.stop(id), e.stop(id));
    assert_eq!((a, b), (ok("store", "out_for_delivery"), ok("store", "out_for_delivery")));
    assert_eq!(e.stop(id).await, ok("store", "out_for_delivery"));
    assert_eq!(e.status(id).await, "out_for_delivery");
    assert_eq!(e.dispatch.asked.lock().expect("asked")[0].2["at_hub"], false);

    let timeline = e.timeline(id).await;
    assert_eq!(timeline.len(), 1, "{timeline:?}");
    assert_eq!(timeline[0]["event_type"], "return_requested");
    assert_eq!(timeline[0]["description"], "Return requested");
    assert_eq!(timeline[0]["status"], "out_for_delivery");
    assert_eq!(timeline[0]["from_status"], "out_for_delivery");
    assert_eq!(timeline[0]["metadata"]["reason_code"], "damaged");
    assert!(!timeline[0].to_string().contains("PRIVATE"), "{timeline:?}");

    // The hub's return scan sets the status; asking again still answers.
    e.set_status(id, "returned").await;
    let calls = e.dispatch.calls();
    assert_eq!(e.stop(id).await, ok("store", "returned"));
    assert_eq!(e.dispatch.calls(), calls);
    assert!(e.topics.0.lock().expect("topics").is_empty());
}

#[tokio::test]
async fn what_never_reached_a_hub_or_is_finished_is_refused_before_dispatch() {
    let Some(e) = env().await else { return };
    e.dispatch.answers(200, json!({ "held_by": "hub" }));
    for (status, want) in [
        ("pending", "not_at_hub"),
        ("confirmed", "not_at_hub"),
        ("pickup_assigned", "not_at_hub"),
        ("picked_up", "not_at_hub"),
        ("delivered", "shipment_finished"),
        ("partial_delivery", "shipment_finished"),
        ("cancelled", "shipment_finished"),
        // Returned some other way: no stop of ours on the timeline.
        ("returned", "shipment_finished"),
    ] {
        let id = e.shipment(status).await;
        assert_eq!(code(&e.stop(id).await), (409, want), "{status}");
        assert_eq!(e.status(id).await, status);
        assert!(e.timeline(id).await.is_empty());
    }
    assert_eq!(e.dispatch.calls(), 0);
}

#[tokio::test]
async fn a_status_that_may_lag_is_left_for_dispatch_to_decide() {
    let Some(e) = env().await else { return };
    e.dispatch.answers(409, json!({ "error": { "code": "with_rider", "message": "A rider has it" } }));
    for status in ["out_for_delivery", "delivery_attempted", "failed", "in_transit", "piece_exception", "customs_hold"] {
        let id = e.shipment(status).await;
        let answer = e.stop(id).await;
        assert_eq!(code(&answer), (409, "with_rider"), "{status}");
        assert_eq!(answer.1["error"]["message"], "A rider has it");
        assert_eq!(e.status(id).await, status);
        assert!(e.timeline(id).await.is_empty());
    }
    let asked = e.dispatch.asked.lock().expect("asked").clone();
    assert_eq!(asked.len(), 6);
    assert!(asked.iter().all(|a| a.2["at_hub"] == false));
}

#[tokio::test]
async fn no_usable_answer_from_dispatch_is_503_and_writes_nothing() {
    let Some(e) = env().await else { return };
    let id = e.shipment("at_hub").await;
    let admin = token(e.tenant, e.user, "admin", None);
    let uri = format!("/v1/shipments/{id}/stop-and-return");

    for url in [None, Some("http://127.0.0.1:1".to_string())] {
        let app = app(&e.pool, Arc::clone(&e.topics), url);
        assert_eq!(send(&app, "POST", &uri, &admin, damaged()).await.0, 503);
    }
    for (status, body) in [
        (500, json!({ "error": { "code": "INTERNAL_SERVER_ERROR", "message": "x" } })),
        (401, json!({})),
        (404, json!({})),
        (409, json!({})),
        (200, json!({ "held_by": "nobody" })),
        (200, json!({})),
    ] {
        e.dispatch.answers(status, body.clone());
        assert_eq!(e.stop(id).await.0, 503, "{status} {body}");
    }
    // Slower than the four seconds it is given.
    *e.dispatch.answer.lock().expect("answer") = (200, json!({ "held_by": "hub" }).to_string(), 6);
    assert_eq!(e.stop(id).await.0, 503);

    assert_eq!(e.status(id).await, "at_hub");
    assert!(e.timeline(id).await.is_empty());
}

#[tokio::test]
async fn only_tenant_staff_who_may_reroute_can_stop_a_parcel() {
    let Some(e) = env().await else { return };
    let id = e.shipment("at_hub").await;
    e.dispatch.answers(200, json!({ "held_by": "hub" }));
    let store = Some(Uuid::new_v4());
    for (role, pid) in [
        ("merchant", None),
        ("customer", None),
        ("driver", None),
        ("driver", store),
        ("admin", store),
        ("partner", store),
        ("partner", None),
        ("store_manager", store),
    ] {
        let token = token(e.tenant, e.user, role, pid);
        assert_eq!(e.stop_with(id, &token, damaged()).await.0, 403, "{role} {pid:?}");
    }
    assert_eq!(e.dispatch.calls(), 0);
    assert_eq!(e.status(id).await, "at_hub");
}

#[tokio::test]
async fn another_tenants_shipment_is_not_found() {
    let Some(e) = env().await else { return };
    let id = e.shipment("at_hub").await;
    e.dispatch.answers(200, json!({ "held_by": "hub" }));
    let stranger = token(Uuid::new_v4(), e.user, "admin", None);
    for shipment in [id, Uuid::new_v4()] {
        assert_eq!(code(&e.stop_with(shipment, &stranger, damaged()).await), (404, "not_found"));
    }
    assert_eq!(e.dispatch.calls(), 0);
    assert_eq!(e.status(id).await, "at_hub");
}

#[tokio::test]
async fn the_reason_is_one_of_the_six_and_other_needs_a_note() {
    let Some(e) = env().await else { return };
    let id = e.shipment("at_hub").await;
    e.dispatch.answers(200, json!({ "held_by": "hub" }));
    let admin = token(e.tenant, e.user, "admin", None);
    for body in [
        json!({ "reason_code": "lost" }),
        json!({ "reason_code": "other" }),
        json!({ "reason_code": "other", "note": "   " }),
        json!({ "reason_code": "damaged", "note": "x".repeat(501) }),
    ] {
        assert_eq!(e.stop_with(id, &admin, body.clone()).await.0, 422, "{body}");
    }
    assert_eq!(e.dispatch.calls(), 0);
    let body = json!({ "reason_code": "customer_request" });
    assert_eq!(e.stop_with(id, &admin, body).await, ok("hub", "returned"));
    assert!(e.dispatch.asked.lock().expect("asked")[0].2["note"].is_null());
}

#[tokio::test]
async fn a_shipment_a_store_holds_cannot_be_rescheduled() {
    let Some(e) = env().await else { return };
    let id = e.shipment("delivery_attempted").await;
    sqlx::query(
        "INSERT INTO order_intake.store_jobs (tenant_id, shipment_id, job_id, job_status, parcel_status)
         VALUES ($1, $2, $3, 'at_store', 'received')",
    )
    .bind(e.tenant)
    .bind(id)
    .bind(Uuid::new_v4())
    .execute(&e.pool)
    .await
    .expect("store job");
    let admin = token(e.tenant, e.user, "admin", None);
    let uri = format!("/v1/shipments/{id}/reschedule");
    let body = json!({ "preferred_date": "2027-01-05", "reason": "ops" });

    let (status, answer) = send(&e.app, "POST", &uri, &admin, body.clone()).await;
    assert_eq!(status, 422, "{answer}");
    let message = answer["error"]["message"].as_str().unwrap_or("");
    assert!(message.contains("MicroHub has the parcel"), "{answer}");
    assert_eq!(e.status(id).await, "delivery_attempted");
    assert!(e.topics.0.lock().expect("topics").is_empty(), "nothing is published");

    // Once the store has handed it back, it reschedules as before.
    sqlx::query("UPDATE order_intake.store_jobs SET parcel_status = 'returned' WHERE shipment_id = $1")
        .bind(id)
        .execute(&e.pool)
        .await
        .expect("returned");
    let (status, answer) = send(&e.app, "POST", &uri, &admin, body).await;
    assert_eq!(status, 204, "{answer}");
    assert_eq!(e.status(id).await, "confirmed");
}
