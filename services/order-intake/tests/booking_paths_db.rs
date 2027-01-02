//! Bookings through the real router and the real repository. Both faults here
//! were invisible to tests with a fake one.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use axum::{body::Body, http::Request, Router};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool, Row};
use tower::ServiceExt as _;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::default_permissions_for_role};
use logisticos_order_intake::{
    api::http::{router, AppState},
    application::{
        commands::AddressInput,
        queries::ShipmentQueryService,
        services::shipment_service::{
            AddressNormalizer, EventPublisher, PaymentCapability, ShipmentRepository, ShipmentService,
        },
    },
    domain::value_objects::{
        customer_price::{DiscountRequest, Discounter, Discounts},
        home_move::HomeRates,
        AwbGenerator, AwbGeneratorError, ServiceType,
    },
    infrastructure::{db::PgShipmentRepository, http::PaymentsClient},
};
use logisticos_types::{
    awb::{Awb, ServiceCode, TenantCode},
    ShipmentId,
};

const JWT_SECRET: &str = "booking-paths-test";

/// Every payload published by any test in this file.
static PUBLISHED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

struct Silent;
impl EventPublisher for Silent {
    fn publish<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        payload: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        PUBLISHED.lock().expect("published").push(payload.to_owned());
        Box::pin(async { Ok(()) })
    }
}

/// Geocodes everything to Manila: a home move is priced on the distance.
struct Located;
impl AddressNormalizer for Located {
    fn normalize<'a>(
        &'a self,
        i: &'a AddressInput,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<logisticos_types::Address>> + Send + 'a>> {
        Box::pin(async move {
            Ok(logisticos_types::Address {
                line1: i.line1.clone(),
                line2: None,
                barangay: None,
                city: i.city.clone(),
                province: i.province.clone(),
                postal_code: i.postal_code.clone(),
                country_code: i.country_code.clone(),
                coordinates: Some(logisticos_types::Coordinates { lat: 14.6, lng: 121.0 }),
            })
        })
    }
}

/// Production numbers AWBs in Redis; one counter for the file is enough here.
struct Numbered;
#[async_trait::async_trait]
impl AwbGenerator for Numbered {
    async fn next_awb(&self, tenant: &TenantCode, service: ServiceCode) -> Result<Awb, AwbGeneratorError> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        Ok(Awb::generate(tenant, service, NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)))
    }
}

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

async fn app(pool: &PgPool) -> (Router, JwtService) {
    app_with(pool, None).await
}

async fn app_with(pool: &PgPool, discounter: Option<Arc<dyn Discounter>>) -> (Router, JwtService) {
    let payments = Router::new().route(
        "/v1/internal/payments/intents",
        axum::routing::post(|| async {
            axum::Json(json!({ "intent_id": Uuid::new_v4(), "checkout_url": "https://pay.test/x" }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { let _ = axum::serve(listener, payments).await; });

    let repo: Arc<dyn ShipmentRepository> = Arc::new(PgShipmentRepository { pool: pool.clone() });
    let mut svc = ShipmentService::new(
        Arc::clone(&repo),
        Arc::new(Silent),
        Arc::new(Located),
        Arc::new(Numbered),
        Some(PaymentCapability {
            client: Arc::new(PaymentsClient::new(&url)),
            quote_token_secret: "booking-paths-quote".into(),
            shipment_return_url_base: "https://portal.test".into(),
        }),
        None,
        Default::default(),
        Default::default(),
    )
    .with_home_rates(HomeRates { trip_cents: 22_000, ..HomeRates::default() });
    if let Some(discounter) = discounter {
        svc.discounter = discounter;
    }
    let state = AppState {
        svc: Arc::new(svc),
        query: Arc::new(ShipmentQueryService::new(repo)),
        jwt: Arc::new(JwtService::new(JWT_SECRET, 3600, 86400)),
        pool: pool.clone(),
        box_repo: std::sync::Arc::new(logisticos_order_intake::infrastructure::db::box_orders::PgBoxOrderRepository {
            pool: sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy pool"),
        }),
    };
    (router(state), JwtService::new(JWT_SECRET, 3600, 86400))
}

fn token(jwt: &JwtService, role: &str) -> String {
    let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        Uuid::new_v4(), Uuid::new_v4(), "test-tenant".into(), "starter".into(),
        format!("{role}@test.local"), vec![role.to_string()], permissions, 3600,
    );
    jwt.issue_access_token(claims).expect("token")
}

async fn call(app: &Router, token: &str, method: &str, uri: &str, body: Option<&Value>) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.map(Value::to_string).unwrap_or_default()))
        .expect("request");
    let resp = app.clone().oneshot(req).await.expect("response");
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn address(country: &str) -> Value {
    json!({ "line1": "1 Seed Street", "city": "Manila", "province": "Metro Manila",
            "postal_code": "1000", "country_code": country })
}

/// What today's app sends for an air box.
fn air_box(from: &str, to: &str) -> Value {
    json!({
        "customer_name": "Juan", "customer_phone": "+639171234567",
        "origin": address(from), "destination": address(to),
        "service_type": "express", "weight_grams": 80_000,
        "pieces": [
            { "weight_grams": 40_000, "length_cm": 60, "width_cm": 50, "height_cm": 50 },
            { "weight_grams": 40_000 },
        ],
        "declared_value_cents": 240_000,
    })
}

#[tokio::test]
async fn todays_app_can_book_an_air_box() {
    let Some(pool) = pool().await else { return };
    let (app, jwt) = app(&pool).await;
    for (from, to) in [("PH", "AE"), ("AE", "PH")] {
        let t = token(&jwt, "customer");
        let (status, created) = call(&app, &t, "POST", "/v1/shipments", Some(&air_box(from, to))).await;
        assert_eq!(status, 201, "{from}-{to}: {created}");
        assert_eq!(created["fee_cents"], 240_000, "{created}");
        let id = Uuid::parse_str(created["id"].as_str().expect("id")).expect("uuid");
        let row = sqlx::query(
            "SELECT service_type, booking_kind, piece_count, weight_grams, awb,
                    sla_due_at > created_at + INTERVAL '6 days' AS slow
               FROM order_intake.shipments WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("row");
        assert_eq!(row.get::<String, _>("service_type"), "express");
        assert_eq!(row.get::<String, _>("booking_kind"), "box");
        assert_eq!(row.get::<i16, _>("piece_count"), 2);
        assert!(row.get::<i32, _>("weight_grams") >= 80_000);
        // Air freight is not an express parcel due the next business day.
        assert!(row.get::<bool, _>("slow"));
        let pieces: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM order_intake.shipment_pieces WHERE shipment_id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("pieces");
        assert_eq!(pieces, 2);
        // Dispatch needs to know the booking crosses a border. The event is
        // published now, or held on the row until the booking is paid.
        let held: Option<Value> = sqlx::query_scalar(
            "SELECT pending_dispatch_events->'shipment_created' FROM order_intake.shipments WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("row");
        let event = held.unwrap_or_else(|| {
            PUBLISHED
                .lock()
                .expect("published")
                .iter()
                .filter_map(|p| serde_json::from_str::<Value>(p).ok())
                .find(|e| e["data"]["shipment_id"] == json!(id) && e["data"]["origin_address"].is_string())
                .expect("shipment.created")
        });
        assert_eq!(
            (&event["data"]["origin_country"], &event["data"]["destination_country"]),
            (&json!(from), &json!(to))
        );
    }
}

#[tokio::test]
async fn a_merchants_express_with_pieces_stays_refused() {
    let Some(pool) = pool().await else { return };
    let (app, jwt) = app(&pool).await;
    let t = token(&jwt, "merchant");
    let (status, body) = call(&app, &t, "POST", "/v1/shipments", Some(&air_box("PH", "AE"))).await;
    assert_eq!(status, 422, "{body}");
}

/// Every variant, by an exhaustive match: a new one does not compile until it
/// is added here, and then has to get past the database.
fn every_service_type() -> Vec<ServiceType> {
    std::iter::successors(Some(ServiceType::Standard), |s| match s {
        ServiceType::Standard => Some(ServiceType::Express),
        ServiceType::Express => Some(ServiceType::SameDay),
        ServiceType::SameDay => Some(ServiceType::Balikbayan),
        ServiceType::Balikbayan => Some(ServiceType::International),
        ServiceType::International => Some(ServiceType::HomeMove),
        ServiceType::HomeMove => Some(ServiceType::PackingDelivery),
        ServiceType::PackingDelivery => None,
    })
    .collect()
}

#[tokio::test]
async fn every_service_type_can_be_stored_and_read_back() {
    let Some(pool) = pool().await else { return };
    let (app, jwt) = app(&pool).await;
    let t = token(&jwt, "customer");
    let (status, created) = call(&app, &t, "POST", "/v1/shipments", Some(&air_box("PH", "AE"))).await;
    assert_eq!(status, 201, "{created}");
    let id = Uuid::parse_str(created["id"].as_str().expect("id")).expect("uuid");

    let repo = PgShipmentRepository { pool: pool.clone() };
    for service in every_service_type() {
        sqlx::query("UPDATE order_intake.shipments SET service_type = $2 WHERE id = $1")
            .bind(id)
            .bind(service.as_str())
            .execute(&pool)
            .await
            .unwrap_or_else(|e| panic!("{} cannot be stored: {e}", service.as_str()));
        let read = repo.find_by_id(&ShipmentId::from_uuid(id)).await.expect("read").expect("row");
        assert_eq!(read.service_type, service);
    }
}

#[tokio::test]
async fn a_home_move_can_be_booked_and_read_again() {
    let Some(pool) = pool().await else { return };
    let (app, jwt) = app(&pool).await;
    let t = token(&jwt, "customer");
    let quote = json!({
        "origin": address("PH"), "destination": address("PH"),
        "property": { "type": "apartment", "size": "Studio", "pickup_floor": 0, "pickup_has_lift": false,
                      "dropoff_floor": 0, "dropoff_has_lift": false },
        "items": [{ "room": "living", "item_key": "armchair", "qty": 2 }],
    });
    let (status, quoted) = call(&app, &t, "POST", "/v1/shipments/home/quote", Some(&quote)).await;
    assert!(status < 300, "quote {status}: {quoted}");
    let (status, slots) = call(&app, &t, "GET", "/v1/shipments/home/slots", None).await;
    assert_eq!(status, 200, "{slots}");
    // Well ahead, past any lead time.
    let move_at = slots["data"]["move"].as_array().and_then(|m| m.last()).expect("slot")["starts_at"].clone();

    let booking = json!({ "quote_token": quoted["quote_token"], "move_at": move_at, "contact_phone": "+639171234567" });
    let (status, booked) = call(&app, &t, "POST", "/v1/shipments/home", Some(&booking)).await;
    assert_eq!(status, 201, "{booked}");
    let id = booked["shipment"]["id"].as_str().expect("id");

    let (status, read) = call(&app, &t, "GET", &format!("/v1/shipments/{id}"), None).await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["service_type"], booked["shipment"]["service_type"], "{read}");
    let (status, home) = call(&app, &t, "GET", &format!("/v1/shipments/{id}/home"), None).await;
    assert_eq!(status, 200, "{home}");

    let row = sqlx::query(
        "SELECT service_type, booking_kind, fee_cents, pending_dispatch_events IS NOT NULL AS held
           FROM order_intake.shipments WHERE id = $1",
    )
    .bind(Uuid::parse_str(id).expect("uuid"))
    .fetch_one(&pool)
    .await
    .expect("row");
    assert_eq!(row.get::<String, _>("service_type"), "home_move");
    assert_eq!(row.get::<String, _>("booking_kind"), "move");
    assert_eq!(row.get::<Option<i64>, _>("fee_cents"), None);
    assert!(row.get::<bool, _>("held"));
}

/// Takes points on every spend, and counts.
#[derive(Default)]
struct Points {
    spends: AtomicUsize,
    releases: AtomicUsize,
}

#[async_trait::async_trait]
impl Discounter for Points {
    async fn price(&self, _: DiscountRequest<'_>) -> Option<Discounts> {
        Some(Discounts { tier_off_cents: 0, points_off_cents: 1_000, points_spent: 100 })
    }
    async fn spend(&self, req: DiscountRequest<'_>, _: Uuid) -> Option<Discounts> {
        self.spends.fetch_add(1, Ordering::SeqCst);
        self.price(req).await
    }
    async fn release(&self, _: Uuid) {
        self.releases.fetch_add(1, Ordering::SeqCst);
    }
}

fn tenant_of(jwt: &JwtService, token: &str) -> Uuid {
    jwt.validate_access_token(token).expect("claims").claims.tenant_id
}

async fn stored(pool: &PgPool, tenant: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM order_intake.shipments WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(pool)
        .await
        .expect("count")
}

#[tokio::test]
async fn a_failed_piece_insert_stores_nothing_and_gives_the_points_back_once() {
    let Some(pool) = pool().await else { return };
    let points = Arc::new(Points::default());
    let (app, jwt) = app_with(&pool, Some(points.clone())).await;
    let t = token(&jwt, "customer");
    let mut body = air_box("PH", "AE");
    body["redeem_points"] = json!(true);
    // Postgres refuses a NUL in text, so the second piece cannot be inserted.
    body["pieces"][1]["description"] = json!("a\u{0}b");
    let (status, out) = call(&app, &t, "POST", "/v1/shipments", Some(&body)).await;
    assert_eq!(status, 500, "{out}");
    assert_eq!(stored(&pool, tenant_of(&jwt, &t)).await, 0);
    assert_eq!(points.spends.load(Ordering::SeqCst), 1);
    assert_eq!(points.releases.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn pieces_that_would_weigh_nothing_are_refused_before_anything_is_spent() {
    let Some(pool) = pool().await else { return };
    let points = Arc::new(Points::default());
    let (app, jwt) = app_with(&pool, Some(points.clone())).await;
    let t = token(&jwt, "customer");

    let mut zero = air_box("PH", "AE");
    zero["pieces"] = json!([{ "weight_grams": 80_000 }, { "weight_grams": 0 }]);
    let mut crumbs = air_box("PH", "PH");
    crumbs["service_type"] = json!("standard");
    crumbs["weight_grams"] = json!(5);
    crumbs["piece_count"] = json!(6);
    crumbs.as_object_mut().expect("object").remove("pieces");
    for mut body in [zero, crumbs] {
        body["redeem_points"] = json!(true);
        let (status, out) = call(&app, &t, "POST", "/v1/shipments", Some(&body)).await;
        assert_eq!(status, 422, "{out}");
    }
    assert_eq!(stored(&pool, tenant_of(&jwt, &t)).await, 0);
    assert_eq!(points.spends.load(Ordering::SeqCst), 0);
}

/// A customer of an AED tenant, who can ask for a parcel quote.
fn aed_token(jwt: &JwtService) -> String {
    let permissions = default_permissions_for_role("customer").iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        Uuid::new_v4(), Uuid::new_v4(), "test-tenant".into(), "starter".into(),
        "aed@test.local".into(), vec!["customer".into()], permissions, 3600,
    )
    .with_currency(Some("AED".into()));
    jwt.issue_access_token(claims).expect("token")
}

fn parcel(weight_grams: u32) -> Value {
    json!({
        "customer_name": "Juan", "customer_phone": "+639171234567",
        "origin": address("AE"), "destination": address("AE"),
        "service_type": "standard", "weight_grams": weight_grams,
        "declared_value_cents": 240_000,
    })
}

/// Quote, then book `booking` with that quote.
async fn quoted(app: &Router, t: &str, quote: &Value, booking: &Value) -> (u16, Value) {
    let (status, q) = call(app, t, "POST", "/v1/shipments/quote", Some(quote)).await;
    assert_eq!(status, 200, "{q}");
    let mut booking = booking.clone();
    booking["quote_token"] = q["quote_token"].clone();
    call(app, t, "POST", "/v1/shipments", Some(&booking)).await
}

#[tokio::test]
async fn a_parcel_quote_books_only_the_pieces_it_priced() {
    let Some(pool) = pool().await else { return };
    let (app, jwt) = app(&pool).await;
    let t = aed_token(&jwt);
    let one_box = json!({ "service_type": "express", "weight_grams": 80_000, "pieces": [{ "weight_grams": 80_000 }] });
    let two = |a: u32, b: u32| {
        json!({ "service_type": "express", "weight_grams": 80_000,
                "pieces": [{ "weight_grams": a }, { "weight_grams": b }] })
    };
    let one_parcel = json!({ "service_type": "standard", "weight_grams": 1_500 });
    let mut ten = parcel(1_500);
    ten["piece_count"] = json!(10);
    // A count alone is quoted as a parcel, so within 70 kg and not for boxes.
    let by_count = json!({ "service_type": "express", "weight_grams": 60_000, "piece_count": 2 });
    let mut lighter = air_box("AE", "PH");
    lighter["weight_grams"] = json!(60_000);
    lighter["pieces"] = json!([{ "weight_grams": 30_000 }, { "weight_grams": 30_000 }]);
    for (quote, booking) in [
        (&by_count, lighter),
        // Another number of boxes, and other boxes of the same total.
        (&one_box, air_box("AE", "PH")),
        (&two(10_000, 70_000), air_box("AE", "PH")),
        (&one_parcel, ten),
    ] {
        let (status, out) = quoted(&app, &t, quote, &booking).await;
        assert_eq!(status, 422, "{out}");
        assert!(out["error"]["message"].as_str().is_some_and(|m| m.contains("get a new quote")), "{out}");
    }
    assert_eq!(stored(&pool, tenant_of(&jwt, &t)).await, 0);

    // Honest bookings, however each side says it.
    let mut uneven = air_box("AE", "PH");
    uneven["pieces"] = json!([{ "weight_grams": 70_000 }, { "weight_grams": 10_000 }]);
    let mut counted = parcel(1_500);
    counted["piece_count"] = json!(1);
    for (quote, booking) in [
        (&two(40_000, 40_000), air_box("AE", "PH")),
        (&two(10_000, 70_000), uneven),
        (&one_parcel, parcel(1_500)),
        (&one_parcel, counted),
    ] {
        let (status, out) = quoted(&app, &t, quote, &booking).await;
        assert_eq!(status, 201, "{quote}: {out}");
    }
}

/// What pod and payments read to collect a box's price at pickup.
#[tokio::test]
async fn the_billing_facts_name_the_price_the_kind_and_the_customer() {
    let Some(pool) = pool().await else { return };
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, "billing-facts-test");
    let (app, jwt) = app(&pool).await;
    let t = token(&jwt, "customer");
    let mut booking = air_box("PH", "AE");
    booking["customer_email"] = json!("juan@test.invalid");
    let (status, created) = call(&app, &t, "POST", "/v1/shipments", Some(&booking)).await;
    assert_eq!(status, 201, "{created}");
    let id = Uuid::parse_str(created["id"].as_str().expect("id")).expect("uuid");

    let facts = || async {
        let req = Request::builder()
            .uri(format!("/v1/internal/shipments/{id}/billing"))
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .body(Body::empty())
            .expect("request");
        let resp = app.clone().oneshot(req).await.expect("response");
        assert_eq!(resp.status().as_u16(), 200);
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        serde_json::from_slice::<Value>(&bytes).expect("json")
    };
    let body = facts().await;
    assert_eq!(body["booking_kind"], "box", "{body}");
    assert_eq!((&body["fee_cents"], &body["fee_currency"]), (&json!(240_000), &json!("PHP")), "{body}");
    assert_eq!(body["paid_online"], false);
    assert_eq!(body["booked_by_customer"], true);
    // `customer_name` on a shipment is the recipient: it is not the payer's.
    assert_eq!(body["booker_email"], "juan@test.invalid");
    assert!(body["booker_name"].is_null() && body["booker_phone"].is_null(), "{body}");
    assert!(body.get("customer_name").is_none() && body.get("customer_email").is_none(), "{body}");

    // Paid online, and a shipment with no stored price.
    sqlx::query(
        "UPDATE order_intake.shipments
            SET payment_status = 'paid', fee_cents = NULL, fee_currency = NULL, booking_kind = NULL,
                booked_by_customer = FALSE
          WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .expect("update");
    let body = facts().await;
    assert_eq!(body["paid_online"], true);
    assert!(body["fee_cents"].is_null() && body["fee_currency"].is_null() && body["booking_kind"].is_null(), "{body}");
    // Not a customer's booking: nothing is known of who booked it.
    assert!(body["booker_email"].is_null(), "{body}");
}

#[tokio::test]
async fn billing_names_the_partner_and_what_was_paid_by_card() {
    let Some(pool) = pool().await else { return };
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, "billing-facts-test");
    let (app, jwt) = app(&pool).await;
    let t = token(&jwt, "customer");
    let (status, created) = call(&app, &t, "POST", "/v1/shipments", Some(&air_box("PH", "AE"))).await;
    assert_eq!(status, 201, "{created}");
    let id = Uuid::parse_str(created["id"].as_str().expect("id")).expect("uuid");

    let facts = || async {
        let req = Request::builder()
            .uri(format!("/v1/internal/shipments/{id}/billing"))
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .body(Body::empty())
            .expect("request");
        let resp = app.clone().oneshot(req).await.expect("response");
        let bytes = resp.into_body().collect().await.expect("body").to_bytes();
        serde_json::from_slice::<Value>(&bytes).expect("json")
    };
    let body = facts().await;
    assert!(body["partner_carrier_id"].is_null() && body["paid_online_cents"].is_null(), "{body}");
    assert_eq!(body["points_off_cents"], 0, "{body}");

    // An amount is only paid once the payment is.
    let partner = Uuid::new_v4();
    for (payment, paid) in [("awaiting_payment", Value::Null), ("paid", json!(48_500))] {
        sqlx::query(
            r#"UPDATE order_intake.shipments
                SET partner_carrier_id = $2, booking_amount_cents = 48500, payment_status = $3,
                    fee_breakdown = '{"points_discount_cents": 450}'
              WHERE id = $1"#,
        )
        .bind(id)
        .bind(partner)
        .bind(payment)
        .execute(&pool)
        .await
        .expect("update");
        let body = facts().await;
        assert_eq!(body["partner_carrier_id"], json!(partner), "{body}");
        assert_eq!(body["paid_online_cents"], paid, "{payment}: {body}");
        assert_eq!(body["points_off_cents"], 450, "{payment}: {body}");
    }
}

/// An automation rule moves its own company's shipments and no other's.
#[tokio::test]
async fn an_internal_status_change_stays_inside_the_named_tenant() {
    let Some(pool) = pool().await else { return };
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, "billing-facts-test");
    let (app, jwt) = app(&pool).await;
    let t = token(&jwt, "customer");
    let (status, created) = call(&app, &t, "POST", "/v1/shipments", Some(&air_box("PH", "AE"))).await;
    assert_eq!(status, 201, "{created}");
    let id = Uuid::parse_str(created["id"].as_str().expect("id")).expect("uuid");

    for (tenant, answer, stored) in [(Uuid::new_v4(), 404, "pending"), (tenant_of(&jwt, &t), 204, "at_hub")] {
        let req = Request::builder()
            .method("PUT")
            .uri(format!("/v1/internal/shipments/{id}/status"))
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .header("content-type", "application/json")
            .body(Body::from(json!({ "tenant_id": tenant, "status": "at_hub", "reason": "rule" }).to_string()))
            .expect("request");
        let resp = app.clone().oneshot(req).await.expect("response");
        assert_eq!(resp.status().as_u16(), answer);
        let now: String = sqlx::query_scalar("SELECT status FROM order_intake.shipments WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("status");
        assert_eq!(now, stored);
    }
}

/// connectors repeats an order whose answer it never saw.
#[tokio::test]
async fn a_shop_order_sent_twice_under_one_key_is_one_shipment() {
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, "billing-facts-test");
    let Some(pool) = pool().await else { return };
    let (app, _) = app(&pool).await;
    let tenant = Uuid::new_v4();
    let address = json!({ "line1": "1 Test Street", "city": "Makati", "province": "Metro Manila",
                          "postal_code": "1200", "country_code": "PH" });
    let key = format!("shop-order:{}", Uuid::new_v4());
    let send = |key: Option<String>| {
        let body = json!({
            "tenant_id": tenant, "merchant_id": Uuid::new_v4(), "tenant_slug": "demo",
            "source_platform": "woocommerce", "external_order_id": "1", "idempotency_key": key,
            "customer_name": "Test Buyer", "customer_phone": "+639170000000",
            "origin": address, "destination": address, "service_type": "standard", "weight_grams": 500
        });
        let app = app.clone();
        async move {
            let request = Request::builder().method("POST").uri("/v1/internal/shipments")
                .header("content-type", "application/json")
                .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
                .body(Body::from(body.to_string())).expect("request");
            let response = app.oneshot(request).await.expect("response");
            assert_eq!(response.status().as_u16(), 201);
            let bytes = response.into_body().collect().await.expect("body").to_bytes();
            serde_json::from_slice::<Value>(&bytes).expect("json")["awb"].clone()
        }
    };
    let first = send(Some(key.clone())).await;
    assert_eq!(send(Some(key)).await, first);
    assert_eq!(stored(&pool, tenant).await, 1);
    // A caller that sends none, as before this field existed.
    assert_ne!(send(None).await, first);
    assert_eq!(stored(&pool, tenant).await, 2);
}
