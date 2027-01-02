//! A box booked with a partner's saved rate. The rate lookup is a double.

use std::sync::atomic::{AtomicUsize, Ordering};

use logisticos_events::topics;
use logisticos_order_intake::{
    domain::value_objects::{
        box_offer::{BoxOffer, BoxOfferQuery, BoxOffers, BoxPricer, BoxPricerError},
        customer_price::{DiscountRequest, Discounter, Discounts, PriceRow},
    },
    infrastructure::http::{CarrierClient, PromotionsClient},
};

use super::*;

const CARRIER: uuid::Uuid = uuid::Uuid::from_u128(0xA7);
const ORIGIN: &str = "UAE - Dubai";
const UNAVAILABLE: &str = "PARTNER_UNAVAILABLE";

fn offer(total: i64, currency: &str) -> BoxOffer {
    BoxOffer {
        carrier_id: CARRIER,
        carrier_name: "Atlas".into(),
        origin_name: ORIGIN.into(),
        rate_version: 3,
        member_discounts: true,
        currency: currency.into(),
        transit_days: "18-28".into(),
        total_cents: total,
        rows: vec![
            PriceRow { label: "Sea freight".into(), note: "Jumbo x 1".into(), amount_cents: total - 4_000 },
            PriceRow { label: "Philippine delivery".into(), note: "Metro Cebu".into(), amount_cents: 4_000 },
        ],
    }
}

fn offers(list: Vec<BoxOffer>) -> Result<BoxOffers, BoxPricerError> {
    Ok(BoxOffers { has_rates: true, offers: list, reason: None })
}

struct Pricer {
    answer: Mutex<Result<BoxOffers, BoxPricerError>>,
    asked: Mutex<Vec<Value>>,
}

impl Pricer {
    fn set(&self, answer: Result<BoxOffers, BoxPricerError>) {
        *self.answer.lock().unwrap() = answer;
    }
    fn calls(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

#[async_trait]
impl BoxPricer for Pricer {
    async fn offers(&self, query: &BoxOfferQuery) -> Result<BoxOffers, BoxPricerError> {
        self.asked.lock().unwrap().push(serde_json::to_value(query).expect("query"));
        self.answer.lock().unwrap().clone()
    }
}

/// 10 % tier off, and 100 points worth 1 000 when asked for.
#[derive(Default)]
struct Loyalty {
    spends: AtomicUsize,
}

#[async_trait]
impl Discounter for Loyalty {
    async fn price(&self, req: DiscountRequest<'_>) -> Option<Discounts> {
        let points = if req.redeem_points { 100 } else { 0 };
        Some(Discounts { tier_off_cents: req.gross_cents / 10, points_off_cents: points * 10, points_spent: points })
    }
    async fn spend(&self, req: DiscountRequest<'_>, _: uuid::Uuid) -> Option<Discounts> {
        self.spends.fetch_add(1, Ordering::SeqCst);
        self.price(req).await
    }
    async fn release(&self, _: uuid::Uuid) {}
}

struct Ctx {
    server: TestClient,
    jwt: JwtService,
    repo: Arc<InMemoryShipmentRepository>,
    events: Arc<RecordingEventPublisher>,
    pricer: Arc<Pricer>,
    loyalty: Arc<Loyalty>,
}

fn ctx_with(box_pricer: Option<Arc<dyn BoxPricer>>) -> Ctx {
    ctx_of(box_pricer, None)
}

fn ctx_discounted(discounter: Arc<dyn Discounter>) -> Ctx {
    ctx_of(None, Some(discounter))
}

fn ctx_of(box_pricer: Option<Arc<dyn BoxPricer>>, discounter: Option<Arc<dyn Discounter>>) -> Ctx {
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL_SECRET);
    let repo = Arc::new(InMemoryShipmentRepository::new());
    let events = Arc::new(RecordingEventPublisher::new());
    let pricer = Arc::new(Pricer { answer: Mutex::new(offers(vec![offer(50_000, "PHP")])), asked: Default::default() });
    let loyalty = Arc::new(Loyalty::default());
    let mut svc = ShipmentService::new(
        Arc::clone(&repo) as Arc<dyn ShipmentRepository>,
        Arc::clone(&events) as Arc<dyn EventPublisher>,
        Arc::new(PassthroughNormalizer),
        Arc::new(MockAwbGenerator::default()),
        Some(PaymentCapability {
            client: Arc::new(PaymentsClient::new("http://127.0.0.1:1")),
            quote_token_secret: TEST_QUOTE_TOKEN_SECRET.to_string(),
            shipment_return_url_base: TEST_SHIPMENT_RETURN_URL_BASE.to_string(),
        }),
        None,
        Default::default(),
        Default::default(),
    );
    svc.box_pricer = box_pricer.unwrap_or_else(|| Arc::clone(&pricer) as Arc<dyn BoxPricer>);
    svc.discounter = discounter.unwrap_or_else(|| Arc::clone(&loyalty) as Arc<dyn Discounter>);
    let state = AppState {
        query: Arc::new(ShipmentQueryService::new(Arc::clone(&repo) as Arc<dyn ShipmentRepository>)),
        svc: Arc::new(svc),
        jwt: Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400)),
        pool: sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("lazy pool"),
            box_repo: std::sync::Arc::new(logisticos_order_intake::infrastructure::db::box_orders::PgBoxOrderRepository {
                pool: sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy pool"),
            }),
    };
    Ctx {
        server: TestClient::new(router(state)),
        jwt: JwtService::new(TEST_JWT_SECRET, 3600, 86400),
        repo,
        events,
        pricer,
        loyalty,
    }
}

fn ctx() -> Ctx {
    ctx_with(None)
}

fn token(c: &Ctx, role: &str, currency: Option<&str>) -> String {
    let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        uuid::Uuid::new_v4(), uuid::Uuid::from_u128(0x7E), "test-tenant".into(), "starter".into(),
        format!("{role}@test.local"), vec![role.to_string()], permissions, 3600,
    )
    .with_currency(currency.map(str::to_string));
    c.jwt.issue_access_token(claims).expect("token")
}

fn customer(c: &Ctx) -> String {
    token(c, "customer", None)
}

async fn post(c: &Ctx, token: &str, uri: &str, body: &Value) -> (u16, Value) {
    let resp = c
        .server
        .post(uri)
        .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
        .json(body)
        .await;
    (resp.status_code().as_u16(), serde_json::from_slice(&resp.bytes).unwrap_or(Value::Null))
}

/// The app's box from Dubai to Cebu, with no partner.
fn box_body() -> Value {
    let mut body = valid_shipment_body();
    body["origin"]["city"] = json!("Dubai");
    body["origin"]["country_code"] = json!("AE");
    body["destination"]["city"] = json!("Cebu City");
    body["destination"]["province"] = json!("Cebu");
    body["service_type"] = json!("balikbayan");
    body["weight_grams"] = json!(20_000);
    body["pieces"] = json!([{ "weight_grams": 20_000, "length_cm": 61, "width_cm": 61, "height_cm": 62 }]);
    body["declared_value_cents"] = json!(92_400);
    body
}

fn partner_body(shown: i64) -> Value {
    let mut body = box_body();
    body["partner"] = json!({ "carrier_id": CARRIER, "origin_name": ORIGIN, "currency": "PHP" });
    body["expected_fee_cents"] = json!(shown);
    body
}

fn created_event(c: &Ctx) -> Value {
    serde_json::from_str(&c.events.payload_for(topics::SHIPMENT_CREATED).expect("event")).expect("json")
}

fn saved(c: &Ctx) -> usize {
    c.repo.shipments.lock().unwrap().len()
}

// 50 000 less the 10 % tier.
const NET: i64 = 45_000;

#[tokio::test]
async fn without_a_partner_the_price_and_booking_are_as_before() {
    let c = ctx();
    let t = customer(&c);
    let (status, price) = post(&c, &t, "/v1/shipments/price", &box_body()).await;
    assert_eq!((status, &price["gross_cents"], &price["rows"][0]["label"]), (200, &json!(50_000), &json!("Boxes")), "{price}");
    let mut body = box_body();
    body["expected_fee_cents"] = json!(NET);
    let (status, created) = post(&c, &t, "/v1/shipments", &body).await;
    assert_eq!((status, &created["fee_cents"]), (201, &json!(NET)), "{created}");
    assert_eq!(c.pricer.calls(), 0);
    assert_eq!(created_event(&c)["data"]["partner_carrier_id"], Value::Null);
    assert!(c.repo.partners.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_price_is_the_partners_rows_less_the_usual_discounts() {
    let c = ctx();
    let mut body = partner_body(0);
    body.as_object_mut().unwrap().remove("expected_fee_cents");
    let (status, price) = post(&c, &customer(&c), "/v1/shipments/price", &body).await;
    assert_eq!(status, 200, "{price}");
    assert_eq!(
        (&price["gross_cents"], &price["tier_discount_cents"], &price["amount_cents"], &price["currency"]),
        (&json!(50_000), &json!(5_000), &json!(NET), &json!("PHP")),
    );
    assert_eq!(price["rows"][0], json!({ "label": "Sea freight", "note": "Jumbo x 1", "amount_cents": 46_000 }));
    assert_eq!(price["rows"][1]["note"], "Metro Cebu");
}

#[tokio::test]
async fn the_partner_is_asked_for_exactly_this_box_at_price_and_at_booking() {
    let c = ctx();
    let t = customer(&c);
    let expected = json!({
        "tenant_id": uuid::Uuid::from_u128(0x7E), "currency": "PHP", "mode": "sea",
        "carrier_id": CARRIER, "origin_name": ORIGIN,
        "from": { "country_code": "AE", "city": "Dubai" },
        "to": { "country_code": "PH", "city": "Cebu City", "province": "Cebu" },
        "boxes": [{ "weight_grams": 20_000, "length_cm": 61, "width_cm": 61, "height_cm": 62 }],
        "placed_order": false,
    });
    post(&c, &t, "/v1/shipments/price", &partner_body(NET)).await;
    let (status, out) = post(&c, &t, "/v1/shipments", &partner_body(NET)).await;
    assert_eq!(status, 201, "{out}");
    assert_eq!(*c.pricer.asked.lock().unwrap(), vec![expected.clone(), expected]);
}

#[tokio::test]
async fn a_new_booking_is_not_marked_as_placed() {
    let c = ctx();
    let t = customer(&c);
    for (uri, body) in [
        ("/v1/shipments/box-offers", box_body()),
        ("/v1/shipments/price", partner_body(NET)),
        ("/v1/shipments", partner_body(NET)),
    ] {
        let (status, out) = post(&c, &t, uri, &body).await;
        assert!(status < 300, "{uri} {out}");
    }
    let asked: Vec<Value> = c.pricer.asked.lock().unwrap().iter().map(|q| q["placed_order"].clone()).collect();
    assert_eq!(asked, vec![json!(false); 3]);
}

#[tokio::test]
async fn an_aed_company_asks_in_aed_and_air_is_asked_for_an_express_box() {
    let c = ctx();
    c.pricer.set(offers(vec![offer(50_000, "AED")]));
    let mut body = partner_body(NET);
    body["service_type"] = json!("express");
    body["partner"]["currency"] = json!("AED");
    let (status, out) = post(&c, &token(&c, "customer", Some("AED")), "/v1/shipments", &body).await;
    assert_eq!((status, &out["fee_currency"]), (201, &json!("AED")), "{out}");
    let asked = c.pricer.asked.lock().unwrap()[0].clone();
    assert_eq!((&asked["currency"], &asked["mode"]), (&json!("AED"), &json!("air")));
    assert_eq!(created_event(&c)["data"]["currency"], "AED");
}

#[tokio::test]
async fn a_booking_is_charged_and_recorded_at_the_partners_price() {
    let c = ctx();
    let (status, created) = post(&c, &customer(&c), "/v1/shipments", &partner_body(NET)).await;
    assert_eq!((status, &created["fee_cents"], &created["fee_currency"]), (201, &json!(NET), &json!("PHP")), "{created}");
    let event = created_event(&c);
    assert_eq!(
        (&event["data"]["total_fee_cents"], &event["data"]["currency"], &event["data"]["partner_carrier_id"]),
        (&json!(NET), &json!("PHP"), &json!(CARRIER)),
    );
    let partners: Vec<_> = c.repo.partners.lock().unwrap().values().cloned().collect();
    assert_eq!(partners.len(), 1);
    assert_eq!((partners[0].carrier_id, partners[0].rate_version, partners[0].origin_name.as_str()), (CARRIER, 3, ORIGIN));
    let bill: Value = c
        .server
        .get(&format!("/v1/internal/shipments/{}/billing", created["id"].as_str().unwrap()))
        .add_header(
            axum::http::HeaderName::from_static(logisticos_auth::internal::HEADER),
            axum::http::HeaderValue::from_static(INTERNAL_SECRET),
        )
        .await
        .json();
    assert_eq!((&bill["total"], &bill["base_freight"], &bill["fuel_surcharge"]), (&json!(NET), &json!(NET), &json!(0)));
}

#[tokio::test]
async fn a_rate_lowered_since_it_was_shown_books_at_the_lower_price() {
    let c = ctx();
    c.pricer.set(offers(vec![offer(40_000, "PHP")]));
    let (status, created) = post(&c, &customer(&c), "/v1/shipments", &partner_body(NET)).await;
    assert_eq!((status, &created["fee_cents"]), (201, &json!(36_000)), "{created}");
}

#[tokio::test]
async fn a_higher_price_is_refused_before_points_are_spent() {
    let c = ctx();
    c.pricer.set(offers(vec![offer(60_000, "PHP")]));
    let mut body = partner_body(NET);
    body["redeem_points"] = json!(true);
    let (status, out) = post(&c, &customer(&c), "/v1/shipments", &body).await;
    assert_eq!((status, &out["error"]["code"]), (409, &json!("PRICE_CHANGED")), "{out}");
    assert_eq!(out["price"]["amount_cents"], 53_000);
    assert_eq!((saved(&c), c.loyalty.spends.load(Ordering::SeqCst)), (0, 0));
}

#[tokio::test]
async fn another_currency_than_shown_is_a_price_change() {
    let c = ctx();
    c.pricer.set(offers(vec![offer(1_000, "AED")]));
    let mut body = partner_body(NET);
    body["redeem_points"] = json!(true);
    let (status, out) = post(&c, &token(&c, "customer", Some("AED")), "/v1/shipments", &body).await;
    assert_eq!((status, &out["error"]["code"]), (409, &json!("PRICE_CHANGED")), "{out}");
    assert_eq!(out["price"]["currency"], "AED");
    assert_eq!((saved(&c), c.loyalty.spends.load(Ordering::SeqCst)), (0, 0));
}

#[tokio::test]
async fn a_partner_with_no_offer_is_refused_and_never_replaced_by_the_usual_price() {
    for has_rates in [true, false] {
        let c = ctx();
        c.pricer.set(Ok(BoxOffers { has_rates, offers: vec![], reason: None }));
        let t = customer(&c);
        for uri in ["/v1/shipments/price", "/v1/shipments"] {
            let mut body = partner_body(1_000_000);
            body["redeem_points"] = json!(true);
            let (status, out) = post(&c, &t, uri, &body).await;
            assert_eq!((status, &out["error"]["code"]), (409, &json!(UNAVAILABLE)), "{out}");
            assert_eq!(out["error"]["message"], "This partner can no longer take this box. Please choose again.");
            assert!(out.get("price").is_none(), "{out}");
        }
        assert_eq!((saved(&c), c.loyalty.spends.load(Ordering::SeqCst)), (0, 0));
        assert!(c.events.published.lock().unwrap().is_empty());
    }
}

fn bad_answers() -> Vec<BoxOffers> {
    let change = |f: fn(&mut BoxOffer)| {
        let mut o = offer(50_000, "PHP");
        f(&mut o);
        BoxOffers { has_rates: true, offers: vec![o], reason: None }
    };
    vec![
        change(|o| o.carrier_id = uuid::Uuid::from_u128(1)),
        change(|o| o.origin_name = "Manila".into()),
        change(|o| o.currency = "AED".into()),
        change(|o| o.total_cents = 49_999),
        change(|o| {
            o.total_cents = 0;
            o.rows.clear();
        }),
        change(|o| o.rows[0].amount_cents = i64::MAX),
    ]
}

#[tokio::test]
async fn an_unusable_or_missing_answer_saves_and_spends_nothing() {
    let mut cases: Vec<(Result<BoxOffers, BoxPricerError>, u16)> = vec![
        (Err(BoxPricerError::Unavailable("timed out".into())), 503),
        (Err(BoxPricerError::Invalid("bad box".into())), 422),
    ];
    cases.extend(bad_answers().into_iter().map(|a| (Ok(a), 503)));
    for (answer, expected) in cases {
        let c = ctx();
        c.pricer.set(answer.clone());
        let t = customer(&c);
        for uri in ["/v1/shipments/price", "/v1/shipments"] {
            let mut body = partner_body(1_000_000);
            body["redeem_points"] = json!(true);
            let (status, out) = post(&c, &t, uri, &body).await;
            assert_eq!(status, expected, "{answer:?} {uri}: {out}");
        }
        assert_eq!((saved(&c), c.loyalty.spends.load(Ordering::SeqCst)), (0, 0), "{answer:?}");
    }
}

#[tokio::test]
async fn an_unconfigured_carrier_is_503() {
    let c = ctx_with(Some(Arc::new(logisticos_order_intake::domain::value_objects::box_offer::NoBoxPricer)));
    let t = customer(&c);
    for uri in ["/v1/shipments/price", "/v1/shipments", "/v1/shipments/box-offers"] {
        let (status, out) = post(&c, &t, uri, &partner_body(NET)).await;
        assert_eq!(status, 503, "{uri}: {out}");
    }
    assert_eq!(saved(&c), 0);
}

#[tokio::test]
async fn only_a_customers_own_box_to_the_philippines_can_name_a_partner() {
    let c = ctx();
    let t = customer(&c);
    for role in ["merchant", "admin"] {
        let (status, out) = post(&c, &token(&c, role, None), "/v1/shipments", &partner_body(NET)).await;
        assert_eq!(status, 422, "{role}: {out}");
    }
    let mut abroad = partner_body(NET);
    abroad["destination"]["country_code"] = json!("SA");
    let mut parcel = partner_body(NET);
    parcel["service_type"] = json!("standard");
    parcel["weight_grams"] = json!(1_000);
    parcel.as_object_mut().unwrap().remove("pieces");
    let mut unshown = partner_body(NET);
    unshown.as_object_mut().unwrap().remove("expected_fee_cents");
    let mut quoted = partner_body(NET);
    quoted["quote_token"] = json!("anything");
    let mut prompted = partner_body(NET);
    prompted["intake"] = json!({ "source": "prompt_ai" });
    for body in [abroad.clone(), parcel.clone(), unshown, quoted, prompted] {
        let (status, out) = post(&c, &t, "/v1/shipments", &body).await;
        assert_eq!(status, 422, "{body}: {out}");
    }
    for body in [abroad, parcel] {
        let (status, out) = post(&c, &t, "/v1/shipments/price", &body).await;
        assert_eq!(status, 422, "{body}: {out}");
    }
    assert_eq!((saved(&c), c.pricer.calls()), (0, 0));
}

#[tokio::test]
async fn a_retry_answers_with_the_first_booking_without_asking_again() {
    let c = ctx();
    let t = customer(&c);
    let mut body = partner_body(NET);
    body["idempotency_key"] = json!("once");
    let (_, first) = post(&c, &t, "/v1/shipments", &body).await;
    c.pricer.set(Err(BoxPricerError::Unavailable("down".into())));
    let (status, again) = post(&c, &t, "/v1/shipments", &body).await;
    assert_eq!((status, &again["id"], &again["fee_cents"]), (201, &first["id"], &json!(NET)), "{again}");
    assert_eq!(c.pricer.calls(), 1);
}

#[tokio::test]
async fn box_offers_passes_the_answer_on() {
    let c = ctx();
    let mut body = box_body();
    body["freight_mode"] = json!("sea");
    for answer in [
        BoxOffers { has_rates: true, offers: vec![offer(40_000, "PHP"), offer(50_000, "PHP")], reason: None },
        BoxOffers { has_rates: false, offers: vec![], reason: None },
        BoxOffers { has_rates: true, offers: vec![], reason: Some("zone".into()) },
    ] {
        c.pricer.set(Ok(answer.clone()));
        let (status, out) = post(&c, &customer(&c), "/v1/shipments/box-offers", &body).await;
        assert_eq!((status, out), (200, serde_json::to_value(&answer).unwrap()));
    }
    let asked = c.pricer.asked.lock().unwrap()[0].clone();
    assert_eq!((&asked["carrier_id"], &asked["origin_name"]), (&Value::Null, &Value::Null));
    assert_eq!(asked["to"]["province"], "Cebu");
}

#[tokio::test]
async fn box_offers_is_for_a_customers_box() {
    let c = ctx();
    assert_eq!(post(&c, &token(&c, "merchant", None), "/v1/shipments/box-offers", &box_body()).await.0, 403);
    assert_eq!(post(&c, &customer(&c), "/v1/shipments/box-offers", &valid_shipment_body()).await.0, 422);
    assert_eq!(c.pricer.calls(), 0);
}

// ── The real client, against a stand-in carrier ──────────────────────────────

/// Serves one fixed answer and keeps what it was sent.
async fn carrier(status: u16, answer: String) -> (Arc<Mutex<Vec<(String, Value)>>>, Arc<dyn BoxPricer>) {
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Default::default();
    let record = Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/v1/internal/box-offers",
        axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
            let secret = headers
                .get(logisticos_auth::internal::HEADER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            record.lock().expect("seen").push((secret, body));
            async move { (StatusCode::from_u16(status).unwrap(), answer) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (seen, Arc::new(CarrierClient::new(url)))
}

#[tokio::test]
async fn the_carrier_client_sends_the_secret_and_maps_each_answer() {
    let good = serde_json::to_string(&offers(vec![offer(50_000, "PHP")]).unwrap()).unwrap();
    for (status, answer, expected) in [
        (200, good, 200),
        (200, "not json".to_owned(), 503),
        (422, "boxes: every box needs a weight above 0".to_owned(), 422),
        (500, String::new(), 503),
        (401, String::new(), 503),
    ] {
        let (seen, client) = carrier(status, answer).await;
        let c = ctx_with(Some(client));
        let (got, out) = post(&c, &customer(&c), "/v1/shipments/box-offers", &box_body()).await;
        assert_eq!(got, expected, "carrier {status}: {out}");
        let seen: std::sync::MutexGuard<'_, Vec<(String, Value)>> = seen.lock().unwrap();
        assert_eq!(seen[0].0, INTERNAL_SECRET);
        assert_eq!(seen[0].1["boxes"][0]["height_cm"], 62);
    }
}

// ── Level discounts, only where the partner accepts them ─────────────────────

/// A promotions that ignores `member_discount`, as an older one does: always
/// 15 % off by level, and 100 points worth 1 000 when asked to redeem.
async fn promotions() -> (Arc<Mutex<Vec<(&'static str, Value)>>>, Arc<dyn Discounter>) {
    let seen: Arc<Mutex<Vec<(&'static str, Value)>>> = Default::default();
    let route = |step: &'static str| {
        let record = Arc::clone(&seen);
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let points = if body["redeem"] == true { 100 } else { 0 };
            let tier = body["gross_cents"].as_i64().unwrap_or_default() * 15 / 100;
            record.lock().expect("seen").push((step, body));
            async move {
                axum::Json(json!({ "data": {
                    "tier_off_cents": tier, "points_off_cents": points * 10, "points_spent": points,
                } }))
            }
        })
    };
    let app = axum::Router::new()
        .route("/v1/internal/promotions/points/price", route("price"))
        .route("/v1/internal/promotions/points/spend", route("spend"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (seen, Arc::new(PromotionsClient::new(url)))
}

/// What promotions was asked at each step.
fn asked_level(seen: &Mutex<Vec<(&'static str, Value)>>) -> Vec<(&'static str, Value, Value)> {
    let seen = seen.lock().expect("seen");
    seen.iter().map(|(step, b)| (*step, b["member_discount"].clone(), b["redeem"].clone())).collect()
}

#[tokio::test]
async fn a_level_discount_comes_off_a_partners_price_only_where_the_partner_accepts_it() {
    // (accepts, redeem, currency, level off, points off)
    for (accepts, redeem, currency, tier, points) in [
        (false, false, "PHP", 0, 0),
        (true, false, "PHP", 7_500, 0),
        (false, true, "PHP", 0, 1_000),
        (false, true, "AED", 0, 1_000),
        (true, true, "AED", 7_500, 1_000),
    ] {
        let (seen, discounter) = promotions().await;
        let c = ctx_discounted(discounter);
        let mut o = offer(50_000, currency);
        o.member_discounts = accepts;
        c.pricer.set(offers(vec![o]));
        let t = token(&c, "customer", Some(currency));
        let net = 50_000 - tier - points;
        let mut body = partner_body(net);
        body["partner"]["currency"] = json!(currency);
        body["redeem_points"] = json!(redeem);

        let (status, price) = post(&c, &t, "/v1/shipments/price", &body).await;
        assert_eq!(status, 200, "{price}");
        assert_eq!(
            (&price["tier_discount_cents"], &price["points_discount_cents"], &price["amount_cents"]),
            (&json!(tier), &json!(points), &json!(net)),
            "{accepts} {redeem} {currency}",
        );
        let (status, created) = post(&c, &t, "/v1/shipments", &body).await;
        assert_eq!((status, &created["fee_cents"]), (201, &json!(net)), "{created}");

        // Both steps of the booking say the same; so does the price before it.
        let mut expected = vec![("price", json!(accepts), json!(redeem)); 2];
        if redeem {
            expected.push(("spend", json!(accepts), json!(true)));
        }
        assert_eq!(asked_level(&seen), expected, "{currency}");
    }
}

#[tokio::test]
async fn the_companys_own_price_keeps_the_level_discount() {
    let (seen, discounter) = promotions().await;
    let c = ctx_discounted(discounter);
    let t = customer(&c);
    // 50 000 less 15 % and the points.
    let net = 41_500;
    let mut body = box_body();
    body["redeem_points"] = json!(true);
    body["expected_fee_cents"] = json!(net);
    let (status, price) = post(&c, &t, "/v1/shipments/price", &body).await;
    assert_eq!((status, &price["tier_discount_cents"], &price["amount_cents"]), (200, &json!(7_500), &json!(net)), "{price}");
    let (status, created) = post(&c, &t, "/v1/shipments", &body).await;
    assert_eq!((status, &created["fee_cents"]), (201, &json!(net)), "{created}");
    assert_eq!(
        asked_level(&seen),
        [("price", json!(true), json!(true)), ("price", json!(true), json!(true)), ("spend", json!(true), json!(true))],
    );
}

#[tokio::test]
async fn an_aed_parcel_quote_asks_for_the_level_discount() {
    let (seen, discounter) = promotions().await;
    let c = ctx_discounted(discounter);
    let body = json!({ "service_type": "standard", "weight_grams": 1_500 });
    let (status, out) = post(&c, &token(&c, "customer", Some("AED")), "/v1/shipments/quote", &body).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(asked_level(&seen), [("price", json!(true), json!(false))]);
}

#[tokio::test]
async fn a_carrier_that_says_nothing_about_level_discounts_gives_none() {
    let mut answer = serde_json::to_value(offers(vec![offer(50_000, "PHP")]).unwrap()).unwrap();
    answer["offers"][0].as_object_mut().unwrap().remove("member_discounts");
    let (_, client) = carrier(200, answer.to_string()).await;
    let c = ctx_with(Some(client));
    let (status, out) = post(&c, &customer(&c), "/v1/shipments/box-offers", &box_body()).await;
    assert_eq!((status, &out["offers"][0]["member_discounts"]), (200, &json!(false)), "{out}");
}
