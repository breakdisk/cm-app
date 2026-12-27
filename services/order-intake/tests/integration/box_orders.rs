//! Box orders through the real router: packing ordered, then "ready". The
//! carrier's answers and the order storage are doubles.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use logisticos_order_intake::{
    application::services::box_order_service::{
        BoxOrderRecord, BoxOrderRepository, Claim, NewBoxPrice, OrderFilter, PackingShipment, RepriceFacts,
    },
    domain::value_objects::{
        box_offer::{
            BoxOffer, BoxOfferQuery, BoxOffers, BoxPricer, BoxPricerError, BoxSizeInfo, BoxSizes, OfferFrom,
            OfferTo, PackingExtra, PackingOffers, PackingPartner, PackingQuery, PackingSize,
        },
        customer_price::{DiscountRequest, Discounter, Discounts, PriceRow},
    },
};
use uuid::Uuid;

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
}

impl Orders {
    fn filled(&self, mut o: BoxOrderRecord) -> BoxOrderRecord {
        let shipments = self.shipments.shipments.lock().unwrap();
        let find = |id: Uuid| shipments.iter().find(|s| s.id.inner() == id);
        o.packing_shipment = o.packing_shipment_id.and_then(find).map(|s| PackingShipment {
            tracking_number: s.awb.as_str().to_owned(),
            status: format!("{:?}", s.status).to_lowercase(),
        });
        for b in &mut o.boxes {
            // A cancelled shipment sent nothing.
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
    /// Set: the partner accepts level discounts.
    accepting: Mutex<bool>,
    asked: Mutex<Vec<Value>>,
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
        if *self.refunding.lock().unwrap() {
            for p in &mut partners {
                p.taken_off_shipping = false;
                p.sizes[0].refund_cents = 300;
                p.sizes.push(PackingSize { id: "xl".into(), name: "XL".into(), box_cents: 800, refund_cents: 500, shipping_from_cents: 8_000, ..Default::default() });
            }
        }
        Ok(PackingOffers { partners })
    }
    async fn box_sizes(&self, _: Uuid, _: Uuid, _: Option<i32>) -> Result<BoxSizes, BoxPricerError> {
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
    levels: Arc<Levels>,
}

fn ctx() -> Ctx {
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL_SECRET);
    let repo = Arc::new(InMemoryShipmentRepository::new());
    let events = Arc::new(RecordingEventPublisher::new());
    let carriers = Arc::new(Carriers { packing_version: Mutex::new(3), refunding: Default::default(), accepting: Default::default(), asked: Default::default() });
    let orders = Arc::new(Orders { shipments: repo.clone(), ..Default::default() });
    let mut svc = ShipmentService::new(
        Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
        Arc::clone(&events) as Arc<dyn EventPublisher>,
        Arc::new(PassthroughNormalizer),
        Arc::new(MockAwbGenerator::default()),
        None,
        None,
        Default::default(),
        Default::default(),
    );
    svc.box_pricer = Arc::clone(&carriers) as Arc<dyn BoxPricer>;
    let levels = Arc::new(Levels::default());
    svc.discounter = Arc::clone(&levels) as Arc<dyn Discounter>;
    let state = AppState {
        query: Arc::new(ShipmentQueryService::new(Arc::clone(&repo) as Arc<dyn ShipmentRepository>)),
        svc: Arc::new(svc),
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
        levels,
    }
}

fn token(c: &Ctx, role: &str, user: Uuid, pid: Option<Uuid>) -> String {
    let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        user, TENANT, "test-tenant".into(), "starter".into(), format!("{role}@test.local"),
        vec![role.to_string()], permissions, 3600,
    )
    .with_partner(pid);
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
        unpaid_online: true,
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
        RepriceFacts { unpaid_online: false, ..facts("pending") },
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
