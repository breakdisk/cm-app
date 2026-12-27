//! Loyalty discounts from promotions on a customer's parcel or box, against a
//! fake promotions service that speaks the real internal routes.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use axum::{extract::State, http::HeaderMap, routing::post as route_post, Json, Router};
use logisticos_events::topics;
use logisticos_order_intake::{
    application::queries::BillingShipmentsQuery,
    infrastructure::http::PromotionsClient,
};

use super::*;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Up,
    Down,
    Slow,
    /// Discounts far above the price.
    Greedy,
    /// Spend fails, price works.
    SpendDown,
}

struct Fake {
    mode: Mutex<Mode>,
    balance: AtomicI64,
    percent: i64,
    /// (route, body, internal secret header)
    calls: Mutex<Vec<(String, Value, String)>>,
    releases: AtomicUsize,
    /// Taken from the balance between the price and the spend.
    drain_before_spend: AtomicI64,
}

impl Fake {
    fn bodies(&self, route: &str) -> Vec<Value> {
        self.calls.lock().unwrap().iter().filter(|c| c.0 == route).map(|c| c.1.clone()).collect()
    }

    fn set(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }

    fn quote(&self, body: &Value, balance: i64) -> Value {
        let gross = body["gross_cents"].as_i64().unwrap();
        let tier_off = (gross * self.percent + 50) / 100;
        // Redeems even in a foreign currency: order-intake must not believe it.
        let spent = if body["redeem"] == true && balance >= 100 {
            balance.min((gross - tier_off) / 2 / 10)
        } else {
            0
        };
        if *self.mode.lock().unwrap() == Mode::Greedy {
            return json!({ "data": { "tier": "x", "percent": 900, "tier_off_cents": gross * 9,
                "points_off_cents": gross * 9, "points_spent": 5, "balance": 0 } });
        }
        json!({ "data": { "tier": "Gold", "percent": self.percent, "tier_off_cents": tier_off,
            "points_off_cents": spent * 10, "points_spent": spent, "balance": balance } })
    }
}

async fn handle(fake: Arc<Fake>, route: &'static str, headers: HeaderMap, body: Value) -> (StatusCode, Json<Value>) {
    let secret = headers
        .get(logisticos_auth::internal::HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    fake.calls.lock().unwrap().push((route.into(), body.clone(), secret));
    let mode = *fake.mode.lock().unwrap();
    if mode == Mode::Down || (mode == Mode::SpendDown && route == "spend") {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(Value::Null));
    }
    if mode == Mode::Slow {
        tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    }
    let answer = match route {
        "price" => fake.quote(&body, fake.balance.load(Ordering::SeqCst)),
        "spend" => {
            let drain = fake.drain_before_spend.swap(0, Ordering::SeqCst);
            // One at a time, as the real account lock does.
            let _lock = fake.calls.lock().unwrap();
            let balance = (fake.balance.load(Ordering::SeqCst) - drain).max(0);
            let answer = fake.quote(&body, balance);
            let spent = answer["data"]["points_spent"].as_i64().unwrap();
            fake.balance.store(balance - spent, Ordering::SeqCst);
            answer
        }
        _ => unreachable!(),
    };
    (StatusCode::OK, Json(answer))
}

async fn spawn(balance: i64, percent: i64) -> (Arc<Fake>, String) {
    let fake = Arc::new(Fake {
        mode: Mutex::new(Mode::Up),
        balance: AtomicI64::new(balance),
        percent,
        calls: Default::default(),
        releases: Default::default(),
        drain_before_spend: Default::default(),
    });
    let app = Router::new()
        .route("/v1/internal/promotions/points/price", route_post(
            |State(f): State<Arc<Fake>>, h: HeaderMap, Json(b): Json<Value>| handle(f, "price", h, b),
        ))
        .route("/v1/internal/promotions/points/spend", route_post(
            |State(f): State<Arc<Fake>>, h: HeaderMap, Json(b): Json<Value>| handle(f, "spend", h, b),
        ))
        .route("/v1/internal/promotions/release", route_post(
            |State(f): State<Arc<Fake>>, Json(b): Json<Value>| async move {
                f.releases.fetch_add(1, Ordering::SeqCst);
                f.calls.lock().unwrap().push(("release".into(), b, String::new()));
                StatusCode::NO_CONTENT
            },
        ))
        .with_state(Arc::clone(&fake));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
    (fake, url)
}

struct Ctx {
    server: TestClient,
    jwt: JwtService,
    repo: Arc<InMemoryShipmentRepository>,
    events: Arc<RecordingEventPublisher>,
}

fn ctx_with(url: &str, repo: InMemoryShipmentRepository) -> Ctx {
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, INTERNAL_SECRET);
    let repo = Arc::new(repo);
    let events = Arc::new(RecordingEventPublisher::new());
    let svc = Arc::new(
        ShipmentService::new(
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
        )
        .with_promotions(Some(Arc::new(PromotionsClient::new(url)))),
    );
    let state = AppState {
        query: Arc::new(ShipmentQueryService::new(Arc::clone(&repo) as Arc<dyn ShipmentRepository>)),
        svc,
        jwt: Arc::new(JwtService::new(TEST_JWT_SECRET, 3600, 86400)),
        pool: sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("lazy pool"),
            box_repo: std::sync::Arc::new(logisticos_order_intake::infrastructure::db::box_orders::PgBoxOrderRepository {
                pool: sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://unused:unused@127.0.0.1:1/unused").expect("lazy pool"),
            }),
    };
    Ctx { server: TestClient::new(router(state)), jwt: JwtService::new(TEST_JWT_SECRET, 3600, 86400), repo, events }
}

async fn setup(balance: i64, percent: i64) -> (Arc<Fake>, Ctx) {
    let (fake, url) = spawn(balance, percent).await;
    (fake, ctx_with(&url, InMemoryShipmentRepository::new()))
}

struct Who {
    token: String,
    tenant: uuid::Uuid,
    user: uuid::Uuid,
}

fn who(jwt: &JwtService, currency: Option<&str>) -> Who {
    let (tenant, user) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let permissions = default_permissions_for_role("customer").iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        user, tenant, "test-tenant".into(), "starter".into(),
        "customer@test.local".into(), vec!["customer".into()], permissions, 3600,
    )
    .with_currency(currency.map(str::to_string));
    Who { token: jwt.issue_access_token(claims).expect("token"), tenant, user }
}

async fn post(c: &Ctx, w: &Who, uri: &str, body: &Value) -> (u16, Value) {
    let resp = c
        .server
        .post(uri)
        .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {}", w.token).parse().unwrap())
        .json(body)
        .await;
    (resp.status_code().as_u16(), serde_json::from_slice(&resp.bytes).unwrap_or(Value::Null))
}

async fn billing(c: &Ctx, id: &Value) -> Value {
    c.server
        .get(&format!("/v1/internal/shipments/{}/billing", id.as_str().expect("id")))
        .add_header(
            axum::http::HeaderName::from_static(logisticos_auth::internal::HEADER),
            axum::http::HeaderValue::from_static(INTERNAL_SECRET),
        )
        .await
        .json()
}

/// A 20 kg box to the UAE: PHP 500.00 gross.
fn box_body() -> Value {
    let mut body = valid_shipment_body();
    body["destination"]["country_code"] = json!("AE");
    body["service_type"] = json!("balikbayan");
    body["weight_grams"] = json!(20_000);
    body["pieces"] = json!([{ "weight_grams": 20_000 }]);
    body
}

fn redeeming() -> Value {
    let mut body = box_body();
    body["redeem_points"] = json!(true);
    body
}

// 10 % tier: 5 000 off; 1 000 points: 10 000 off.
const NET: i64 = 35_000;

#[tokio::test]
async fn the_price_route_takes_tier_and_points_off_for_the_tokens_account() {
    let (fake, c) = setup(1_000, 10).await;
    let w = who(&c.jwt, None);
    let mut body = redeeming();
    body["tenant_id"] = json!(uuid::Uuid::new_v4());
    body["account_id"] = json!(uuid::Uuid::new_v4());
    let (status, price) = post(&c, &w, "/v1/shipments/price", &body).await;
    assert_eq!(status, 200, "{price}");
    assert_eq!(
        (&price["gross_cents"], &price["tier_discount_cents"], &price["points_discount_cents"], &price["amount_cents"]),
        (&json!(50_000), &json!(5_000), &json!(10_000), &json!(NET)),
    );
    assert!(price.get("discounts_unavailable").is_none(), "{price}");
    let calls = fake.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["tenant_id"], json!(w.tenant));
    assert_eq!(calls[0].1["account_id"], json!(w.user));
    assert_eq!(calls[0].2, INTERNAL_SECRET);
}

#[tokio::test]
async fn promotions_down_slow_or_unconfigured_prices_without_discount_and_says_so() {
    let (fake, c) = setup(1_000, 10).await;
    let w = who(&c.jwt, None);
    for mode in [Mode::Down, Mode::Slow] {
        fake.set(mode);
        let started = std::time::Instant::now();
        let (status, price) = post(&c, &w, "/v1/shipments/price", &redeeming()).await;
        assert_eq!((status, &price["amount_cents"]), (200, &json!(50_000)), "{price}");
        assert_eq!(price["discounts_unavailable"], true, "{price}");
        assert!(started.elapsed() < std::time::Duration::from_secs(4), "{:?}", started.elapsed());
    }
    let (server, jwt) = build_test_server(Arc::new(InMemoryShipmentRepository::new()));
    let bare = Ctx { server, jwt, repo: Arc::new(InMemoryShipmentRepository::new()), events: Arc::new(RecordingEventPublisher::new()) };
    let (_, price) = post(&bare, &who(&bare.jwt, None), "/v1/shipments/price", &redeeming()).await;
    assert_eq!((&price["amount_cents"], &price["discounts_unavailable"]), (&json!(50_000), &json!(true)), "{price}");
}

#[tokio::test]
async fn an_answer_above_the_price_never_makes_it_negative() {
    let (fake, c) = setup(1_000, 10).await;
    fake.set(Mode::Greedy);
    let (_, price) = post(&c, &who(&c.jwt, None), "/v1/shipments/price", &redeeming()).await;
    assert_eq!(price["amount_cents"], 0, "{price}");
    assert_eq!(price["tier_discount_cents"].as_i64().unwrap() + price["points_discount_cents"].as_i64().unwrap(), 50_000);
}

#[tokio::test]
async fn a_booking_spends_with_its_shipment_id_and_bills_the_net() {
    let (fake, c) = setup(1_000, 10).await;
    let w = who(&c.jwt, None);
    let mut body = redeeming();
    body["expected_fee_cents"] = json!(NET);
    body["idempotency_key"] = json!("once");
    let (status, created) = post(&c, &w, "/v1/shipments", &body).await;
    assert_eq!((status, &created["fee_cents"]), (201, &json!(NET)), "{created}");
    let spends = fake.bodies("spend");
    assert_eq!(spends.len(), 1);
    assert_eq!(spends[0]["shipment_id"], created["id"]);
    assert_eq!((&spends[0]["tenant_id"], &spends[0]["account_id"]), (&json!(w.tenant), &json!(w.user)));
    assert_eq!(billing(&c, &created["id"]).await["total"], NET);
    let event: Value = serde_json::from_str(&c.events.payload_for(topics::SHIPMENT_CREATED).unwrap()).unwrap();
    assert_eq!(event["data"]["total_fee_cents"], NET);

    // A replay spends nothing again.
    let (status, again) = post(&c, &w, "/v1/shipments", &body).await;
    assert_eq!((status, &again["id"], &again["fee_cents"]), (201, &created["id"], &json!(NET)));
    assert_eq!(fake.bodies("spend").len(), 1);

    // Cancelling says which shipment: promotions gives the points back on that.
    let (status, out) = post(&c, &w, &format!("/v1/shipments/{}/cancel", created["id"].as_str().unwrap()), &json!({ "reason": "changed my mind" })).await;
    assert!(status < 300, "{status} {out}");
    let event: Value = serde_json::from_str(&c.events.payload_for(topics::SHIPMENT_CANCELLED).unwrap()).unwrap();
    assert_eq!(event["data"]["shipment_id"], created["id"]);
}

#[tokio::test]
async fn nothing_to_spend_spends_nothing() {
    let (fake, c) = setup(1_000, 10).await;
    let (status, created) = post(&c, &who(&c.jwt, None), "/v1/shipments", &box_body()).await;
    assert_eq!((status, &created["fee_cents"]), (201, &json!(45_000)), "{created}");
    assert!(fake.bodies("spend").is_empty());
}

#[tokio::test]
async fn a_booking_that_counted_on_a_discount_is_refused_while_promotions_is_down() {
    let (fake, c) = setup(1_000, 10).await;
    fake.set(Mode::Down);
    let mut body = redeeming();
    body["expected_fee_cents"] = json!(NET);
    let (status, refused) = post(&c, &who(&c.jwt, None), "/v1/shipments", &body).await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["error"]["code"], "PRICE_CHANGED");
    assert_eq!(refused["price"]["amount_cents"], 50_000);
    assert_eq!(refused["price"]["discounts_unavailable"], true);
    assert!(c.repo.shipments.lock().unwrap().is_empty());
    assert!(fake.bodies("spend").is_empty());

    // Told the full price, the customer books it, and is told it has no discount.
    body["expected_fee_cents"] = json!(50_000);
    let (status, created) = post(&c, &who(&c.jwt, None), "/v1/shipments", &body).await;
    assert_eq!((status, &created["fee_cents"]), (201, &json!(50_000)), "{created}");
    assert_eq!(created["discounts_unavailable"], true, "{created}");
}

#[tokio::test]
async fn a_spend_that_answers_less_than_priced_releases_and_refuses() {
    let (fake, c) = setup(1_000, 10).await;
    fake.drain_before_spend.store(700, Ordering::SeqCst);
    let mut body = redeeming();
    body["expected_fee_cents"] = json!(NET);
    let (status, refused) = post(&c, &who(&c.jwt, None), "/v1/shipments", &body).await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["price"]["amount_cents"], 42_000);
    assert!(c.repo.shipments.lock().unwrap().is_empty());
    assert!(c.events.published.lock().unwrap().is_empty());
    assert_eq!(fake.bodies("release"), vec![json!({ "shipment_id": fake.bodies("spend")[0]["shipment_id"] })]);
}

#[tokio::test]
async fn without_an_expected_price_what_spend_answered_is_stored() {
    let (fake, c) = setup(1_000, 10).await;
    fake.drain_before_spend.store(700, Ordering::SeqCst);
    let (status, created) = post(&c, &who(&c.jwt, None), "/v1/shipments", &redeeming()).await;
    assert_eq!((status, &created["fee_cents"]), (201, &json!(42_000)), "{created}");
    assert_eq!(fake.releases.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_failed_spend_is_released_and_never_charges_more_silently() {
    let (fake, c) = setup(1_000, 10).await;
    fake.set(Mode::SpendDown);
    let mut body = redeeming();
    body["expected_fee_cents"] = json!(NET);
    let (status, refused) = post(&c, &who(&c.jwt, None), "/v1/shipments", &body).await;
    assert_eq!((status, &refused["price"]["amount_cents"]), (409, &json!(50_000)), "{refused}");
    assert_eq!(fake.releases.load(Ordering::SeqCst), 1);
    assert!(c.repo.shipments.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_booking_that_fails_after_spending_releases_the_points() {
    let (fake, url) = spawn(1_000, 10).await;
    let c = ctx_with(&url, InMemoryShipmentRepository::failing_save());
    let (status, _) = post(&c, &who(&c.jwt, None), "/v1/shipments", &redeeming()).await;
    assert_eq!(status, 500);
    assert_eq!(fake.bodies("release"), vec![json!({ "shipment_id": fake.bodies("spend")[0]["shipment_id"] })]);
}

#[tokio::test]
async fn two_bookings_at_once_cannot_both_have_the_same_points() {
    let (fake, c) = setup(1_000, 0).await;
    let w = who(&c.jwt, None);
    let mut body = redeeming();
    body["expected_fee_cents"] = json!(40_000);
    let (a, b) = tokio::join!(post(&c, &w, "/v1/shipments", &body), post(&c, &w, "/v1/shipments", &body));
    let mut statuses = [a.0, b.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409], "{} {}", a.1, b.1);
    assert_eq!(c.repo.shipments.lock().unwrap().len(), 1);
    assert_eq!(fake.balance.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn redeeming_is_passed_on_in_dirhams_and_promotions_decides() {
    let (fake, c) = setup(1_000, 10).await;
    let w = who(&c.jwt, Some("AED"));
    let (_, price) = post(&c, &w, "/v1/shipments/price", &redeeming()).await;
    assert_eq!((&price["currency"], &price["points_discount_cents"], &price["amount_cents"]), (&json!("AED"), &json!(5_400), &json!(5_400)), "{price}");
    let (status, created) = post(&c, &w, "/v1/shipments", &redeeming()).await;
    assert_eq!((status, &created["fee_cents"]), (201, &json!(5_400)), "{created}");
    for step in ["price", "spend"] {
        assert!(fake.bodies(step).iter().all(|b| b["redeem"] == true && b["currency"] == "AED"), "{step}");
    }
    assert_eq!(fake.bodies("spend").len(), 1);
}

#[tokio::test]
async fn a_customers_bulk_rows_redeem_nothing_but_keep_the_tier() {
    let (fake, c) = setup(1_000, 10).await;
    let w = who(&c.jwt, None);
    let mut row = redeeming();
    row["customer_email"] = json!("a@test.local");
    let (status, out) = post(&c, &w, "/v1/shipments/bulk", &json!({ "rows": [row] })).await;
    assert_eq!(status, 207, "{out}");
    assert_eq!(billing(&c, &out["created"][0]).await["total"], 45_000, "{out}");
    assert!(fake.bodies("spend").is_empty());
    assert!(fake.bodies("price").iter().all(|b| b["redeem"] == false));
}

/// An AED air box as today's app quotes it and books it.
fn aed_express() -> Value {
    let mut body = box_body();
    body["service_type"] = json!("express");
    body
}

#[tokio::test]
async fn a_customers_quote_is_the_price_and_books_for_that_account_only() {
    let (fake, c) = setup(1_000, 10).await;
    let w = who(&c.jwt, Some("AED"));
    let quote_body = json!({ "service_type": "express", "weight_grams": 20_000, "pieces": [{ "weight_grams": 20_000 }] });
    let (status, quote) = post(&c, &w, "/v1/shipments/quote", &quote_body).await;
    assert_eq!(status, 200, "{quote}");
    let (_, price) = post(&c, &w, "/v1/shipments/price", &aed_express()).await;
    assert_eq!((&quote["amount_cents"], &price["amount_cents"]), (&json!(10_800), &json!(10_800)));
    assert_eq!((&quote["gross_cents"], &quote["discount_cents"]), (&json!(12_000), &json!(1_200)), "{quote}");
    assert!(fake.bodies("price").iter().all(|b| b["redeem"] == false));

    let mut body = aed_express();
    body["quote_token"] = quote["quote_token"].clone();
    body["expected_fee_cents"] = json!(10_800);
    let other = who(&c.jwt, Some("AED"));
    let mut same_tenant = other;
    let permissions = default_permissions_for_role("customer").iter().map(|p| p.to_string()).collect();
    same_tenant.token = c.jwt.issue_access_token(Claims::new(
        uuid::Uuid::new_v4(), w.tenant, "test-tenant".into(), "starter".into(),
        "other@test.local".into(), vec!["customer".into()], permissions, 3600,
    ).with_currency(Some("AED".into()))).expect("token");
    let (status, refused) = post(&c, &same_tenant, "/v1/shipments", &body).await;
    assert_eq!(status, 422, "{refused}");
    assert!(c.repo.shipments.lock().unwrap().is_empty());
    assert!(fake.bodies("spend").is_empty());
}

#[tokio::test]
async fn a_quote_says_when_the_discount_could_not_be_asked() {
    let (fake, c) = setup(1_000, 10).await;
    fake.set(Mode::Down);
    let w = who(&c.jwt, Some("AED"));
    let quote_body = json!({ "service_type": "standard", "weight_grams": 1_500 });
    let (status, quote) = post(&c, &w, "/v1/shipments/quote", &quote_body).await;
    assert_eq!((status, &quote["amount_cents"], &quote["discounts_unavailable"]), (200, &json!(2_200), &json!(true)), "{quote}");
}

#[tokio::test]
async fn the_price_route_refuses_what_booking_refuses_in_the_same_words() {
    let (_, c) = setup(0, 0).await;
    let w = who(&c.jwt, None);
    let mut domestic = aed_express();
    domestic["destination"]["country_code"] = json!("PH");
    let mut heavy = valid_shipment_body();
    heavy["weight_grams"] = json!(80_000);
    heavy["declared_value_cents"] = json!(1);
    let (booked, refusal) = post(&c, &w, "/v1/shipments", &domestic).await;
    let (priced, price) = post(&c, &w, "/v1/shipments/price", &domestic).await;
    assert_eq!((booked, priced), (422, 422), "{refusal} {price}");
    assert_eq!(price["error"]["message"], refusal["error"]["message"]);
    // Over the single-parcel cap (booking words it through its validator).
    for uri in ["/v1/shipments", "/v1/shipments/price"] {
        assert_eq!(post(&c, &w, uri, &heavy).await.0, 422, "{uri}");
    }
}

#[tokio::test]
async fn the_billing_list_bills_the_stored_fee() {
    let repo = Arc::new(InMemoryShipmentRepository::new());
    let (tenant, merchant) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let mut fixed = make_shipment(tenant, merchant, ShipmentStatus::Delivered);
    fixed.declared_value = Some(logisticos_types::Money::new(100_000, logisticos_types::Currency::PHP));
    let id = fixed.id.inner();
    repo.shipments.lock().unwrap().push(fixed);
    repo.fees.lock().unwrap().insert(id, (NET, "PHP".into()));
    let now = chrono::Utc::now();
    let rows = ShipmentQueryService::new(Arc::clone(&repo) as Arc<dyn ShipmentRepository>)
        .list_for_billing(BillingShipmentsQuery {
            tenant_id: tenant,
            merchant_id: merchant,
            from: now - chrono::Duration::days(1),
            to: now + chrono::Duration::days(1),
        })
        .await
        .expect("list");
    let r = &rows[0];
    assert_eq!(
        (r.total_cents, r.base_freight_cents, r.fuel_surcharge_cents, r.insurance_cents, r.currency.as_str()),
        (NET, NET, 0, 0, "PHP"),
    );
}
