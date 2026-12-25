//! Paying for a box at pickup, through the real routes and the real tables.
//!
//! Needs Postgres with the pod migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

mod common;

use std::sync::Arc;

use async_trait::async_trait;
use axum::{body::Body, http::Request, Router};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower::ServiceExt as _;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService};
use logisticos_pod::api::http::{router, AppState};
use logisticos_pod::application::services::PodService;
use logisticos_pod::domain::repositories::{
    PickupDue, ShipmentBillingContext, ShipmentBillingContextSource, ShipmentNotFound,
};
use logisticos_pod::domain::value_objects::delivery_pin::DeliveryPinPolicy;
use logisticos_pod::infrastructure::db::{
    PgOtpRepository, PgPickupRepository, PgPodRepository, PgTelemetryRepository,
};
use logisticos_pod::infrastructure::external::sms::NoOpSmsAdapter;
use logisticos_pod::infrastructure::external::storage::{PresignedUpload, StorageAdapter};

const SECRET: &str = "box-payment-test-secret-0123456789ab";

struct NoStorage;

#[async_trait]
impl StorageAdapter for NoStorage {
    async fn presign_upload(&self, key: &str, _ct: &str, _ttl: u32) -> anyhow::Result<PresignedUpload> {
        Ok(PresignedUpload { url: format!("https://s3.test/{key}"), headers: Default::default() })
    }
    async fn presign_download(&self, key: &str, _ttl: u32) -> anyhow::Result<String> {
        Ok(format!("https://s3.test/dl/{key}"))
    }
    async fn object_exists(&self, _key: &str) -> anyhow::Result<bool> { Ok(true) }
    async fn delete(&self, _key: &str) -> anyhow::Result<()> { Ok(()) }
}

/// order-intake: every shipment of `tenant` is what this says.
#[derive(Clone)]
struct Booking {
    tenant: Uuid,
    service: &'static str,
    due: Option<PickupDue>,
    down: bool,
}

#[async_trait]
impl ShipmentBillingContextSource for Booking {
    async fn fetch(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<ShipmentBillingContext> {
        if self.down {
            anyhow::bail!("order-intake unreachable");
        }
        if tenant_id != self.tenant {
            return Err(anyhow::Error::new(ShipmentNotFound(shipment_id)));
        }
        Ok(ShipmentBillingContext {
            service_code: self.service.into(),
            declared_value_cents: None,
            customer_phone: None,
            merchant_id: None,
            due: self.due.clone(),
        })
    }
}

fn due(cents: i64, paid_online: bool) -> Option<PickupDue> {
    Some(PickupDue { cents, currency: "PHP".into(), paid_online })
}

fn booking(service: &'static str, due: Option<PickupDue>) -> Booking {
    Booking { tenant: Uuid::new_v4(), service, due, down: false }
}

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set; these tests must not be skipped here."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

struct App {
    router: Router,
    token: String,
    pool: PgPool,
}

fn app(pool: &PgPool, booking: &Booking, required: bool) -> App {
    let service = PodService::new(
        Arc::new(PgPodRepository::new(pool.clone())),
        Arc::new(PgOtpRepository::new(pool.clone())),
        Arc::new(PgPickupRepository::new(pool.clone())),
        Arc::new(PgTelemetryRepository::new(pool.clone())),
        Arc::new(NoStorage),
        Arc::new(NoStorage),
        Arc::new(NoOpSmsAdapter),
        Some(Arc::new(booking.clone())),
        DeliveryPinPolicy::default(),
    )
    .requiring_box_payment(required)
    .checking_job_holder(Some(Arc::new(common::Holds)), Default::default());
    let jwt = Arc::new(JwtService::new(SECRET, 3600, 86_400));
    let claims = Claims::new(
        Uuid::new_v4(), booking.tenant, "demo".into(), "growth".into(), "d@test.invalid".into(),
        vec!["driver".into()], vec![], 3600,
    );
    let token = jwt.issue_access_token(claims).expect("token");
    let router = router(Arc::new(AppState { pod_service: Arc::new(service), jwt }));
    App { router, token, pool: pool.clone() }
}

impl App {
    async fn call(&self, method: &str, uri: &str, body: Value) -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {}", self.token))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request");
        let response = self.router.clone().oneshot(request).await.expect("response");
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn initiate(&self) -> (String, Uuid) {
        let shipment = Uuid::new_v4();
        (self.open(shipment).await, shipment)
    }

    async fn open(&self, shipment: Uuid) -> String {
        let (status, body) = self
            .call("POST", "/v1/pops", json!({
                "shipment_id": shipment, "task_id": Uuid::new_v4(),
                "capture_lat": 14.5995, "capture_lng": 120.9842,
                "pickup_lat": 14.5995, "pickup_lng": 120.9842,
            }))
            .await;
        assert_eq!(status, 200, "{body}");
        body["data"]["pop_id"].as_str().expect("pop").to_owned()
    }

    async fn submit(&self, pop: &str, cash: Option<i64>) -> (u16, Value) {
        let mut body = json!({ "pop_id": pop, "scanned_barcode": "CM-1" });
        if let Some(c) = cash {
            body["cash_collected_cents"] = c.into();
        }
        self.call("PUT", &format!("/v1/pops/{pop}/submit"), body).await
    }

    /// The status, and the `pickup.captured` data that will be published.
    async fn stored(&self, pop: &str) -> (String, Option<Value>) {
        let id = Uuid::parse_str(pop).expect("uuid");
        let status: String = sqlx::query_scalar("SELECT status FROM pod.proofs_of_pickup WHERE id = $1")
            .bind(id).fetch_one(&self.pool).await.expect("pop");
        let event: Option<String> =
            sqlx::query_scalar("SELECT payload FROM pod.event_outbox WHERE payload LIKE '%' || $1 || '%'")
                .bind(pop).fetch_optional(&self.pool).await.expect("outbox");
        (status, event.map(|e| serde_json::from_str::<Value>(&e).expect("json")["data"].clone()))
    }
}

#[tokio::test]
async fn a_driver_reads_what_to_collect() {
    let Some(pool) = pool().await else { return };
    for (b, required, want) in [
        (booking("express", due(50_000, false)), true,
         json!({ "due_cents": 50_000, "currency": "PHP", "paid_online": false, "required": true })),
        (booking("balikbayan", due(0, true)), false,
         json!({ "due_cents": 0, "currency": "PHP", "paid_online": true, "required": false })),
        // An order-intake that does not say yet.
        (booking("balikbayan", None), true,
         json!({ "due_cents": null, "currency": "PHP", "paid_online": false, "required": true })),
    ] {
        let app = app(&pool, &b, required);
        let shipment = Uuid::new_v4();
        let (status, body) =
            app.call("GET", &format!("/v1/pod/pickup-payment?shipment_id={shipment}"), Value::Null).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["data"], want);
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pod.proofs_of_pickup WHERE shipment_id = $1")
            .bind(shipment).fetch_one(&pool).await.expect("count");
        assert_eq!(stored, 0, "reading stores nothing");
    }
}

#[tokio::test]
async fn another_tenants_payment_is_not_found_and_an_outage_is_503() {
    let Some(pool) = pool().await else { return };
    let owner = booking("express", due(50_000, false));
    // The token is another tenant's.
    let mut app = app(&pool, &owner, true);
    let jwt = JwtService::new(SECRET, 3600, 86_400);
    app.token = jwt
        .issue_access_token(Claims::new(
            Uuid::new_v4(), Uuid::new_v4(), "other".into(), "growth".into(), "o@test.invalid".into(),
            vec!["driver".into()], vec![], 3600,
        ))
        .expect("token");
    let uri = format!("/v1/pod/pickup-payment?shipment_id={}", Uuid::new_v4());
    let (status, body) = app.call("GET", &uri, Value::Null).await;
    assert_eq!(status, 404, "{body}");

    let down = Booking { down: true, ..owner };
    let (status, body) = self::app(&pool, &down, true).call("GET", &uri, Value::Null).await;
    assert_eq!(status, 503, "{body}");

    app.token = "nonsense".into();
    assert_eq!(app.call("GET", &uri, Value::Null).await.0, 401);
}

#[tokio::test]
async fn an_unpaid_box_cannot_be_picked_up_once_payment_is_required() {
    let Some(pool) = pool().await else { return };
    // An air box is booked as express.
    let app = app(&pool, &booking("express", due(50_000, false)), true);
    let (pop, _) = app.initiate().await;

    let (status, body) = app.submit(&pop, None).await;
    assert_eq!((status, body["error"]["code"].as_str()), (422, Some("BOX_NOT_PAID")), "{body}");
    for wrong in [0, 49_999, 50_001] {
        let (status, body) = app.submit(&pop, Some(wrong)).await;
        assert_eq!((status, body["error"]["code"].as_str()), (422, Some("VALIDATION_ERROR")), "{body}");
    }
    assert_eq!(app.stored(&pop).await, ("draft".into(), None));

    let (status, body) = app.submit(&pop, Some(50_000)).await;
    assert_eq!(status, 200, "{body}");
    let (state, event) = app.stored(&pop).await;
    let event = event.expect("event");
    assert_eq!(state, "submitted");
    assert_eq!(event["cash_collected_cents"], 50_000);
    assert_eq!((&event["due_cents"], &event["due_currency"]), (&json!(50_000), &json!("PHP")));

    // Replayed, with and without the cash: the same answer as before this rule.
    for cash in [Some(50_000), None] {
        let (status, body) = app.submit(&pop, cash).await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["message"], "Business rule violation: POP has already been submitted");
    }
}

#[tokio::test]
async fn until_it_is_required_a_pickup_without_cash_is_accepted() {
    let Some(pool) = pool().await else { return };
    let app = app(&pool, &booking("balikbayan", due(50_000, false)), false);
    let (pop, _) = app.initiate().await;
    // A wrong amount is still refused.
    assert_eq!(app.submit(&pop, Some(1)).await.0, 422);
    let (status, body) = app.submit(&pop, None).await;
    assert_eq!(status, 200, "{body}");
    assert!(app.stored(&pop).await.1.expect("event")["cash_collected_cents"].is_null());
}

#[tokio::test]
async fn nothing_due_or_not_known_keeps_todays_rules() {
    let Some(pool) = pool().await else { return };
    for (due, required) in [(due(0, false), true), (None, false)] {
        let balikbayan = app(&pool, &booking("balikbayan", due.clone()), required);
        let (pop, _) = balikbayan.initiate().await;
        assert_eq!(balikbayan.submit(&pop, Some(1_234)).await.0, 200);

        let express = app(&pool, &booking("express", due), required);
        let (pop, _) = express.initiate().await;
        assert_eq!(express.submit(&pop, Some(1_234)).await.0, 422);
        assert_eq!(express.submit(&pop, None).await.0, 200);
    }
}

#[tokio::test]
async fn a_box_paid_by_card_takes_no_cash() {
    let Some(pool) = pool().await else { return };
    let app = app(&pool, &booking("balikbayan", due(0, true)), true);
    let (pop, _) = app.initiate().await;
    let (status, body) = app.submit(&pop, Some(50_000)).await;
    assert_eq!((status, body["error"]["code"].as_str()), (422, Some("VALIDATION_ERROR")), "{body}");
    assert_eq!(app.stored(&pop).await, ("draft".into(), None));

    let (status, body) = app.submit(&pop, None).await;
    assert_eq!(status, 200, "{body}");
    assert!(app.stored(&pop).await.1.expect("event")["cash_collected_cents"].is_null());
}

/// Opened before the amount was stored, or while order-intake did not say it.
#[tokio::test]
async fn a_required_payment_is_looked_up_again_for_a_pickup_that_lacks_it() {
    let Some(pool) = pool().await else { return };
    let unknown = booking("express", None);
    let before = app(&pool, &unknown, true);
    let (pop, _) = before.initiate().await;

    for cash in [None, Some(50_000)] {
        let (status, body) = before.submit(&pop, cash).await;
        assert_eq!(status, 503, "{body}");
    }
    assert_eq!(before.stored(&pop).await, ("draft".into(), None));

    let mut after = app(&pool, &Booking { due: due(50_000, false), ..unknown }, true);
    after.token = before.token.clone();
    assert_eq!(after.submit(&pop, None).await.1["error"]["code"], "BOX_NOT_PAID");
    let (status, body) = after.submit(&pop, Some(50_000)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(after.stored(&pop).await.1.expect("event")["due_cents"], 50_000);
}

#[tokio::test]
async fn opening_the_pickup_again_refreshes_what_is_due() {
    let Some(pool) = pool().await else { return };
    let owed = booking("express", due(50_000, false));
    let first = app(&pool, &owed, true);
    let (pop, shipment) = first.initiate().await;

    let mut paid = app(&pool, &Booking { due: due(0, true), ..owed }, true);
    paid.token = first.token.clone();
    assert_eq!(paid.open(shipment).await, pop);
    let stored: (Option<i64>, Option<String>) =
        sqlx::query_as("SELECT due_cents, due_currency FROM pod.proofs_of_pickup WHERE id = $1")
            .bind(Uuid::parse_str(&pop).expect("uuid"))
            .fetch_one(&pool)
            .await
            .expect("pop");
    assert_eq!(stored, (Some(0), Some("PHP".into())));
    let (status, body) = paid.submit(&pop, None).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn the_migration_runs_twice() {
    let Some(pool) = pool().await else { return };
    sqlx::raw_sql(include_str!("../migrations/0013_pop_amount_due.sql"))
        .execute(&pool)
        .await
        .expect("second run");
}
