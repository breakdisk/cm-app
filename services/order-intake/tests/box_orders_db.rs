//! Box orders against a real database: the claim, the scoping, the state the
//! listing filters on and the re-pricing are all SQL.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::{body::Body, http::Request, Router};
use chrono::{Duration, Utc};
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
        services::shipment_service::{AddressNormalizer, EventPublisher, ShipmentRepository, ShipmentService},
    },
    domain::value_objects::{
        box_offer::{
            BoxOffer, BoxOfferQuery, BoxOffers, BoxPricer, BoxPricerError, BoxSizeInfo, BoxSizes, PackingExtra,
            PackingOffers, PackingPartner, PackingQuery, PackingSize,
        },
        customer_price::PriceRow,
        AwbGenerator, AwbGeneratorError,
    },
    infrastructure::db::{box_orders::PgBoxOrderRepository, PgShipmentRepository},
};
use logisticos_types::awb::{Awb, ServiceCode, TenantCode};

const JWT_SECRET: &str = "box-orders-test";
const INTERNAL_SECRET: &str = "box-orders-test-internal";
const CARRIER: Uuid = Uuid::from_u128(0xC1);
const RIVAL: Uuid = Uuid::from_u128(0xC2);
const ORIGIN: &str = "UAE - Dubai";

struct Silent;
impl EventPublisher for Silent {
    fn publish<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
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

/// Other test files share the database, so numbers are random.
struct Numbered;
#[async_trait]
impl AwbGenerator for Numbered {
    async fn next_awb(&self, tenant: &TenantCode, service: ServiceCode) -> Result<Awb, AwbGeneratorError> {
        Ok(Awb::generate(tenant, service, Uuid::new_v4().as_u128() as u32 % 9_000_000 + 1))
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

/// Carrier: one partner selling packing, sea freight 10 000 a box.
struct Carriers {
    packing_version: Mutex<i32>,
    /// Set: packing is refunded in part (jumbo 300), not taken off.
    refunding: Mutex<bool>,
    asked: Mutex<Vec<Value>>,
}

fn packing_partner(version: i32) -> PackingPartner {
    PackingPartner {
        carrier_id: CARRIER,
        carrier_name: "Atlas".into(),
        rate_version: version,
        currency: "PHP".into(),
        origin_name: ORIGIN.into(),
        transit_days: "18-28".into(),
        taken_off_shipping: true,
        delivery_fee_cents: 500,
        sizes: vec![PackingSize { id: "jumbo".into(), name: "Jumbo".into(), box_cents: 1_000, shipping_from_cents: 9_000, ..Default::default() }],
        extras: vec![PackingExtra { id: "tape".into(), name: "Tape".into(), description: Value::Null, unit_cents: 101 }],
        card_available: false,
    }
}

#[async_trait]
impl BoxPricer for Carriers {
    async fn offers(&self, q: &BoxOfferQuery) -> Result<BoxOffers, BoxPricerError> {
        self.asked.lock().unwrap().push(serde_json::to_value(q).expect("query"));
        let per_box = |size: &Option<String>| if size.as_deref() == Some("xl") { 8_000 } else { 10_000 };
        let total: i64 = q.boxes.iter().map(|b| per_box(&b.size_id)).sum();
        Ok(BoxOffers {
            has_rates: true,
            reason: None,
            offers: vec![BoxOffer {
                carrier_id: CARRIER,
                carrier_name: "Atlas".into(),
                origin_name: ORIGIN.into(),
                rate_version: q.rate_version.unwrap_or(9),
                member_discounts: false,
                currency: q.currency.clone(),
                transit_days: "18-28".into(),
                total_cents: total,
                rows: vec![PriceRow { label: "Sea freight".into(), note: String::new(), amount_cents: total }],
            }],
        })
    }
    async fn packing_offers(&self, q: &PackingQuery) -> Result<PackingOffers, BoxPricerError> {
        let version = *self.packing_version.lock().unwrap();
        let partners = if q.carrier_id.is_none_or(|c| c == CARRIER) { vec![packing_partner(version)] } else { vec![] };
        let mut partners = partners;
        if *self.refunding.lock().unwrap() {
            for p in &mut partners {
                p.taken_off_shipping = false;
                p.sizes[0].refund_cents = 300;
            }
        }
        Ok(PackingOffers { partners })
    }
    async fn box_sizes(&self, _: Uuid, _: Uuid, _: Option<i32>, _: bool) -> Result<BoxSizes, BoxPricerError> {
        let size = |id: &str| BoxSizeInfo { id: id.into(), name: id.into(), dimensions: Value::Null, max_weight_kg: 50.0 };
        Ok(BoxSizes { sizes: vec![size("jumbo"), size("xl")], carrier_name: Some("Atlas".into()) })
    }
}

struct Ctx {
    pool: PgPool,
    app: Router,
    jwt: JwtService,
    /// One company per test.
    tenant: Uuid,
    carriers: Arc<Carriers>,
}

async fn ctx() -> Option<Ctx> {
    let pool = pool().await?;
    // Safe to run twice; CI has run it once already.
    sqlx::raw_sql(include_str!("../migrations/0033_box_orders.sql")).execute(&pool).await.expect("second run");
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL_SECRET);
    let repo: Arc<dyn ShipmentRepository> = Arc::new(PgShipmentRepository { pool: pool.clone() });
    let mut svc = ShipmentService::new(
        Arc::clone(&repo),
        Arc::new(Silent),
        Arc::new(Located),
        Arc::new(Numbered),
        None,
        None,
        Default::default(),
        Default::default(),
    );
    let carriers = Arc::new(Carriers { packing_version: Mutex::new(3), refunding: Default::default(), asked: Default::default() });
    svc.box_pricer = Arc::clone(&carriers) as Arc<dyn BoxPricer>;
    let state = AppState {
        svc: Arc::new(svc),
        query: Arc::new(ShipmentQueryService::new(repo)),
        jwt: Arc::new(JwtService::new(JWT_SECRET, 3600, 86400)),
        pool: pool.clone(),
        box_repo: Arc::new(PgBoxOrderRepository { pool: pool.clone() }),
    };
    Some(Ctx { pool, app: router(state), jwt: JwtService::new(JWT_SECRET, 3600, 86400), tenant: Uuid::new_v4(), carriers })
}

fn token(c: &Ctx, role: &str, user: Uuid, pid: Option<Uuid>) -> String {
    let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        user, c.tenant, "test-tenant".into(), "starter".into(), format!("{role}@test.local"),
        vec![role.to_string()], permissions, 3600,
    )
    .with_partner(pid);
    c.jwt.issue_access_token(claims).expect("token")
}

async fn send(c: &Ctx, token: &str, method: &str, uri: &str, body: &Value) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header(logisticos_auth::internal::HEADER, INTERNAL_SECRET)
        .header("content-type", "application/json")
        .body(Body::from(if method == "GET" { String::new() } else { body.to_string() }))
        .expect("request");
    let resp = c.app.clone().oneshot(req).await.expect("response");
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}
fn address(country: &str, city: &str) -> Value {
    json!({ "line1": "12 Sample Street", "city": city, "province": city, "postal_code": "1000", "country_code": country })
}

fn today(offset_days: i64) -> String {
    (logisticos_order_intake::domain::value_objects::box_order::local_day(Utc::now(), "AE")
        + Duration::days(offset_days))
    .to_string()
}

/// Two jumbo boxes and one tape: 2 000 + 101, plus 500 delivery.
fn order_body(key: &str) -> Value {
    json!({
        "carrier_id": CARRIER, "origin_name": ORIGIN, "currency": "PHP", "rate_version": 3,
        "has_packing": true, "boxes": [{ "size_id": "jumbo", "count": 2 }], "extras": [{ "id": "tape", "qty": 1 }],
        "visit_on": today(1), "address": address("AE", "Dubai"),
        "customer_name": "Sample Sender", "customer_phone": "+971 50 000 0001", "customer_email": "sender@test.local",
        "expected_total_cents": 2_601, "idempotency_key": key,
    })
}

async fn ordered(c: &Ctx, token: &str, key: &str) -> Value {
    let (status, order) = send(c, token, "POST", "/v1/box-orders", &order_body(key)).await;
    assert_eq!(status, 201, "{order}");
    order
}

async fn set_status(c: &Ctx, shipment_id: &Value, status: &str) {
    let id: Uuid = shipment_id.as_str().expect("id").parse().expect("uuid");
    sqlx::query("UPDATE order_intake.shipments SET status = $2 WHERE id = $1")
        .bind(id)
        .bind(status)
        .execute(&c.pool)
        .await
        .expect("status");
}

fn ready_body(order: &Value, boxes: &[usize], key: &str) -> Value {
    let ids: Vec<&Value> = boxes.iter().map(|&i| &order["boxes"][i]["id"]).collect();
    json!({
        "box_ids": ids, "freight_mode": "sea", "visit_on": today(2),
        "recipient_name": "Sample Recipient", "recipient_phone": "+639170000001",
        "destination": address("PH", "Cebu City"), "weights_grams": vec![20_000; boxes.len()],
        "description": "Clothes", "expected_fee_cents": 20_000, "idempotency_key": key,
    })
}

fn url(order: &Value, tail: &str) -> String {
    format!("/v1/box-orders/{}{tail}", order["id"].as_str().expect("id"))
}

async fn listed(c: &Ctx, token: &str, query: &str) -> i64 {
    let (status, list) = send(c, token, "GET", &format!("/v1/box-orders{query}"), &Value::Null).await;
    assert_eq!(status, 200, "{list}");
    list["total"].as_i64().expect("total")
}

/// Shipments of the company that are not the packing visit.
async fn box_shipments(c: &Ctx) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM order_intake.shipments WHERE tenant_id = $1 AND service_type <> 'packing_delivery'",
    )
    .bind(c.tenant)
    .fetch_one(&c.pool)
    .await
    .expect("count")
}

/// Pressed twice at once, with two keys: one goes through.
async fn race(c: &Ctx, token: &str, order: &Value, keys: [&str; 2]) -> Value {
    let uri = url(order, "/ready");
    let (a, b) = (ready_body(order, &[0], keys[0]), ready_body(order, &[0], keys[1]));
    let (first, second) = tokio::join!(send(c, token, "POST", &uri, &a), send(c, token, "POST", &uri, &b));
    let mut statuses = [first.0, second.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409], "{first:?} {second:?}");
    if first.0 == 201 { first.1 } else { second.1 }
}

#[tokio::test]
async fn one_box_is_one_shipment_until_that_shipment_is_cancelled() {
    let Some(c) = ctx().await else { return };
    let user = Uuid::new_v4();
    let t = token(&c, "customer", user, None);
    let order = ordered(&c, &t, "k1").await;
    assert_eq!(order["state"], "packing_ordered", "{order}");
    assert_eq!(listed(&c, &t, "?state=packing_ordered").await, 1);
    set_status(&c, &order["packing"]["shipment_id"], "delivered").await;
    assert_eq!(listed(&c, &t, "?state=with_customer").await, 1);

    let sent = race(&c, &t, &order, ["a", "b"]).await;
    let (status, rest) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[1], "c")).await;
    assert_eq!(status, 201, "{rest}");
    assert_eq!((listed(&c, &t, "?state=shipped").await, box_shipments(&c).await), (1, 2));

    set_status(&c, &sent["id"], "cancelled").await;
    let (_, open) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    assert_eq!(
        (&open["state"], &open["boxes"][0]["shipment_id"], &open["boxes"][0]["tracking_number"]),
        (&json!("with_customer"), &Value::Null, &Value::Null),
        "{open}"
    );
    assert_eq!(open["boxes"][0]["credit_cents"], 1_051);
    assert_eq!((listed(&c, &t, "?state=with_customer").await, listed(&c, &t, "?state=shipped").await), (1, 0));

    let again = race(&c, &t, &order, ["d", "e"]).await;
    assert_ne!(again["id"], sent["id"]);
    assert_eq!(again["fee_cents"], 8_949, "{again}");
    assert_eq!((listed(&c, &t, "?state=shipped").await, box_shipments(&c).await), (1, 3));
}

#[tokio::test]
async fn the_listing_is_the_callers_own() {
    let Some(c) = ctx().await else { return };
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    // The same key is the same order.
    assert_eq!(ordered(&c, &t, "k1").await["id"], order["id"]);
    let own = token(&c, "partner", Uuid::new_v4(), Some(CARRIER));
    let rival = token(&c, "partner", Uuid::new_v4(), Some(RIVAL));
    let stranger = token(&c, "customer", Uuid::new_v4(), None);
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    for (token, total) in [(&t, 1), (&own, 1), (&admin, 1), (&rival, 0), (&stranger, 0)] {
        assert_eq!(listed(&c, token, "?phone=%2B971500000001").await, total);
    }
    // Staff may narrow to one partner; a partner's own claim wins.
    for (token, named, total) in [(&admin, CARRIER, 1), (&admin, RIVAL, 0), (&own, RIVAL, 1), (&rival, CARRIER, 0)] {
        assert_eq!(listed(&c, token, &format!("?carrier_id={named}")).await, total);
    }
    let (status, _) = send(&c, &rival, "GET", &url(&order, ""), &Value::Null).await;
    assert_eq!(status, 404);
    let (status, cancelled) = send(&c, &t, "POST", &url(&order, "/cancel"), &json!({})).await;
    assert_eq!((status, &cancelled["state"]), (200, &json!("cancelled")), "{cancelled}");
    assert_eq!(listed(&c, &t, "?state=cancelled").await, 1);
}

#[tokio::test]
async fn a_new_size_is_stored_with_its_timeline_row_once() {
    let Some(c) = ctx().await else { return };
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order["packing"]["shipment_id"], "delivered").await;
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0], "a")).await;
    assert_eq!(status, 201, "{sent}");
    let id: Uuid = sent["id"].as_str().expect("id").parse().expect("uuid");

    let price = format!("/v1/internal/shipments/{id}/box-price");
    // XL is 8 000 at sea, less the box's 1 051 of packing.
    let body = json!({ "size_ids": ["xl"], "agreed_total_cents": 6_949, "actor_id": Uuid::new_v4() });
    for _ in 0..2 {
        let (status, answer) = send(&c, &t, "POST", &price, &body).await;
        assert_eq!((status, &answer["total_cents"]), (200, &json!(6_949)), "{answer}");
    }
    let row = sqlx::query("SELECT fee_cents, fee_breakdown FROM order_intake.shipments WHERE id = $1")
        .bind(id)
        .fetch_one(&c.pool)
        .await
        .expect("row");
    assert_eq!(row.get::<i64, _>("fee_cents"), 6_949);
    assert_eq!(row.get::<Value, _>("fee_breakdown")["size_ids"], json!(["xl"]));
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT metadata FROM order_intake.shipment_events WHERE shipment_id = $1 AND event_type = 'box_repriced'",
    )
    .bind(id)
    .fetch_all(&c.pool)
    .await
    .expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["old_total_cents"], 8_949);

    set_status(&c, &sent["id"], "picked_up").await;
    let (status, answer) = send(&c, &t, "POST", &price, &body).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("NOT_REPRICEABLE")), "{answer}");
}

#[tokio::test]
async fn one_key_is_for_one_set_of_boxes() {
    let Some(c) = ctx().await else { return };
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order["packing"]["shipment_id"], "delivered").await;
    let uri = url(&order, "/ready");
    let (a, b) = (ready_body(&order, &[0], "r"), ready_body(&order, &[1], "r"));
    let (first, second) = tokio::join!(send(&c, &t, "POST", &uri, &a), send(&c, &t, "POST", &uri, &b));
    assert_eq!(box_shipments(&c).await, 1, "{first:?} {second:?}");
    let (_, after) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    let sent = after["boxes"].as_array().expect("boxes").iter().filter(|b| !b["shipment_id"].is_null()).count();
    assert_eq!((sent, &after["state"]), (1, &json!("with_customer")), "{after}");
}

/// A request for one box still runs; the same key with two is another request.
#[tokio::test]
async fn a_key_held_in_part_is_refused() {
    let Some(c) = ctx().await else { return };
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order["packing"]["shipment_id"], "delivered").await;
    let box_id: Uuid = order["boxes"][0]["id"].as_str().expect("id").parse().expect("uuid");
    sqlx::query("UPDATE order_intake.box_order_boxes SET claimed_by = $2, claimed_at = NOW() WHERE id = $1")
        .bind(box_id)
        .bind(format!("box:{}:r", order["id"].as_str().expect("id")))
        .execute(&c.pool)
        .await
        .expect("claimed");
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0, 1], "r")).await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(box_shipments(&c).await, 0);
}

#[tokio::test]
async fn a_new_size_keeps_the_refund_read_from_the_order() {
    let Some(c) = ctx().await else { return };
    *c.carriers.refunding.lock().unwrap() = true;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    assert_eq!(order["boxes"][0]["credit_cents"], 300, "{order}");
    set_status(&c, &order["packing"]["shipment_id"], "delivered").await;
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0], "a")).await;
    assert_eq!((status, &sent["fee_cents"]), (201, &json!(9_700)), "{sent}");

    let price = format!("/v1/internal/shipments/{}/box-price", sent["id"].as_str().expect("id"));
    let body = json!({ "size_ids": ["xl"], "actor_id": Uuid::new_v4() });
    let (status, answer) = send(&c, &t, "POST", &price, &body).await;
    assert_eq!((status, &answer["total_cents"]), (200, &json!(7_700)), "{answer}");
    assert_eq!(answer["rows"][1]["label"], "Packing refund");
}

/// The geocoder says Manila for everything here; the customer's pin wins at
/// both ends of the packing visit.
#[tokio::test]
async fn the_driver_goes_to_the_customers_pin() {
    let Some(c) = ctx().await else { return };
    let customer = token(&c, "customer", Uuid::new_v4(), None);
    let mut body = order_body("pinned");
    body["address"]["pin_lat"] = json!(24.45);
    body["address"]["pin_lng"] = json!(54.38);
    let (status, order) = send(&c, &customer, "POST", "/v1/box-orders", &body).await;
    assert_eq!(status, 201, "{order}");

    let ends: (Option<f64>, Option<f64>, Option<f64>, Option<f64>) = sqlx::query_as(
        "SELECT origin_lat, origin_lng, dest_lat, dest_lng FROM order_intake.shipments
         WHERE tenant_id = $1 AND service_type = 'packing_delivery'",
    )
    .bind(c.tenant)
    .fetch_one(&c.pool)
    .await
    .expect("the packing visit");
    assert_eq!(ends, (Some(24.45), Some(54.38), Some(24.45), Some(54.38)));

    let mut half = order_body("half a pin");
    half["address"]["pin_lat"] = json!(24.45);
    let (status, refused) = send(&c, &customer, "POST", "/v1/box-orders", &half).await;
    assert_eq!(status, 422, "{refused}");
}

/// The money columns of the visit and of a sent box, as the view and the
/// re-pricing read them.
#[tokio::test]
async fn payment_is_read_from_the_shipment() {
    let Some(c) = ctx().await else { return };
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    assert_eq!(order["packing"]["payment"]["status"], "due", "{order}");
    set_status(&c, &order["packing"]["shipment_id"], "delivered").await;
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0], "a")).await;
    assert_eq!(status, 201, "{sent}");
    let id: Uuid = sent["id"].as_str().expect("id").parse().expect("uuid");
    let set = |payment: &'static str, status: &'static str| {
        sqlx::query(
            "UPDATE order_intake.shipments
                SET payment_status = $2, status = $3, booking_amount_cents = 8949,
                    checkout_url = 'https://pay.test/box'
              WHERE id = $1",
        )
        .bind(id)
        .bind(payment)
        .bind(status)
        .execute(&c.pool)
    };

    set("awaiting_payment", "pending").await.expect("waiting");
    let (_, list) = send(&c, &t, "GET", "/v1/box-orders", &Value::Null).await;
    let payment = &list["data"][0]["boxes"][0]["payment"];
    assert_eq!((&payment["status"], &payment["checkout_url"]), (&json!("waiting"), &json!("https://pay.test/box")), "{list}");
    let price = format!("/v1/internal/shipments/{id}/box-price");
    let body = json!({ "size_ids": ["xl"], "actor_id": Uuid::new_v4() });
    let (status, answer) = send(&c, &t, "POST", &price, &body).await;
    assert_eq!(status, 409, "{answer}");

    set("awaiting_payment", "cancelled").await.expect("expired");
    let (_, open) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    let first = &open["boxes"][0];
    assert_eq!((&first["shipment_id"], &first["payment"]["status"]), (&Value::Null, &json!("not_paid")), "{open}");

    // Paid 50.00, and the box turns out to cost 69.49.
    sqlx::query("UPDATE order_intake.shipments SET payment_status = 'paid', status = 'pending', booking_amount_cents = 5000 WHERE id = $1")
        .bind(id)
        .execute(&c.pool)
        .await
        .expect("paid less");
    let dry = json!({ "size_ids": ["xl"], "actor_id": Uuid::new_v4() });
    let (status, answer) = send(&c, &t, "POST", &price, &dry).await;
    assert_eq!((status, &answer["due_cents"], &answer["paid_cents"]), (200, &json!(1_949), &json!(5_000)), "{answer}");

    set("paid", "pending").await.expect("paid");
    let body = json!({ "size_ids": ["xl"], "agreed_total_cents": 6_949, "actor_id": Uuid::new_v4() });
    let (status, answer) = send(&c, &t, "POST", &price, &body).await;
    assert_eq!((status, &answer["due_cents"], &answer["paid_cents"]), (200, &json!(0), &json!(8_949)), "{answer}");
}

#[tokio::test]
async fn a_cash_box_once_picked_up_is_not_due_again() {
    let Some(c) = ctx().await else { return };
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order["packing"]["shipment_id"], "delivered").await;
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0], "a")).await;
    assert_eq!(status, 201, "{sent}");
    set_status(&c, &sent["id"], "failed").await;
    let (_, failed) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    assert_eq!(failed["boxes"][0]["payment"]["status"], "due", "{failed}");

    sqlx::query(
        "INSERT INTO order_intake.shipment_events (tenant_id, shipment_id, event_type, to_status, actor_type)
         VALUES ($1, $2, 'status_changed', 'picked_up', 'system')",
    )
    .bind(c.tenant)
    .bind(sent["id"].as_str().expect("id").parse::<Uuid>().expect("uuid"))
    .execute(&c.pool)
    .await
    .expect("picked up");
    let (_, after) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    assert_eq!(after["boxes"][0]["payment"]["status"], "paid", "{after}");
}

#[tokio::test]
async fn a_failed_packing_order_is_cancelled_with_its_visit_once() {
    let Some(c) = ctx().await else { return };
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order["packing"]["shipment_id"], "failed").await;
    let visit: Uuid = order["packing"]["shipment_id"].as_str().expect("id").parse().expect("uuid");
    let order_id: Uuid = order["id"].as_str().expect("id").parse().expect("uuid");

    let (status, cancelled) = send(&c, &t, "POST", &url(&order, "/cancel"), &json!({})).await;
    assert_eq!((status, &cancelled["packing"]["status"]), (200, &json!("cancelled")), "{cancelled}");
    // As if marking the order had failed.
    sqlx::query("UPDATE order_intake.box_orders SET cancelled_at = NULL WHERE id = $1")
        .bind(order_id)
        .execute(&c.pool)
        .await
        .expect("unmarked");
    let (status, again) = send(&c, &t, "POST", &url(&order, "/cancel"), &json!({})).await;
    assert_eq!((status, &again["state"]), (200, &json!("cancelled")), "{again}");

    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT cancel_event FROM order_intake.shipment_events WHERE shipment_id = $1 AND cancel_event IS NOT NULL",
    )
    .bind(visit)
    .fetch_all(&c.pool)
    .await
    .expect("events");
    assert_eq!(events.len(), 1);
    assert!(events[0]["data"].get("retention_bps").is_none(), "{events:?}");

    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let body = json!({ "preferred_date": today(3), "reason": "try again" });
    let (status, answer) = send(&c, &admin, "POST", &format!("/v1/shipments/{visit}/reschedule"), &body).await;
    assert_eq!(status, 422, "{answer}");
}

#[tokio::test]
async fn staff_cancelling_a_card_order_stores_one_cancellation() {
    let Some(c) = ctx().await else { return };
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    let visit: Uuid = order["packing"]["shipment_id"].as_str().expect("id").parse().expect("uuid");
    sqlx::query("UPDATE order_intake.shipments SET payment_status = 'paid', checkout_url = 'https://pay.test/v' WHERE id = $1")
        .bind(visit)
        .execute(&c.pool)
        .await
        .expect("paid by card");
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let uri = format!("/v1/shipments/{visit}/status");
    let (status, answer) = send(&c, &admin, "PUT", &uri, &json!({ "status": "cancelled" })).await;
    assert!(status < 300, "{status} {answer}");
    let stored: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM order_intake.shipment_events WHERE shipment_id = $1 AND cancel_event IS NOT NULL",
    )
    .bind(visit)
    .fetch_one(&c.pool)
    .await
    .expect("events");
    assert_eq!(stored, 1);
    let (status, answer) = send(&c, &admin, "PUT", &uri, &json!({ "status": "pending" })).await;
    assert_eq!(status, 422, "{answer}");

    // Delivered once, by the timeline alone.
    let second = ordered(&c, &t, "k2").await;
    let visit: Uuid = second["packing"]["shipment_id"].as_str().expect("id").parse().expect("uuid");
    sqlx::query("UPDATE order_intake.shipments SET payment_status = 'paid', checkout_url = 'https://pay.test/w' WHERE id = $1")
        .bind(visit)
        .execute(&c.pool)
        .await
        .expect("paid by card");
    sqlx::query(
        "INSERT INTO order_intake.shipment_events (tenant_id, shipment_id, event_type, to_status, actor_type)
         VALUES ($1, $2, 'status_changed', 'delivered', 'system')",
    )
    .bind(c.tenant)
    .bind(visit)
    .execute(&c.pool)
    .await
    .expect("delivered");
    let uri = format!("/v1/shipments/{visit}/status");
    let (status, answer) = send(&c, &admin, "PUT", &uri, &json!({ "status": "cancelled" })).await;
    assert_eq!(status, 422, "{answer}");
}
