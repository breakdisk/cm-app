//! Box orders through the real router: packing ordered, then "ready". The
//! carrier's answers and the order storage are doubles.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use logisticos_events::{payloads::PaymentIntentCaptured, topics, Event};
use logisticos_errors::AppError;
use logisticos_order_intake::{
    application::commands::RescheduleShipmentCommand,
    domain::value_objects::cancel_authority::ActingAs,
    application::services::{
        box_order_payment::PaymentFacts,
        box_order_service::{
            BoxOrderRecord, BoxOrderRepository, Claim, NewBoxPrice, OrderFilter, PackingShipment, RepriceFacts,
        },
    },
    infrastructure::messaging::payment_consumer,
    domain::value_objects::{
        box_offer::{
            BoxOffer, BoxOfferQuery, BoxOffers, BoxPricer, BoxPricerError, BoxSizeInfo, BoxSizes, OfferFrom,
            OfferTo, PackingExtra, PackingOffers, PackingPartner, PackingQuery, PackingSize,
        },
        customer_price::{DiscountRequest, Discounter, Discounts, PriceRow},
    },
};
use uuid::Uuid;

use axum::{extract::Path, routing::post, Json, Router};

use super::*;

const CARRIER: Uuid = Uuid::from_u128(0xC1);
const RIVAL: Uuid = Uuid::from_u128(0xC2);
const TENANT: Uuid = Uuid::from_u128(0x7E);
const ORIGIN: &str = "UAE - Dubai";

type Fut<'a, T> = Pin<Box<dyn std::future::Future<Output = anyhow::Result<T>> + Send + 'a>>;

/// Orders in memory; the shipment statuses come from the shipment double.
#[derive(Default)]
struct Orders {
    shipments: Arc<InMemoryShipmentRepository>,
    orders: Mutex<Vec<BoxOrderRecord>>,
    claims: Mutex<HashMap<Uuid, (String, DateTime<Utc>)>>,
    facts: Mutex<HashMap<Uuid, RepriceFacts>>,
    stored: Mutex<Vec<NewBoxPrice>>,
    /// Shipments the timeline shows as picked up.
    picked_up: Mutex<std::collections::HashSet<Uuid>>,
    /// Set: the next `mark_cancelled` fails.
    mark_fails: std::sync::atomic::AtomicBool,
}

impl Orders {
    fn payment(&self, s: &Shipment) -> PaymentFacts {
        let id = s.id.inner();
        PaymentFacts {
            shipment_id: id,
            status: serde_json::to_value(s.status).expect("status").as_str().expect("text").to_owned(),
            requirement: s.payment_status,
            fee_cents: self.shipments.fees.lock().unwrap().get(&id).map(|(c, _)| *c),
            charge_cents: s.booking_amount_cents,
            checkout_url: self.shipments.pages.lock().unwrap().get(&id).cloned(),
            booked_at: s.created_at,
            picked_up: self.picked_up.lock().unwrap().contains(&id),
        }
    }

    fn filled(&self, mut o: BoxOrderRecord) -> BoxOrderRecord {
        let shipments = self.shipments.shipments.lock().unwrap();
        let find = |id: Uuid| shipments.iter().find(|s| s.id.inner() == id);
        o.packing_shipment = o.packing_shipment_id.and_then(find).map(|s| PackingShipment {
            tracking_number: s.awb.as_str().to_owned(),
            status: format!("{:?}", s.status).to_lowercase(),
            payment: self.payment(s),
        });
        for b in &mut o.boxes {
            // A cancelled shipment sent nothing.
            b.payment = b
                .shipment_id
                .and_then(find)
                .filter(|s| s.status != ShipmentStatus::Cancelled || s.payment_status != PaymentRequirement::NotRequired)
                .map(|s| self.payment(s));
            b.shipment_id = b.shipment_id.filter(|id| find(*id).is_none_or(|s| s.status != ShipmentStatus::Cancelled));
            b.tracking_number = b.shipment_id.and_then(find).map(|s| s.awb.as_str().to_owned());
        }
        o
    }

    fn edit(&self, id: Uuid, f: impl FnOnce(&mut BoxOrderRecord)) {
        let mut orders = self.orders.lock().unwrap();
        f(orders.iter_mut().find(|o| o.id == id).expect("order"));
    }
}

impl BoxOrderRepository for Orders {
    fn insert<'a>(&'a self, order: &'a BoxOrderRecord) -> Fut<'a, bool> {
        Box::pin(async move {
            let mut orders = self.orders.lock().unwrap();
            if orders.iter().any(|o| o.tenant_id == order.tenant_id && o.idempotency_key == order.idempotency_key) {
                return Ok(false);
            }
            orders.push(order.clone());
            Ok(true)
        })
    }
    fn find_by_key<'a>(&'a self, tenant: Uuid, key: &'a str) -> Fut<'a, Option<BoxOrderRecord>> {
        Box::pin(async move {
            let found = self.orders.lock().unwrap().iter().find(|o| o.tenant_id == tenant && o.idempotency_key == key).cloned();
            Ok(found.map(|o| self.filled(o)))
        })
    }
    fn get<'a>(&'a self, tenant: Uuid, id: Uuid) -> Fut<'a, Option<BoxOrderRecord>> {
        Box::pin(async move {
            let found = self.orders.lock().unwrap().iter().find(|o| o.tenant_id == tenant && o.id == id).cloned();
            Ok(found.map(|o| self.filled(o)))
        })
    }
    fn list<'a>(&'a self, f: &'a OrderFilter) -> Fut<'a, (Vec<BoxOrderRecord>, i64)> {
        Box::pin(async move {
            let all = self.orders.lock().unwrap().clone();
            let found: Vec<_> = all
                .into_iter()
                .filter(|o| {
                    o.tenant_id == f.tenant_id
                        && f.account_id.is_none_or(|a| a == o.account_id)
                        && f.carrier_id.is_none_or(|c| c == o.carrier_id)
                        && f.phone.as_ref().is_none_or(|p| *p == o.customer_phone)
                })
                .map(|o| self.filled(o))
                .filter(|o| f.state.as_ref().is_none_or(|s| s == o.state().as_str()))
                .collect();
            let total = found.len() as i64;
            Ok((found, total))
        })
    }
    fn set_packing_shipment<'a>(&'a self, _: Uuid, id: Uuid, shipment: Uuid) -> Fut<'a, ()> {
        Box::pin(async move {
            self.edit(id, |o| o.packing_shipment_id = Some(shipment));
            Ok(())
        })
    }
    fn delete<'a>(&'a self, _: Uuid, id: Uuid) -> Fut<'a, ()> {
        Box::pin(async move {
            self.orders.lock().unwrap().retain(|o| o.id != id);
            Ok(())
        })
    }
    fn claim<'a>(&'a self, _: Uuid, order_id: Uuid, ids: &'a [Uuid], key: &'a str) -> Fut<'a, Claim> {
        Box::pin(async move {
            let mut orders = self.orders.lock().unwrap();
            let mut claims = self.claims.lock().unwrap();
            let order = orders.iter_mut().find(|o| o.id == order_id).expect("order");
            for b in order.boxes.iter_mut().filter(|b| ids.contains(&b.id)) {
                let cancelled = self.shipments.shipments.lock().unwrap().iter().any(|s| {
                    Some(s.id.inner()) == b.shipment_id && s.status == ShipmentStatus::Cancelled
                });
                if cancelled {
                    b.shipment_id = None;
                    claims.remove(&b.id);
                }
            }
            let taken = ids.iter().any(|id| {
                order.boxes.iter().any(|b| b.id == *id && b.shipment_id.is_some())
                    || claims.get(id).is_some_and(|(k, _)| k != key)
            });
            if taken || order.cancelled_at.is_some() || order.closed_at.is_some() {
                return Ok(Claim::Taken);
            }
            let elsewhere = claims.iter().any(|(id, (k, _))| {
                k == key && !ids.contains(id) && order.boxes.iter().any(|b| b.id == *id)
            });
            let fresh = ids.iter().all(|id| !claims.contains_key(id));
            let in_part = !fresh && ids.iter().any(|id| !claims.contains_key(id));
            if elsewhere || in_part {
                return Ok(Claim::Taken);
            }
            for id in ids {
                claims.insert(*id, (key.to_owned(), Utc::now()));
            }
            Ok(if fresh { Claim::Fresh } else { Claim::Resumed })
        })
    }
    fn stale_claims<'a>(&'a self, _: Uuid, _: Uuid, ids: &'a [Uuid], before: DateTime<Utc>) -> Fut<'a, Vec<(String, Vec<Uuid>)>> {
        Box::pin(async move {
            let claims = self.claims.lock().unwrap();
            let stale: std::collections::HashSet<&String> =
                ids.iter().filter_map(|id| claims.get(id)).filter(|(_, at)| *at < before).map(|(k, _)| k).collect();
            Ok(stale.into_iter()
                .map(|key| (key.clone(), claims.iter().filter(|(_, (k, _))| k == key).map(|(id, _)| *id).collect()))
                .collect())
        })
    }
    fn release<'a>(&'a self, _: Uuid, _: Uuid, key: &'a str, ids: &'a [Uuid]) -> Fut<'a, ()> {
        Box::pin(async move {
            self.claims.lock().unwrap().retain(|id, (k, _)| k != key || !ids.contains(id));
            Ok(())
        })
    }
    fn attach<'a>(&'a self, _: Uuid, order_id: Uuid, key: &'a str, ids: &'a [Uuid], shipment: Uuid) -> Fut<'a, u64> {
        Box::pin(async move {
            let held: Vec<Uuid> = self.claims.lock().unwrap().iter()
                .filter(|(id, (k, _))| k == key && ids.contains(id))
                .map(|(id, _)| *id)
                .collect();
            let mut rows = 0;
            self.edit(order_id, |o| {
                for b in o.boxes.iter_mut().filter(|b| held.contains(&b.id)) {
                    if *b.shipment_id.get_or_insert(shipment) == shipment {
                        rows += 1;
                    }
                }
            });
            Ok(rows)
        })
    }
    fn mark_cancelled<'a>(&'a self, _: Uuid, id: Uuid) -> Fut<'a, ()> {
        Box::pin(async move {
            anyhow::ensure!(!self.mark_fails.swap(false, std::sync::atomic::Ordering::SeqCst), "database down");
            self.edit(id, |o| o.cancelled_at = Some(Utc::now()));
            Ok(())
        })
    }
    fn mark_closed<'a>(&'a self, _: Uuid, id: Uuid) -> Fut<'a, ()> {
        Box::pin(async move {
            self.edit(id, |o| o.closed_at = Some(Utc::now()));
            Ok(())
        })
    }
    fn reprice_facts<'a>(&'a self, shipment: Uuid) -> Fut<'a, Option<RepriceFacts>> {
        Box::pin(async move { Ok(self.facts.lock().unwrap().get(&shipment).cloned()) })
    }
    fn store_box_price<'a>(&'a self, price: &'a NewBoxPrice) -> Fut<'a, bool> {
        Box::pin(async move {
            self.stored.lock().unwrap().push(price.clone());
            Ok(true)
        })
    }
}

/// Carrier: one partner selling packing, sea freight 10 000 a box.
struct Carriers {
    packing_version: Mutex<i32>,
    /// Set: packing is refunded in part (jumbo 300, xl 500), not taken off.
    refunding: Mutex<bool>,
    /// Set: sea freight is 200 a shipment, less than the packing refund.
    cheap: Mutex<bool>,
    /// Set: the partner accepts level discounts.
    accepting: Mutex<bool>,
    asked: Mutex<Vec<Value>>,
    /// Each box sizes question: the rate version and whether the order was placed.
    sized: Mutex<Vec<(Option<i32>, bool)>>,
    /// Set: carrier has no box sizes for the partner.
    gone: Mutex<bool>,
}

/// Keeps the `member_discount` of each price asked, and answers nothing.
#[derive(Default)]
struct Levels(Mutex<Vec<bool>>);

#[async_trait]
impl Discounter for Levels {
    async fn price(&self, req: DiscountRequest<'_>) -> Option<Discounts> {
        self.0.lock().unwrap().push(req.member_discount);
        None
    }
    async fn spend(&self, _: DiscountRequest<'_>, _: Uuid) -> Option<Discounts> {
        None
    }
    async fn release(&self, _: Uuid) {}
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
        let mut total: i64 = q.boxes.iter().map(|b| per_box(&b.size_id)).sum();
        if *self.cheap.lock().unwrap() {
            total = 200;
        }
        Ok(BoxOffers {
            has_rates: true,
            reason: None,
            offers: vec![BoxOffer {
                carrier_id: CARRIER,
                carrier_name: "Atlas".into(),
                origin_name: ORIGIN.into(),
                rate_version: q.rate_version.unwrap_or(9),
                member_discounts: *self.accepting.lock().unwrap(),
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
        for p in &mut partners {
            p.currency = q.currency.clone();
        }
        if *self.refunding.lock().unwrap() {
            for p in &mut partners {
                p.taken_off_shipping = false;
                p.sizes[0].refund_cents = 300;
                p.sizes.push(PackingSize { id: "xl".into(), name: "XL".into(), box_cents: 800, refund_cents: 500, shipping_from_cents: 8_000, ..Default::default() });
            }
        }
        Ok(PackingOffers { partners })
    }
    async fn box_sizes(&self, _: Uuid, _: Uuid, version: Option<i32>, placed: bool) -> Result<BoxSizes, BoxPricerError> {
        self.sized.lock().unwrap().push((version, placed));
        if *self.gone.lock().unwrap() {
            return Err(BoxPricerError::Gone);
        }
        let size = |id: &str| BoxSizeInfo { id: id.into(), name: id.into(), dimensions: Value::Null, max_weight_kg: 50.0 };
        Ok(BoxSizes { sizes: vec![size("jumbo"), size("xl")], carrier_name: Some("Atlas".into()) })
    }
}

struct Ctx {
    server: TestClient,
    jwt: JwtService,
    repo: Arc<InMemoryShipmentRepository>,
    orders: Arc<Orders>,
    events: Arc<RecordingEventPublisher>,
    carriers: Arc<Carriers>,
    svc: Arc<ShipmentService>,
    /// The billing currency of the tokens.
    currency: Option<&'static str>,
    levels: Arc<Levels>,
}

fn ctx() -> Ctx {
    build(None)
}

/// Payments, at `url`, with card switched on for the company.
fn build(url: Option<&str>) -> Ctx {
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL_SECRET);
    let repo = Arc::new(InMemoryShipmentRepository::new());
    let events = Arc::new(RecordingEventPublisher::new());
    let carriers = Arc::new(Carriers {
        packing_version: Mutex::new(3),
        refunding: Default::default(),
        cheap: Default::default(),
        accepting: Default::default(),
        asked: Default::default(),
        sized: Default::default(),
        gone: Default::default(),
    });
    let orders = Arc::new(Orders { shipments: repo.clone(), ..Default::default() });
    let mut svc = ShipmentService::new(
        Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
        Arc::clone(&events) as Arc<dyn EventPublisher>,
        Arc::new(PassthroughNormalizer),
        Arc::new(MockAwbGenerator::default()),
        url.map(|url| PaymentCapability {
            client: Arc::new(PaymentsClient::new(url)),
            quote_token_secret: TEST_QUOTE_TOKEN_SECRET.to_string(),
            shipment_return_url_base: TEST_SHIPMENT_RETURN_URL_BASE.to_string(),
        }),
        None,
        Default::default(),
        Default::default(),
    )
    .with_box_card_tenants(url.map(|_| TENANT).into_iter().collect());
    svc.box_pricer = Arc::clone(&carriers) as Arc<dyn BoxPricer>;
    let levels = Arc::new(Levels::default());
    svc.discounter = Arc::clone(&levels) as Arc<dyn Discounter>;
    let svc = Arc::new(svc);
    let state = AppState {
        query: Arc::new(ShipmentQueryService::new(Arc::clone(&repo) as Arc<dyn ShipmentRepository>)),
        svc: Arc::clone(&svc),
        jwt: Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400)),
        pool: sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("lazy pool"),
        box_repo: Arc::clone(&orders) as Arc<dyn BoxOrderRepository>,
    };
    Ctx {
        server: TestClient::new(router(state)),
        jwt: JwtService::new(TEST_JWT_SECRET, 3600, 86400),
        repo,
        orders,
        events,
        carriers,
        svc,
        currency: url.map(|_| "AED"),
        levels,
    }
}

fn token(c: &Ctx, role: &str, user: Uuid, pid: Option<Uuid>) -> String {
    let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        user, TENANT, "test-tenant".into(), "starter".into(), format!("{role}@test.local"),
        vec![role.to_string()], permissions, 3600,
    )
    .with_partner(pid)
    .with_currency(c.currency.map(str::to_owned));
    c.jwt.issue_access_token(claims).expect("token")
}

async fn send(c: &Ctx, token: &str, method: &str, uri: &str, body: &Value) -> (u16, Value) {
    let request = if method == "GET" { c.server.get(uri) } else { c.server.post(uri) };
    let request = request
        .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
        .add_header(
            axum::http::HeaderName::from_static("x-internal-secret"),
            INTERNAL_SECRET.parse().unwrap(),
        );
    let resp = if method == "GET" { request.await } else { request.json(body).await };
    (resp.status_code().as_u16(), serde_json::from_slice(&resp.bytes).unwrap_or(Value::Null))
}

async fn internal(c: &Ctx, method: &str, uri: &str, body: &Value) -> (u16, Value) {
    let request = if method == "GET" { c.server.get(uri) } else { c.server.post(uri) };
    let request = request.add_header(
        axum::http::HeaderName::from_static(logisticos_auth::internal::HEADER),
        INTERNAL_SECRET.parse().unwrap(),
    );
    let resp = if method == "GET" { request.await } else { request.json(body).await };
    (resp.status_code().as_u16(), serde_json::from_slice(&resp.bytes).unwrap_or(Value::Null))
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

fn set_status(c: &Ctx, order: &Value, status: ShipmentStatus) {
    let id: Uuid = order["packing"]["shipment_id"].as_str().expect("id").parse().expect("uuid");
    c.repo.shipments.lock().unwrap().iter_mut().find(|s| s.id.inner() == id).expect("shipment").status = status;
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

fn saved(c: &Ctx) -> usize {
    c.repo.shipments.lock().unwrap().len()
}

#[tokio::test]
async fn a_packing_order_is_one_delivery_the_driver_collects_cash_for() {
    let c = ctx();
    let user = Uuid::new_v4();
    let t = token(&c, "customer", user, None);
    let order = ordered(&c, &t, "k1").await;
    assert_eq!(order["state"], "packing_ordered", "{order}");
    assert_eq!(order["packing"]["total_cents"], 2_601);
    assert_eq!((&order["can_ready"], &order["can_cancel"], &order["can_close"]), (&json!(false), &json!(true), &json!(false)));
    // 2 101 paid for boxes and tape, shared over two boxes.
    assert_eq!((&order["boxes"][0]["credit_cents"], &order["boxes"][1]["credit_cents"]), (&json!(1_051), &json!(1_050)));
    {
        let shipments = c.repo.shipments.lock().unwrap();
        let s = &shipments[0];
        assert_eq!(s.service_type, ServiceType::PackingDelivery);
        assert_eq!(s.cod_amount.map(|m| m.amount), Some(2_601));
        assert_eq!(s.merchant_id.inner(), user);
        assert_eq!(s.origin.line1, s.destination.line1);
        assert_eq!(s.scheduled_pickup_at, None);
        assert_eq!(c.repo.fees.lock().unwrap()[&s.id.inner()], (2_601, "PHP".to_string()));
        assert_eq!(c.repo.partners.lock().unwrap()[&s.id.inner()].rate_version, 3);
    }
    let event: Value = serde_json::from_str(&c.events.payload_for(logisticos_events::topics::SHIPMENT_CREATED).expect("event")).expect("json");
    let data = &event["data"];
    assert_eq!(data["visit_on"], json!(today(1)), "{data}");
    assert_eq!((&data["partner_carrier_id"], &data["delivery_category"]), (&json!(CARRIER), &json!("packing")), "{data}");

    // The same key again is the same order.
    let again = ordered(&c, &t, "k1").await;
    assert_eq!((again["id"].clone(), saved(&c)), (order["id"].clone(), 1));
}

#[tokio::test]
async fn a_price_that_moved_is_refused_and_nothing_is_made() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let mut body = order_body("k1");
    body["expected_total_cents"] = json!(2_600);
    let (status, answer) = send(&c, &t, "POST", "/v1/box-orders", &body).await;
    assert_eq!((status, &answer["error"]["code"], &answer["price"]["amount_cents"]), (409, &json!("PRICE_CHANGED"), &json!(2_601)), "{answer}");
    *c.carriers.packing_version.lock().unwrap() = 4;
    let (status, answer) = send(&c, &t, "POST", "/v1/box-orders", &order_body("k2")).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("PRICE_CHANGED")), "{answer}");
    assert_eq!((saved(&c), c.orders.orders.lock().unwrap().len()), (0, 0));
}

#[tokio::test]
async fn bad_counts_and_days_are_refused() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let refused = |mut body: Value, field: &str, value: Value| {
        body[field] = value;
        body
    };
    for (body, want) in [
        (refused(order_body("a"), "boxes", json!([{ "size_id": "jumbo", "count": 21 }])), 422),
        (refused(order_body("b"), "boxes", json!([])), 422),
        (refused(order_body("c"), "extras", json!([{ "id": "tape", "qty": 51 }])), 422),
        (refused(order_body("d"), "currency", json!("AED")), 422),
        (refused(order_body("e"), "has_packing", json!(false)), 422),
        (refused(order_body("f"), "visit_on", json!(today(61))), 400),
    ] {
        let (status, answer) = send(&c, &t, "POST", "/v1/box-orders", &body).await;
        assert_eq!(status, want, "{body} {answer}");
    }
    assert_eq!(saved(&c), 0);
}

#[tokio::test]
async fn ready_waits_for_the_packing_then_takes_off_what_was_paid() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0, 1], "r1")).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("NOT_READY")), "{answer}");

    set_status(&c, &order, ShipmentStatus::Delivered);
    let (status, price) = send(&c, &t, "POST", &url(&order, "/ready/price"), &ready_body(&order, &[0], "r1")).await;
    assert_eq!((status, &price["amount_cents"], &price["price_held"]), (200, &json!(8_949), &json!(true)), "{price}");
    assert_eq!(price["rows"][1]["amount_cents"], -1_051);
    assert_eq!(c.carriers.asked.lock().unwrap()[0]["rate_version"], 3);

    // Shown less than the price: refused, and the boxes are free again.
    let mut low = ready_body(&order, &[0, 1], "r1");
    low["expected_fee_cents"] = json!(1);
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/ready"), &low).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("PRICE_CHANGED")), "{answer}");
    assert!(c.orders.claims.lock().unwrap().is_empty());

    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0, 1], "r2")).await;
    assert_eq!((status, &sent["fee_cents"]), (201, &json!(17_899)), "{sent}");
    let (status, again) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0, 1], "r2")).await;
    assert_eq!((status, again["id"].clone()), (201, sent["id"].clone()), "{again}");
    let (status, other) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0], "r3")).await;
    assert_eq!((status, &other["error"]["code"]), (409, &json!("BOX_ALREADY_SENT")), "{other}");
    assert_eq!(saved(&c), 2);

    let (_, done) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    assert_eq!(done["state"], "shipped", "{done}");
    assert_eq!(done["boxes"][0]["shipment_id"], sent["id"]);
}

#[tokio::test]
async fn a_box_asks_for_the_level_discount_only_where_its_partner_accepts_it() {
    for accepting in [false, true] {
        let c = ctx();
        *c.carriers.accepting.lock().unwrap() = accepting;
        let t = token(&c, "customer", Uuid::new_v4(), None);
        let order = ordered(&c, &t, "k1").await;
        set_status(&c, &order, ShipmentStatus::Delivered);
        let body = ready_body(&order, &[0], "r1");
        let (status, price) = send(&c, &t, "POST", &url(&order, "/ready/price"), &body).await;
        assert_eq!(status, 200, "{price}");
        let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &body).await;
        assert_eq!(status, 201, "{sent}");
        assert_eq!(*c.levels.0.lock().unwrap(), [accepting, accepting]);
    }
}

#[tokio::test]
async fn pressed_twice_at_once_it_is_one_shipment() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order, ShipmentStatus::Delivered);
    let (uri, a, b) = (url(&order, "/ready"), ready_body(&order, &[0], "a"), ready_body(&order, &[0], "b"));
    let (first, second) = tokio::join!(send(&c, &t, "POST", &uri, &a), send(&c, &t, "POST", &uri, &b));
    let mut statuses = [first.0, second.0];
    statuses.sort_unstable();
    assert_eq!((statuses, saved(&c)), ([201, 409], 2), "{first:?} {second:?}");
}

#[tokio::test]
async fn on_day_31_the_newest_rates_apply() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order, ShipmentStatus::Delivered);
    let id: Uuid = order["id"].as_str().unwrap().parse().unwrap();
    c.orders.edit(id, |o| o.created_at = Utc::now() - Duration::days(32));
    let (status, price) = send(&c, &t, "POST", &url(&order, "/ready/price"), &ready_body(&order, &[0], "r")).await;
    assert_eq!((status, &price["price_held"]), (200, &json!(false)), "{price}");
    assert!(c.carriers.asked.lock().unwrap()[0].get("rate_version").is_none());
}

#[tokio::test]
async fn a_partner_reaches_only_its_own_orders_and_a_driver_none() {
    let c = ctx();
    let customer = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &customer, "k1").await;
    set_status(&c, &order, ShipmentStatus::Delivered);
    let own = token(&c, "partner", Uuid::new_v4(), Some(CARRIER));
    let rival = token(&c, "partner", Uuid::new_v4(), Some(RIVAL));
    let stranger = token(&c, "customer", Uuid::new_v4(), None);
    for t in [&rival, &stranger] {
        for (method, tail) in [("GET", ""), ("POST", "/ready"), ("POST", "/cancel"), ("POST", "/close")] {
            let (status, answer) = send(&c, t, method, &url(&order, tail), &ready_body(&order, &[0], "x")).await;
            assert_eq!(status, 404, "{method} {tail} {answer}");
        }
        let (_, list) = send(&c, t, "GET", "/v1/box-orders", &Value::Null).await;
        assert_eq!(list["total"], 0, "{list}");
    }
    let (_, list) = send(&c, &own, "GET", "/v1/box-orders?phone=%2B971500000001&state=with_customer", &Value::Null).await;
    assert_eq!(list["total"], 1, "{list}");
    // A partner books only for itself.
    let (status, _) = send(&c, &rival, "POST", "/v1/box-orders", &order_body("k9")).await;
    assert_eq!(status, 404);
    for (role, pid) in [("driver", None), ("driver", Some(CARRIER)), ("partner", None), ("merchant", None)] {
        let t = token(&c, role, Uuid::new_v4(), pid);
        let (status, answer) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
        assert_eq!(status, 403, "{role} {answer}");
    }
}

#[tokio::test]
async fn staff_book_for_a_caller_without_an_account_with_or_without_packing() {
    let c = ctx();
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let mut body = order_body("k1");
    body["has_packing"] = json!(false);
    body["extras"] = json!([]);
    body["expected_total_cents"] = json!(0);
    let (status, order) = send(&c, &admin, "POST", "/v1/box-orders", &body).await;
    assert_eq!(status, 201, "{order}");
    assert_eq!((&order["state"], &order["packing"], saved(&c)), (&json!("with_customer"), &Value::Null, 0));
    assert_eq!((&order["carrier_name"], &order["boxes"][0]["credit_cents"]), (&json!("Atlas"), &json!(0)));
    let account = c.orders.orders.lock().unwrap()[0].account_id;
    assert_eq!(account, Uuid::new_v5(&TENANT, b"+971500000001"));
    let (status, closed) = send(&c, &admin, "POST", &url(&order, "/close"), &json!({})).await;
    assert_eq!((status, &closed["state"]), (200, &json!("closed")), "{closed}");
}

#[tokio::test]
async fn an_order_is_cancelled_only_before_the_packing_is_delivered() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    let (status, cancelled) = send(&c, &t, "POST", &url(&order, "/cancel"), &json!({})).await;
    assert_eq!((status, &cancelled["state"], &cancelled["packing"]["status"]), (200, &json!("cancelled"), &json!("cancelled")), "{cancelled}");

    let order = ordered(&c, &t, "k2").await;
    set_status(&c, &order, ShipmentStatus::Delivered);
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/cancel"), &json!({})).await;
    assert_eq!(status, 422, "{answer}");
}

#[tokio::test]
async fn packing_delivery_is_refused_on_every_public_path() {
    let c = ctx();
    let customer = token(&c, "customer", Uuid::new_v4(), None);
    let merchant = token(&c, "merchant", Uuid::new_v4(), None);
    let mut body = valid_shipment_body();
    body["service_type"] = json!("packing_delivery");
    // A body cannot set the job itself.
    body["box_job"] = json!({ "Packing": { "total_cents": 1 } });
    for (t, uri, body) in [
        (&customer, "/v1/shipments", body.clone()),
        (&merchant, "/v1/shipments", body.clone()),
        (&customer, "/v1/shipments/price", body.clone()),
        (&merchant, "/v1/shipments/quote", body.clone()),
    ] {
        let (status, answer) = send(&c, t, "POST", uri, &body).await;
        assert_eq!(status, 422, "{uri} {answer}");
    }
    let (_, bulk) = send(&c, &merchant, "POST", "/v1/shipments/bulk", &json!({ "rows": [body.clone()] })).await;
    assert_eq!(bulk["created"], json!([]), "{bulk}");
    let mut connector = body;
    connector["tenant_id"] = json!(TENANT);
    connector["merchant_id"] = json!(Uuid::new_v4());
    connector["tenant_slug"] = json!("test");
    connector["source_platform"] = json!("shopify");
    let (status, answer) = internal(&c, "POST", "/v1/internal/shipments", &connector).await;
    assert_eq!(status, 422, "{answer}");
    assert_eq!(saved(&c), 0);
}

#[tokio::test]
async fn a_pickup_day_is_for_a_customers_box_within_sixty_days() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let mut body = valid_shipment_body();
    body["visit_on"] = json!(today(1));
    let (status, answer) = send(&c, &t, "POST", "/v1/shipments", &body).await;
    assert_eq!(status, 422, "a parcel: {answer}");
    body["service_type"] = json!("balikbayan");
    body["visit_on"] = json!(today(90));
    let (status, answer) = send(&c, &t, "POST", "/v1/shipments", &body).await;
    assert_eq!(status, 400, "{answer}");
    body["visit_on"] = json!(today(3));
    let (status, answer) = send(&c, &t, "POST", "/v1/shipments", &body).await;
    assert_eq!(status, 201, "{answer}");
    assert_eq!(c.repo.shipments.lock().unwrap()[0].scheduled_pickup_at, None);
}

fn facts(status: &str) -> RepriceFacts {
    RepriceFacts {
        tenant_id: TENANT,
        carrier_id: Some(CARRIER),
        rate_version: Some(3),
        origin_name: Some(ORIGIN.into()),
        service_type: "balikbayan".into(),
        freight_mode: Some("sea".into()),
        status: status.into(),
        paid_cents: Some(0),
        fee_cents: Some(8_000),
        fee_currency: Some("PHP".into()),
        breakdown: json!({ "tier_discount_cents": 500, "points_discount_cents": 0 }),
        weights: vec![20_000],
        from: OfferFrom { country_code: "AE".into(), city: Some("Dubai".into()) },
        to: OfferTo { country_code: "PH".into(), city: Some("Cebu City".into()), province: Some("Cebu".into()) },
        credit_cents: 1_000,
        taken_off_shipping: true,
    }
}

#[tokio::test]
async fn a_new_size_at_the_door_is_stored_only_when_agreed() {
    let c = ctx();
    let id = Uuid::new_v4();
    c.orders.facts.lock().unwrap().insert(id, facts("pickup_assigned"));
    let sizes = format!("/v1/internal/shipments/{id}/box-sizes");
    let price = format!("/v1/internal/shipments/{id}/box-price");
    let (status, answer) = internal(&c, "GET", &sizes, &Value::Null).await;
    assert_eq!((status, &answer["boxes"], &answer["total_cents"]), (200, &json!(1), &json!(8_000)), "{answer}");

    let mut body = json!({ "size_ids": ["jumbo"], "actor_id": Uuid::new_v4() });
    let (status, answer) = internal(&c, "POST", &price, &body).await;
    // 10 000 less 1 000 packing and the 500 tier discount of the booking.
    assert_eq!((status, &answer["total_cents"], &answer["changed"]), (200, &json!(8_500), &json!(true)), "{answer}");
    assert!(c.orders.stored.lock().unwrap().is_empty());
    body["agreed_total_cents"] = json!(1);
    let (status, answer) = internal(&c, "POST", &price, &body).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("PRICE_CHANGED")), "{answer}");
    body["agreed_total_cents"] = json!(8_500);
    let (status, answer) = internal(&c, "POST", &price, &body).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(c.orders.stored.lock().unwrap()[0].total_cents, 8_500);
    assert_eq!(c.carriers.asked.lock().unwrap()[0]["rate_version"], 3);

    for refused in [
        facts("picked_up"),
        RepriceFacts { paid_cents: None, ..facts("pending") },
        RepriceFacts { freight_mode: Some("air".into()), ..facts("pending") },
        RepriceFacts { carrier_id: None, ..facts("pending") },
    ] {
        c.orders.facts.lock().unwrap().insert(id, refused);
        let (status, answer) = internal(&c, "GET", &sizes, &Value::Null).await;
        assert_eq!((status, &answer["error"]["code"]), (409, &json!("NOT_REPRICEABLE")), "{answer}");
    }
}

/// The receipt pod and payments raise depends on this.
#[tokio::test]
async fn a_packing_delivery_ordered_by_staff_is_billed_as_the_customers_booking() {
    let c = ctx();
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let partner = token(&c, "partner", Uuid::new_v4(), Some(CARRIER));
    for (t, key) in [(&admin, "k1"), (&partner, "k2")] {
        let order = ordered(&c, t, key).await;
        let id = order["packing"]["shipment_id"].as_str().expect("id");
        let (status, billing) =
            internal(&c, "GET", &format!("/v1/internal/shipments/{id}/billing"), &Value::Null).await;
        assert_eq!(
            (status, &billing["service_code"], &billing["booked_by_customer"], &billing["fee_cents"]),
            (200, &json!("packing_delivery"), &json!(true), &json!(2_601)),
            "{billing}"
        );
    }
}

#[tokio::test]
async fn a_cancelled_box_shipment_frees_the_box_with_its_credit() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order, ShipmentStatus::Delivered);
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0, 1], "r1")).await;
    assert_eq!(status, 201, "{sent}");
    let id: Uuid = sent["id"].as_str().expect("id").parse().expect("uuid");
    c.repo.shipments.lock().unwrap().iter_mut().find(|s| s.id.inner() == id).expect("box").status =
        ShipmentStatus::Cancelled;

    let (_, open) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    assert_eq!((&open["state"], &open["boxes"][0]["shipment_id"], &open["boxes"][0]["credit_cents"]),
        (&json!("with_customer"), &Value::Null, &json!(1_051)), "{open}");
    let (status, again) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0, 1], "r2")).await;
    assert_eq!((status, &again["fee_cents"]), (201, &json!(17_899)), "{again}");
    assert_ne!(again["id"], sent["id"]);
    assert_eq!(saved(&c), 3);
}

#[tokio::test]
async fn an_email_is_optional() {
    let c = ctx();
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let mut body = order_body("k1");
    body.as_object_mut().expect("object").remove("customer_email");
    let (status, order) = send(&c, &admin, "POST", "/v1/box-orders", &body).await;
    assert_eq!(status, 201, "{order}");
    assert_eq!(c.orders.orders.lock().unwrap()[0].customer_email, None);
    body["idempotency_key"] = json!("k2");
    body["customer_email"] = json!("not-an-email");
    let (status, answer) = send(&c, &admin, "POST", "/v1/box-orders", &body).await;
    assert_eq!(status, 422, "{answer}");
}

#[tokio::test]
async fn one_key_is_for_one_set_of_boxes() {
    // Another box, and the same box with one more.
    for other in [&[1][..], &[0, 1][..]] {
        let c = ctx();
        let t = token(&c, "customer", Uuid::new_v4(), None);
        let order = ordered(&c, &t, "k1").await;
        set_status(&c, &order, ShipmentStatus::Delivered);
        let (uri, a, b) = (url(&order, "/ready"), ready_body(&order, &[0], "r"), ready_body(&order, other, "r"));
        let (first, second) = tokio::join!(send(&c, &t, "POST", &uri, &a), send(&c, &t, "POST", &uri, &b));
        // The loser is refused, or gets the winner's shipment; never a second one.
        assert_eq!(saved(&c), 2, "{first:?} {second:?}");
        let (_, after) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
        let sent = after["boxes"].as_array().expect("boxes").iter().filter(|b| !b["shipment_id"].is_null()).count();
        let pieces = c.repo.shipments.lock().unwrap().iter()
            .find(|s| s.idempotency_key.as_deref().is_some_and(|k| k.starts_with("box:")))
            .map(|s| s.piece_count);
        assert_eq!(pieces.map(usize::from), Some(sent), "{after}");
    }
}

#[tokio::test]
async fn a_caller_cannot_name_an_internal_key() {
    let c = ctx();
    let customer = token(&c, "customer", Uuid::new_v4(), None);
    let merchant = token(&c, "merchant", Uuid::new_v4(), None);
    for key in ["pack:x", "box:x:y"] {
        let mut body = valid_shipment_body();
        body["idempotency_key"] = json!(key);
        for t in [&customer, &merchant] {
            let (status, answer) = send(&c, t, "POST", "/v1/shipments", &body).await;
            assert_eq!(status, 422, "{key} {answer}");
        }
        let (_, bulk) = send(&c, &merchant, "POST", "/v1/shipments/bulk", &json!({ "rows": [body] })).await;
        assert_eq!(bulk["created"], json!([]), "{bulk}");
    }
    assert_eq!(saved(&c), 0);
}

#[tokio::test]
async fn a_shipment_that_is_not_the_orders_own_is_never_linked() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order, ShipmentStatus::Delivered);

    // Someone else's shipment sits under the key `ready` would use.
    let stranger = token(&c, "customer", Uuid::new_v4(), None);
    let (status, other) = send(&c, &stranger, "POST", "/v1/shipments", &valid_shipment_body()).await;
    assert_eq!(status, 201, "{other}");
    let other_id: Uuid = other["id"].as_str().expect("id").parse().expect("uuid");
    let key = format!("box:{}:r", order["id"].as_str().expect("id"));
    c.repo.shipments.lock().unwrap().iter_mut().find(|s| s.id.inner() == other_id).expect("other")
        .idempotency_key = Some(key);
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0], "r")).await;
    assert_eq!(status, 500, "{answer}");
    let (_, after) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    assert!(after["boxes"][0]["shipment_id"].is_null(), "{after}");

    // And under the packing key, with another price: the order is not linked.
    let id: Uuid = order["id"].as_str().expect("id").parse().expect("uuid");
    let visit: Uuid = order["packing"]["shipment_id"].as_str().expect("id").parse().expect("uuid");
    c.orders.edit(id, |o| o.packing_shipment_id = None);
    c.repo.fees.lock().unwrap().insert(visit, (1, "PHP".into()));
    let (status, answer) = send(&c, &t, "POST", "/v1/box-orders", &order_body("k1")).await;
    assert_eq!(status, 500, "{answer}");
    assert_eq!(c.orders.orders.lock().unwrap()[0].packing_shipment_id, None);
}

#[tokio::test]
async fn sending_needs_the_permission_to_book() {
    let c = ctx();
    let customer = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &customer, "k1").await;
    set_status(&c, &order, ShipmentStatus::Delivered);
    for role in ["dispatcher", "hub_scanner"] {
        let t = token(&c, role, Uuid::new_v4(), None);
        for tail in ["/ready", "/ready/price"] {
            let (status, answer) = send(&c, &t, "POST", &url(&order, tail), &ready_body(&order, &[0], "r")).await;
            assert_eq!(status, 403, "{role} {tail} {answer}");
        }
    }
    assert_eq!(saved(&c), 1);
}

/// One jumbo and one XL, with a tape: 1 000 + 800 + 101 + 500 delivery.
fn mixed_order(key: &str) -> Value {
    let mut body = order_body(key);
    body["boxes"] = json!([{ "size_id": "jumbo", "count": 1 }, { "size_id": "xl", "count": 1 }]);
    body["expected_total_cents"] = json!(2_401);
    body
}

#[tokio::test]
async fn a_refund_is_each_boxs_own_and_comes_off_the_pickup_fee() {
    let c = ctx();
    *c.carriers.refunding.lock().unwrap() = true;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let (_, offers) = send(&c, &t, "POST", "/v1/box-orders/packing-offers", &json!({ "address": address("AE", "Dubai") })).await;
    assert_eq!(offers["partners"][0]["sizes"][0]["refund_cents"], 300, "{offers}");
    let (status, order) = send(&c, &t, "POST", "/v1/box-orders", &mixed_order("k1")).await;
    assert_eq!(status, 201, "{order}");
    assert_eq!((&order["boxes"][0]["credit_cents"], &order["boxes"][1]["credit_cents"]), (&json!(300), &json!(500)));
    set_status(&c, &order, ShipmentStatus::Delivered);

    // By air too.
    for mode in ["air", "sea"] {
        let mut body = ready_body(&order, &[1], "r");
        body["freight_mode"] = json!(mode);
        let (status, price) = send(&c, &t, "POST", &url(&order, "/ready/price"), &body).await;
        assert_eq!((status, &price["amount_cents"]), (200, &json!(7_500)), "{price}");
        assert_eq!((&price["rows"][1]["label"], &price["rows"][1]["amount_cents"]), (&json!("Packing refund"), &json!(-500)));
    }
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[1], "r")).await;
    assert_eq!((status, &sent["fee_cents"]), (201, &json!(7_500)), "{sent}");

    // Cancelled, the box keeps its refund for the next send.
    let id: Uuid = sent["id"].as_str().expect("id").parse().expect("uuid");
    c.repo.shipments.lock().unwrap().iter_mut().find(|s| s.id.inner() == id).expect("box").status =
        ShipmentStatus::Cancelled;
    let (_, open) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    assert_eq!(open["boxes"][1]["credit_cents"], 500, "{open}");
}

#[tokio::test]
async fn own_boxes_get_no_refund() {
    let c = ctx();
    *c.carriers.refunding.lock().unwrap() = true;
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let mut body = mixed_order("k1");
    body["has_packing"] = json!(false);
    body["extras"] = json!([]);
    body["expected_total_cents"] = json!(0);
    let (status, order) = send(&c, &admin, "POST", "/v1/box-orders", &body).await;
    assert_eq!(status, 201, "{order}");
    assert_eq!((&order["boxes"][0]["credit_cents"], &order["boxes"][1]["credit_cents"]), (&json!(0), &json!(0)));
}

#[tokio::test]
async fn a_new_size_at_the_door_keeps_the_booked_refund() {
    let c = ctx();
    let id = Uuid::new_v4();
    c.orders.facts.lock().unwrap().insert(id, RepriceFacts { taken_off_shipping: false, credit_cents: 300, ..facts("pending") });
    let body = json!({ "size_ids": ["xl"], "actor_id": Uuid::new_v4() });
    let (status, answer) = internal(&c, "POST", &format!("/v1/internal/shipments/{id}/box-price"), &body).await;
    // 8 000 less the 300 refund of the booked box and the 500 tier discount.
    assert_eq!((status, &answer["total_cents"]), (200, &json!(7_200)), "{answer}");
    assert_eq!((&answer["rows"][1]["label"], &answer["rows"][1]["amount_cents"]), (&json!("Packing refund"), &json!(-300)));
}

// ── Card or cash ─────────────────────────────────────────────────────────────

/// Stands in for payments.
#[derive(Default)]
struct Bank {
    down: std::sync::atomic::AtomicBool,
    charged: Mutex<Vec<i64>>,
    /// Set: a page asked to close was already paid.
    paid: std::sync::atomic::AtomicBool,
    closed: Mutex<Vec<String>>,
    refunds: Mutex<Vec<Value>>,
}

impl Bank {
    fn set_down(&self, down: bool) {
        self.down.store(down, std::sync::atomic::Ordering::SeqCst);
    }
    fn answer(&self, ok: (axum::http::StatusCode, Value)) -> (axum::http::StatusCode, Json<Value>) {
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
        }
        (ok.0, Json(ok.1))
    }
}

async fn card_ctx() -> (Ctx, Arc<Bank>) {
    let bank = Arc::new(Bank::default());
    let (a, b, c) = (bank.clone(), bank.clone(), bank.clone());
    let app = Router::new()
        .route(
            "/v1/internal/payments/intents",
            post(move |Json(body): Json<Value>| async move {
                a.charged.lock().unwrap().push(body["amount_cents"].as_i64().unwrap_or_default());
                let id = Uuid::new_v4();
                let page = json!({ "intent_id": id, "checkout_url": format!("https://pay.test/{id}") });
                a.answer((axum::http::StatusCode::CREATED, page))
            }),
        )
        .route(
            "/v1/internal/payments/intents/:id/close",
            post(move |Path(id): Path<String>| async move {
                b.closed.lock().unwrap().push(id);
                let outcome = if b.paid.load(std::sync::atomic::Ordering::SeqCst) { "paid" } else { "closed" };
                b.answer((axum::http::StatusCode::OK, json!({ "outcome": outcome })))
            }),
        )
        .route(
            "/v1/internal/payments/refunds",
            post(move |Json(body): Json<Value>| async move {
                if !c.down.load(std::sync::atomic::Ordering::SeqCst) {
                    c.refunds.lock().unwrap().push(body);
                }
                c.answer((axum::http::StatusCode::OK, json!({ "refund": "owed" })))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (build(Some(&url)), bank)
}

fn card_body(key: &str) -> Value {
    let mut body = order_body(key);
    body["currency"] = json!("AED");
    body["payment_method"] = json!("card");
    body
}

async fn card_ordered(c: &Ctx, token: &str, key: &str) -> Value {
    let (status, order) = send(c, token, "POST", "/v1/box-orders", &card_body(key)).await;
    assert_eq!(status, 201, "{order}");
    order
}

fn uuid_of(value: &Value) -> Uuid {
    value.as_str().expect("id").parse().expect("uuid")
}

fn edit_shipment(c: &Ctx, id: Uuid, f: impl FnOnce(&mut Shipment)) {
    f(c.repo.shipments.lock().unwrap().iter_mut().find(|s| s.id.inner() == id).expect("shipment"));
}

/// The bank says the money for this shipment was taken.
async fn pay(c: &Ctx, shipment: &Value) {
    let id = uuid_of(shipment);
    let (mut intent, mut amount) = (Uuid::nil(), 0);
    edit_shipment(c, id, |s| {
        intent = s.payment_intent_id.expect("intent");
        amount = s.booking_amount_cents.expect("amount");
    });
    let event = Event::new(
        "logisticos/payments",
        "payment.intent.captured",
        TENANT,
        PaymentIntentCaptured {
            intent_id: intent,
            purpose: "shipping_fee".into(),
            reference_type: "shipment".into(),
            reference_id: id,
            amount_cents: amount,
            currency: "AED".into(),
        },
    );
    payment_consumer::handle(topics::PAYMENT_INTENT_CAPTURED, serde_json::to_value(event).expect("json"), &c.svc)
        .await
        .expect("captured");
}

async fn read(c: &Ctx, token: &str, order: &Value) -> Value {
    let (status, order) = send(c, token, "GET", &url(order, ""), &Value::Null).await;
    assert_eq!(status, 200, "{order}");
    order
}

fn card_ready(order: &Value, boxes: &[usize], key: &str) -> Value {
    let mut body = ready_body(order, boxes, key);
    body["payment_method"] = json!("card");
    body
}

/// A card order whose packing is paid for and delivered.
async fn paid_and_delivered(c: &Ctx, token: &str) -> Value {
    let order = card_ordered(c, token, "k1").await;
    pay(c, &order["packing"]["shipment_id"]).await;
    set_status(c, &order, ShipmentStatus::Delivered);
    order
}

#[tokio::test]
async fn packing_by_card_waits_then_goes_out() {
    let (c, bank) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let (_, offers) = send(&c, &t, "POST", "/v1/box-orders/packing-offers", &json!({ "address": address("AE", "Dubai") })).await;
    assert_eq!(offers["partners"][0]["card_available"], true, "{offers}");
    let order = card_ordered(&c, &t, "k1").await;
    let payment = &order["packing"]["payment"];
    assert_eq!(order["state"], "packing_ordered");
    assert_eq!((&payment["method"], &payment["status"], &payment["amount_cents"]), (&json!("card"), &json!("waiting"), &json!(2_601)), "{order}");
    assert!(payment["checkout_url"].as_str().is_some_and(|u| u.starts_with("https://pay.test/")), "{order}");
    assert!(payment["pay_until"].is_string());
    assert!(c.events.payload_for(topics::SHIPMENT_CREATED).is_none());

    // The same key is the same order and the same page, whatever it now says.
    let mut again = card_body("k1");
    again["payment_method"] = json!("cash");
    let (_, repeat) = send(&c, &t, "POST", "/v1/box-orders", &again).await;
    assert_eq!(repeat["packing"]["payment"], order["packing"]["payment"]);
    assert_eq!((saved(&c), bank.charged.lock().unwrap().len()), (1, 1));

    pay(&c, &order["packing"]["shipment_id"]).await;
    let paid = read(&c, &t, &order).await;
    let payment = &paid["packing"]["payment"];
    assert_eq!((&payment["status"], &payment["checkout_url"], &payment["pay_until"]), (&json!("paid"), &Value::Null, &Value::Null), "{paid}");
    assert!(c.events.payload_for(topics::SHIPMENT_CREATED).is_some());
}

#[tokio::test]
async fn cash_is_due_until_the_packing_is_delivered() {
    let (c, bank) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let mut body = card_body("k1");
    body.as_object_mut().expect("object").remove("payment_method");
    let (status, order) = send(&c, &t, "POST", "/v1/box-orders", &body).await;
    assert_eq!(status, 201, "{order}");
    let payment = &order["packing"]["payment"];
    assert_eq!((&payment["method"], &payment["status"]), (&json!("cash"), &json!("due")), "{order}");
    set_status(&c, &order, ShipmentStatus::Delivered);
    assert_eq!(read(&c, &t, &order).await["packing"]["payment"]["status"], "paid");
    assert!(bank.charged.lock().unwrap().is_empty());
}

#[tokio::test]
async fn not_paid_in_time_ends_the_order() {
    let (c, _) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = card_ordered(&c, &t, "k1").await;
    assert_eq!(c.svc.sweep_expired_payments(-1).await.expect("sweep"), 1);
    let ended = read(&c, &t, &order).await;
    assert_eq!((&ended["state"], &ended["packing"]["payment"]["status"]), (&json!("cancelled"), &json!("not_paid")), "{ended}");
    assert_eq!(ended["packing"]["payment"]["checkout_url"], Value::Null);

    // A ready box is free again, and still says it was not paid.
    let order = card_ordered(&c, &t, "k2").await;
    pay(&c, &order["packing"]["shipment_id"]).await;
    set_status(&c, &order, ShipmentStatus::Delivered);
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &card_ready(&order, &[0], "r1")).await;
    assert_eq!(status, 201, "{sent}");
    assert!(sent["checkout_url"].is_string(), "{sent}");
    let (_, repeat) = send(&c, &t, "POST", &url(&order, "/ready"), &card_ready(&order, &[0], "r1")).await;
    assert_eq!(repeat["checkout_url"], sent["checkout_url"]);
    assert_eq!(c.svc.sweep_expired_payments(-1).await.expect("sweep"), 1);
    let open = read(&c, &t, &order).await;
    let first = &open["boxes"][0];
    assert_eq!((&first["shipment_id"], &first["payment"]["status"]), (&Value::Null, &json!("not_paid")), "{open}");
    let (status, again) = send(&c, &t, "POST", &url(&order, "/ready"), &card_ready(&order, &[0], "r2")).await;
    assert_eq!(status, 201, "{again}");
}

#[tokio::test]
async fn cancelling_a_paid_order_refunds_it() {
    let (c, _) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = card_ordered(&c, &t, "k1").await;
    pay(&c, &order["packing"]["shipment_id"]).await;
    let (status, cancelled) = send(&c, &t, "POST", &url(&order, "/cancel"), &json!({})).await;
    assert_eq!((status, &cancelled["packing"]["payment"]["status"]), (200, &json!("refunded")), "{cancelled}");
    // Payments refunds on this.
    assert!(c.events.payload_for(topics::SHIPMENT_CANCELLED).is_some());
}

/// The data of every `shipment.cancelled` sent.
fn cancellations(c: &Ctx) -> Vec<Value> {
    c.events
        .records
        .lock()
        .unwrap()
        .iter()
        .filter(|(topic, _, _)| topic == topics::SHIPMENT_CANCELLED)
        .map(|(_, _, payload)| serde_json::from_str::<Value>(payload).expect("json")["data"].clone())
        .collect()
}

async fn reschedule(c: &Ctx, shipment: Uuid) -> Result<(), AppError> {
    c.svc
        .reschedule(RescheduleShipmentCommand {
            shipment_id: shipment,
            preferred_date: Utc::now().date_naive(),
            preferred_time_slot: None,
            reason: "try again".into(),
            acting_as: ActingAs::System,
        })
        .await
}

#[tokio::test]
async fn cancelling_after_a_failed_visit_ends_the_visit_and_refunds_it() {
    let (c, bank) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = card_ordered(&c, &t, "k1").await;
    pay(&c, &order["packing"]["shipment_id"]).await;
    set_status(&c, &order, ShipmentStatus::Failed);
    let visit = uuid_of(&order["packing"]["shipment_id"]);

    // Nothing to ask of payments here: it refunds on the event.
    bank.set_down(true);
    let (status, cancelled) = send(&c, &t, "POST", &url(&order, "/cancel"), &json!({})).await;
    assert_eq!(status, 200, "{cancelled}");
    assert_eq!((&cancelled["state"], &cancelled["packing"]["status"]), (&json!("cancelled"), &json!("cancelled")), "{cancelled}");
    assert_eq!(cancelled["packing"]["payment"]["status"], "refunded", "{cancelled}");
    let sent = cancellations(&c);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["shipment_id"], order["packing"]["shipment_id"]);
    assert!(sent[0].get("retention_bps").is_none(), "{sent:?}");
    assert!(matches!(reschedule(&c, visit).await, Err(AppError::BusinessRule(_))));
}

#[tokio::test]
async fn a_cancel_that_stopped_half_way_is_finished_by_the_next() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order, ShipmentStatus::Returned);
    c.orders.mark_fails.store(true, std::sync::atomic::Ordering::SeqCst);
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/cancel"), &json!({})).await;
    assert_eq!(status, 500, "{answer}");
    assert!(c.orders.orders.lock().unwrap()[0].cancelled_at.is_none());

    let (status, cancelled) = send(&c, &t, "POST", &url(&order, "/cancel"), &json!({})).await;
    assert_eq!((status, &cancelled["state"]), (200, &json!("cancelled")), "{cancelled}");
    assert!(c.orders.orders.lock().unwrap()[0].cancelled_at.is_some());
    assert_eq!(cancellations(&c).len(), 1);
}

#[tokio::test]
async fn a_visit_planned_again_is_not_cancelled_as_a_failed_one() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    let visit = uuid_of(&order["packing"]["shipment_id"]);
    let refused = c.svc.cancel_failed_visit(visit, "Box order cancelled", &ActingAs::System).await;
    assert!(matches!(refused, Err(AppError::BusinessRule(_))), "{refused:?}");
    assert!(cancellations(&c).is_empty());
}

#[tokio::test]
async fn nobody_else_repeating_ready_gets_the_bank_page() {
    let (c, _) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = paid_and_delivered(&c, &t).await;
    let body = card_ready(&order, &[0], "r");
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &body).await;
    assert_eq!(status, 201, "{sent}");
    assert!(sent["checkout_url"].is_string(), "{sent}");
    let mut repeat = body.clone();
    repeat.as_object_mut().expect("object").remove("payment_method");
    for other in [token(&c, "admin", Uuid::new_v4(), None), token(&c, "partner", Uuid::new_v4(), Some(CARRIER))] {
        let (status, answer) = send(&c, &other, "POST", &url(&order, "/ready"), &repeat).await;
        assert_eq!((status, &answer["id"]), (201, &sent["id"]), "{answer}");
        assert!(!answer.to_string().contains("pay.test"), "{answer}");
    }
}

#[tokio::test]
async fn a_box_is_changed_to_cash_and_one_already_paid_is_not() {
    let (c, bank) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = paid_and_delivered(&c, &t).await;
    let (_, first) = send(&c, &t, "POST", &url(&order, "/ready"), &card_ready(&order, &[0], "a")).await;
    let (status, cash) = send(&c, &t, "POST", &url(&order, "/pay-cash"), &json!({ "shipment_id": first["id"] })).await;
    assert_eq!(status, 200, "{cash}");
    let payment = &cash["boxes"][0]["payment"];
    assert_eq!((&payment["method"], &payment["status"]), (&json!("cash"), &json!("due")), "{cash}");

    let (status, second) = send(&c, &t, "POST", &url(&order, "/ready"), &card_ready(&order, &[1], "b")).await;
    assert_eq!(status, 201, "{second}");
    bank.paid.store(true, std::sync::atomic::Ordering::SeqCst);
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/pay-cash"), &json!({ "shipment_id": second["id"] })).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("ALREADY_PAID")), "{answer}");
}

#[tokio::test]
async fn an_order_is_not_closed_while_a_box_waits_for_its_payment() {
    let (c, _) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = paid_and_delivered(&c, &t).await;
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &card_ready(&order, &[0], "a")).await;
    assert_eq!(status, 201, "{sent}");
    let waiting = read(&c, &t, &order).await;
    assert_eq!((&waiting["state"], &waiting["can_close"]), (&json!("with_customer"), &json!(false)), "{waiting}");
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/close"), &json!({})).await;
    assert_eq!(status, 422, "{answer}");

    pay(&c, &sent["id"]).await;
    assert_eq!(read(&c, &t, &order).await["can_close"], true);
    let (status, closed) = send(&c, &t, "POST", &url(&order, "/close"), &json!({})).await;
    assert_eq!((status, &closed["state"]), (200, &json!("closed")), "{closed}");
}

#[tokio::test]
async fn payments_being_down_leaves_nothing_behind() {
    let (c, bank) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    bank.set_down(true);
    let (status, answer) = send(&c, &t, "POST", "/v1/box-orders", &card_body("k1")).await;
    assert_eq!(status, 503, "{answer}");
    assert_eq!((saved(&c), c.orders.orders.lock().unwrap().len()), (0, 0));
    bank.set_down(false);
    card_ordered(&c, &t, "k1").await;
}

#[tokio::test]
async fn only_the_customer_may_choose_card() {
    let (c, bank) = card_ctx().await;
    let customer = token(&c, "customer", Uuid::new_v4(), None);
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let partner = token(&c, "partner", Uuid::new_v4(), Some(CARRIER));
    for t in [&admin, &partner] {
        let (status, answer) = send(&c, t, "POST", "/v1/box-orders", &card_body("k1")).await;
        assert_eq!((status, &answer["error"]["code"]), (422, &json!("CARD_NOT_AVAILABLE")), "{answer}");
        let (_, offers) = send(&c, t, "POST", "/v1/box-orders/packing-offers", &json!({ "address": address("AE", "Dubai") })).await;
        assert_eq!(offers["partners"][0]["card_available"], false, "{offers}");
    }
    assert_eq!(saved(&c), 0);

    let order = paid_and_delivered(&c, &customer).await;
    let (_, price) = send(&c, &customer, "POST", &url(&order, "/ready/price"), &ready_body(&order, &[0], "r")).await;
    assert_eq!(price["card_available"], true, "{price}");
    let (_, price) = send(&c, &admin, "POST", &url(&order, "/ready/price"), &ready_body(&order, &[0], "r")).await;
    assert_eq!(price["card_available"], false, "{price}");
    let (status, answer) = send(&c, &admin, "POST", &url(&order, "/ready"), &card_ready(&order, &[0], "r")).await;
    assert_eq!((status, &answer["error"]["code"]), (422, &json!("CARD_NOT_AVAILABLE")), "{answer}");
    assert_eq!((saved(&c), bank.charged.lock().unwrap().len()), (1, 1));
}

#[tokio::test]
async fn card_is_off_for_a_company_that_has_not_switched_it_on() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let mut body = order_body("k1");
    body["payment_method"] = json!("card");
    let (status, answer) = send(&c, &t, "POST", "/v1/box-orders", &body).await;
    assert_eq!((status, &answer["error"]["code"]), (422, &json!("CARD_NOT_AVAILABLE")), "{answer}");
    assert_eq!((saved(&c), c.orders.orders.lock().unwrap().len()), (0, 0));
    let (_, offers) = send(&c, &t, "POST", "/v1/box-orders/packing-offers", &json!({ "address": address("AE", "Dubai") })).await;
    assert_eq!(offers["partners"][0]["card_available"], false, "{offers}");
}

#[tokio::test]
async fn a_price_of_zero_cannot_be_paid_by_card() {
    let (c, bank) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    // The 300 refund of the box covers the whole price.
    *c.carriers.refunding.lock().unwrap() = true;
    let order = paid_and_delivered(&c, &t).await;
    *c.carriers.cheap.lock().unwrap() = true;
    let mut body = card_ready(&order, &[0], "r");
    body["expected_fee_cents"] = json!(0);
    let (_, price) = send(&c, &t, "POST", &url(&order, "/ready/price"), &body).await;
    assert_eq!(price["card_available"], false, "{price}");
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/ready"), &body).await;
    assert_eq!((status, &answer["error"]["code"]), (422, &json!("CARD_NOT_AVAILABLE")), "{answer}");
    assert_eq!((saved(&c), bank.charged.lock().unwrap().len()), (1, 1));
}

#[tokio::test]
async fn packing_refund_lowers_a_card_price_too() {
    let (c, bank) = card_ctx().await;
    *c.carriers.refunding.lock().unwrap() = true;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = paid_and_delivered(&c, &t).await;
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &card_ready(&order, &[0, 1], "r")).await;
    assert_eq!((status, &sent["fee_cents"]), (201, &json!(19_400)), "{sent}");
    assert_eq!(bank.charged.lock().unwrap().last(), Some(&19_400));
    // Both boxes are on one shipment and show its total.
    let open = read(&c, &t, &order).await;
    for b in open["boxes"].as_array().expect("boxes") {
        assert_eq!((&b["payment"]["status"], &b["payment"]["amount_cents"]), (&json!("waiting"), &json!(19_400)), "{open}");
    }
}

#[tokio::test]
async fn the_bank_page_is_shown_to_the_customer_only() {
    let (c, _) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = card_ordered(&c, &t, "k1").await;
    assert!(order["packing"]["payment"]["checkout_url"].is_string());
    for other in [token(&c, "admin", Uuid::new_v4(), None), token(&c, "partner", Uuid::new_v4(), Some(CARRIER))] {
        let one = read(&c, &other, &order).await;
        let (_, list) = send(&c, &other, "GET", "/v1/box-orders", &Value::Null).await;
        for seen in [&one, &list["data"][0]] {
            assert_eq!(seen["packing"]["payment"]["status"], "waiting", "{seen}");
            assert!(!seen.to_string().contains("pay.test"), "{seen}");
        }
    }
    let (_, list) = send(&c, &t, "GET", "/v1/box-orders", &Value::Null).await;
    assert!(list["data"][0]["packing"]["payment"]["checkout_url"].is_string(), "{list}");
}

#[tokio::test]
async fn the_customer_changes_an_unpaid_order_to_cash() {
    let (c, bank) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = card_ordered(&c, &t, "k1").await;
    let body = json!({ "shipment_id": order["packing"]["shipment_id"] });
    let (status, cash) = send(&c, &t, "POST", &url(&order, "/pay-cash"), &body).await;
    assert_eq!(status, 200, "{cash}");
    let payment = &cash["packing"]["payment"];
    assert_eq!((&payment["method"], &payment["status"], &payment["checkout_url"]), (&json!("cash"), &json!("due"), &Value::Null), "{cash}");
    assert_eq!(bank.closed.lock().unwrap().len(), 1);
    assert!(c.events.payload_for(topics::SHIPMENT_CREATED).is_some());
}

#[tokio::test]
async fn another_customer_cannot_change_it_to_cash() {
    let (c, bank) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = card_ordered(&c, &t, "k1").await;
    let body = json!({ "shipment_id": order["packing"]["shipment_id"] });
    let stranger = token(&c, "customer", Uuid::new_v4(), None);
    let (status, answer) = send(&c, &stranger, "POST", &url(&order, "/pay-cash"), &body).await;
    assert_eq!(status, 404, "{answer}");
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let (status, answer) = send(&c, &admin, "POST", &url(&order, "/pay-cash"), &body).await;
    assert_eq!(status, 403, "{answer}");
    assert!(bank.closed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_shipment_of_another_order_cannot_be_changed_to_cash() {
    let (c, bank) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = card_ordered(&c, &t, "k1").await;
    let other = card_ordered(&c, &t, "k2").await;
    for id in [other["packing"]["shipment_id"].clone(), json!(Uuid::new_v4())] {
        let (status, answer) = send(&c, &t, "POST", &url(&order, "/pay-cash"), &json!({ "shipment_id": id })).await;
        assert_eq!(status, 404, "{answer}");
    }
    assert!(bank.closed.lock().unwrap().is_empty());

    // A cancelled one is the order's own, and is refused plainly.
    edit_shipment(&c, uuid_of(&order["packing"]["shipment_id"]), |s| s.status = ShipmentStatus::Cancelled);
    let body = json!({ "shipment_id": order["packing"]["shipment_id"] });
    let (status, answer) = send(&c, &t, "POST", &url(&order, "/pay-cash"), &body).await;
    assert_eq!(status, 422, "{answer}");
}

#[tokio::test]
async fn a_box_paid_by_card_that_is_bigger_owes_the_difference() {
    let c = ctx();
    let id = Uuid::new_v4();
    let price = format!("/v1/internal/shipments/{id}/box-price");
    // Jumbo is 8 500 and XL 6 500 after the packing credit and the discount.
    for (size, due) in [("jumbo", 500), ("xl", 0)] {
        c.orders.facts.lock().unwrap().insert(id, RepriceFacts { paid_cents: Some(8_000), ..facts("pending") });
        let body = json!({ "size_ids": [size], "actor_id": Uuid::new_v4() });
        let (status, answer) = internal(&c, "POST", &price, &body).await;
        assert_eq!((status, &answer["due_cents"], &answer["paid_cents"]), (200, &json!(due), &json!(8_000)), "{answer}");
    }
    c.orders.facts.lock().unwrap().insert(id, facts("pending"));
    let body = json!({ "size_ids": ["jumbo"], "actor_id": Uuid::new_v4() });
    let (_, answer) = internal(&c, "POST", &price, &body).await;
    assert_eq!(answer["due_cents"], 8_500);
    assert!(answer.get("paid_cents").is_none(), "{answer}");
}

// ── A status set by staff ────────────────────────────────────────────────────

async fn set_by_staff(c: &Ctx, shipment: Uuid, status: ShipmentStatus) -> Result<(), AppError> {
    c.svc.override_status(shipment, status, "staff", &ActingAs::System, None).await
}

fn status_of(c: &Ctx, id: Uuid) -> ShipmentStatus {
    c.repo.shipments.lock().unwrap().iter().find(|s| s.id.inner() == id).expect("shipment").status
}

#[tokio::test]
async fn staff_cancelling_a_card_order_before_it_is_done_refunds_it_once() {
    for from in [ShipmentStatus::Pending, ShipmentStatus::PickupAssigned, ShipmentStatus::Failed] {
        let (c, _) = card_ctx().await;
        let t = token(&c, "customer", Uuid::new_v4(), None);
        let order = card_ordered(&c, &t, "k1").await;
        pay(&c, &order["packing"]["shipment_id"]).await;
        set_status(&c, &order, from);
        let visit = uuid_of(&order["packing"]["shipment_id"]);

        set_by_staff(&c, visit, ShipmentStatus::Cancelled).await.expect("cancelled");
        set_by_staff(&c, visit, ShipmentStatus::Cancelled).await.expect("again");
        let sent = cancellations(&c);
        assert_eq!(sent.len(), 1, "{from:?}");
        assert!(sent[0].get("retention_bps").is_none(), "{sent:?}");
        assert_eq!(read(&c, &t, &order).await["packing"]["payment"]["status"], "refunded");

        // The money went back: the order cannot be brought to life.
        let refused = set_by_staff(&c, visit, ShipmentStatus::Pending).await;
        assert!(matches!(refused, Err(AppError::BusinessRule(_))), "{refused:?}");
        assert_eq!(status_of(&c, visit), ShipmentStatus::Cancelled);
    }
}

#[tokio::test]
async fn a_card_order_cancelled_before_it_was_paid_is_not_reopened() {
    let (c, _) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = card_ordered(&c, &t, "k1").await;
    let visit = uuid_of(&order["packing"]["shipment_id"]);
    set_by_staff(&c, visit, ShipmentStatus::Cancelled).await.expect("cancelled");
    let refused = set_by_staff(&c, visit, ShipmentStatus::Confirmed).await;
    assert!(matches!(refused, Err(AppError::BusinessRule(_))), "{refused:?}");
    assert_eq!(status_of(&c, visit), ShipmentStatus::Cancelled);
}

#[tokio::test]
async fn staff_cannot_cancel_a_card_order_already_booked_for_the_partner() {
    let (c, _) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = paid_and_delivered(&c, &t).await;
    let visit = uuid_of(&order["packing"]["shipment_id"]);
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &card_ready(&order, &[0], "a")).await;
    assert_eq!(status, 201, "{sent}");
    pay(&c, &sent["id"]).await;
    let id = uuid_of(&sent["id"]);

    // Collected once, then failed: only the timeline says so, here without the pickup step.
    edit_shipment(&c, id, |s| s.status = ShipmentStatus::Failed);
    c.repo.timeline.lock().unwrap().insert((id, "at_hub".into()));
    for (shipment, now) in [(visit, ShipmentStatus::Delivered), (id, ShipmentStatus::Failed)] {
        let refused = set_by_staff(&c, shipment, ShipmentStatus::Cancelled).await;
        assert!(matches!(refused, Err(AppError::BusinessRule(_))), "{refused:?}");
        assert_eq!(status_of(&c, shipment), now);
    }
    // The same once a new visit is planned, for the customer too.
    edit_shipment(&c, id, |s| s.status = ShipmentStatus::Confirmed);
    let (status, answer) = send(&c, &t, "POST", &format!("/v1/shipments/{id}/cancel"), &json!({ "reason": "changed my mind" })).await;
    assert_eq!(status, 422, "{answer}");
    assert_eq!(status_of(&c, id), ShipmentStatus::Confirmed);
    assert!(cancellations(&c).is_empty());
}

#[tokio::test]
async fn staff_cancelling_a_cash_order_stops_the_driver_and_it_stays_cancelled() {
    let (c, _) = card_ctx().await;
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let mut body = card_body("k1");
    body["payment_method"] = json!("cash");
    let (status, order) = send(&c, &t, "POST", "/v1/box-orders", &body).await;
    assert_eq!(status, 201, "{order}");
    let visit = uuid_of(&order["packing"]["shipment_id"]);
    for _ in 0..2 {
        set_by_staff(&c, visit, ShipmentStatus::Cancelled).await.expect("cancelled");
    }
    assert_eq!(cancellations(&c).len(), 1);
    let refused = set_by_staff(&c, visit, ShipmentStatus::Pending).await;
    assert!(matches!(refused, Err(AppError::BusinessRule(_))), "{refused:?}");
    assert_eq!(status_of(&c, visit), ShipmentStatus::Cancelled);
}

// ── Whether carrier is told the order already exists ─────────────────────────

/// `placed_order` of each offers question, in order.
fn placed(c: &Ctx) -> Vec<Value> {
    c.carriers.asked.lock().unwrap().iter().map(|q| q["placed_order"].clone()).collect()
}

#[tokio::test]
async fn a_staff_order_with_own_boxes_is_not_marked_as_placed() {
    let c = ctx();
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let mut body = order_body("k1");
    body["has_packing"] = json!(false);
    body["extras"] = json!([]);
    body["expected_total_cents"] = json!(0);
    let (status, order) = send(&c, &admin, "POST", "/v1/box-orders", &body).await;
    assert_eq!(status, 201, "{order}");
    assert_eq!(*c.carriers.sized.lock().unwrap(), [(Some(3), false)]);
}

#[tokio::test]
async fn a_placed_order_is_marked_even_when_its_price_hold_ended() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order, ShipmentStatus::Delivered);
    let id: Uuid = order["id"].as_str().expect("id").parse().expect("uuid");
    c.orders.edit(id, |o| o.created_at = Utc::now() - Duration::days(32));
    let body = ready_body(&order, &[0], "r");
    let (status, price) = send(&c, &t, "POST", &url(&order, "/ready/price"), &body).await;
    assert_eq!(status, 200, "{price}");
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &body).await;
    assert_eq!(status, 201, "{sent}");
    assert_eq!(placed(&c), [json!(true), json!(true)]);
    assert!(c.carriers.asked.lock().unwrap().iter().all(|q| q.get("rate_version").is_none()));
}

#[tokio::test]
async fn a_new_price_at_pickup_is_marked_as_placed() {
    // Already booked, so accepted work, with or without a box order.
    let c = ctx();
    let id = Uuid::new_v4();
    c.orders.facts.lock().unwrap().insert(id, facts("pickup_assigned"));
    let (status, answer) =
        internal(&c, "GET", &format!("/v1/internal/shipments/{id}/box-sizes"), &Value::Null).await;
    assert_eq!(status, 200, "{answer}");
    let body = json!({ "size_ids": ["jumbo"], "actor_id": Uuid::new_v4() });
    let (status, answer) =
        internal(&c, "POST", &format!("/v1/internal/shipments/{id}/box-price"), &body).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(*c.carriers.sized.lock().unwrap(), [(Some(3), true)]);
    assert_eq!(placed(&c), [json!(true)]);
}

#[tokio::test]
async fn a_partner_cannot_widen_its_list_with_carrier_id() {
    let c = ctx();
    let customer = token(&c, "customer", Uuid::new_v4(), None);
    ordered(&c, &customer, "k1").await;
    let own = token(&c, "partner", Uuid::new_v4(), Some(CARRIER));
    let rival = token(&c, "partner", Uuid::new_v4(), Some(RIVAL));
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    // A partner's own claim wins; staff may narrow to one partner; a customer's
    // list is their own whatever they name.
    for (t, named, total) in [
        (&own, RIVAL, 1),
        (&rival, CARRIER, 0),
        (&admin, CARRIER, 1),
        (&admin, RIVAL, 0),
        (&customer, RIVAL, 1),
    ] {
        let uri = format!("/v1/box-orders?carrier_id={named}");
        let (status, list) = send(&c, t, "GET", &uri, &Value::Null).await;
        assert_eq!((status, &list["total"]), (200, &json!(total)), "{named} {list}");
    }
}

#[tokio::test]
async fn a_new_order_for_a_partner_with_no_box_sizes_says_choose_again() {
    let c = ctx();
    *c.carriers.gone.lock().unwrap() = true;
    let admin = token(&c, "admin", Uuid::new_v4(), None);
    let mut body = order_body("k1");
    body["has_packing"] = json!(false);
    body["extras"] = json!([]);
    body["expected_total_cents"] = json!(0);
    let (status, answer) = send(&c, &admin, "POST", "/v1/box-orders", &body).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("PARTNER_UNAVAILABLE")), "{answer}");
    assert_eq!(*c.carriers.sized.lock().unwrap(), [(Some(3), false)]);
    assert!(c.orders.orders.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_placed_order_is_left_alone_when_its_box_sizes_are_missing() {
    let c = ctx();
    let t = token(&c, "customer", Uuid::new_v4(), None);
    let order = ordered(&c, &t, "k1").await;
    set_status(&c, &order, ShipmentStatus::Delivered);
    let (status, sent) = send(&c, &t, "POST", &url(&order, "/ready"), &ready_body(&order, &[0], "r")).await;
    assert_eq!(status, 201, "{sent}");
    let id: Uuid = sent["id"].as_str().expect("id").parse().expect("uuid");
    c.orders.facts.lock().unwrap().insert(id, facts("pickup_assigned"));
    let (_, before) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;

    *c.carriers.gone.lock().unwrap() = true;
    let (status, answer) =
        internal(&c, "GET", &format!("/v1/internal/shipments/{id}/box-sizes"), &Value::Null).await;
    assert_eq!((status, &answer["error"]["code"]), (409, &json!("PARTNER_UNAVAILABLE")), "{answer}");
    let (_, after) = send(&c, &t, "GET", &url(&order, ""), &Value::Null).await;
    assert_eq!(before, after);
    assert!(c.orders.stored.lock().unwrap().is_empty());
}
