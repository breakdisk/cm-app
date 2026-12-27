//! Loyalty points against a real database: events, the internal routes, the
//! customer's view and the history import.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::sync::{Arc, Once};

use chrono::Utc;
use serde_json::{json, Value};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService};
use logisticos_events::topics;
use logisticos_promotions::api::http::{router, AppState};
use logisticos_promotions::application::{Promotions, Rules};
use logisticos_promotions::domain::window::WindowRule;
use logisticos_promotions::infrastructure::db::PgPromotionsStore;
use logisticos_promotions::infrastructure::events_consumer::handle;
use logisticos_promotions::infrastructure::points_db::PgPoints;

const SECRET: &str = "test-internal-secret";
const JWT: &str = "test-jwt-secret";

struct Svc {
    admin: PgPool,
    name: String,
    pool: PgPool,
    promotions: Arc<Promotions>,
    points: Arc<PgPoints>,
    addr: std::net::SocketAddr,
    tenant: Uuid,
}

async fn svc() -> Option<Svc> {
    static ENV: Once = Once::new();
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    // Report mode on purpose: the points routes must refuse all the same.
    ENV.call_once(|| {
        std::env::set_var("LOGISTICOS_INTERNAL_SECRET", SECRET);
        std::env::set_var("INTERNAL_AUTH_MODE", "report");
    });
    let base: PgConnectOptions = url.parse().expect("DATABASE_URL parses");
    let admin = PgPoolOptions::new().max_connections(1).connect_with(base.clone()).await.expect("admin");
    let name = format!("promotions_points_{}", Uuid::new_v4().simple());
    sqlx::query(&format!(r#"CREATE DATABASE "{name}""#)).execute(&admin).await.expect("create database");
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO promotions, public").execute(&mut *c).await?;
                Ok(())
            })
        })
        .connect_with(base.database(&name).disable_statement_logging())
        .await
        .expect("scratch");
    logisticos_common::migrations::run(&pool, "promotions", &sqlx::migrate!("./migrations")).await.expect("migrate");
    // Safe to run twice.
    sqlx::raw_sql(include_str!("../migrations/0003_points.sql")).execute(&pool).await.expect("0003 again");

    let store = Arc::new(PgPromotionsStore::new(pool.clone()));
    let promotions = Arc::new(Promotions::new(
        store.clone(),
        store,
        Rules {
            window: WindowRule::new(11, 24),
            ceiling_pct: 20,
            ceiling_flat_units: 50,
            utc_offset_minutes: 480,
            referral_reward_cents: 0,
            credit_currency: "PHP".into(),
        },
    ));
    let points = Arc::new(PgPoints::new(pool.clone()));
    let state = Arc::new(AppState {
        promotions: promotions.clone(),
        points: points.clone(),
        jwt: Arc::new(JwtService::new(JWT, 3600, 86400)),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, router(state)).await });
    Some(Svc { admin, name, pool, promotions, points, addr, tenant: Uuid::new_v4() })
}

impl Svc {
    async fn drop_db(self) {
        self.pool.close().await;
        let _ = sqlx::query(&format!(r#"DROP DATABASE IF EXISTS "{}" WITH (FORCE)"#, self.name)).execute(&self.admin).await;
    }

    async fn http(&self, method: &str, path: &str, headers: &[(&str, String)], body: Option<Value>) -> (u16, Value) {
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
        req.push_str("Content-Type: application/json\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(&body);
        let mut s = tokio::net::TcpStream::connect(self.addr).await.expect("connect");
        s.write_all(req.as_bytes()).await.expect("write");
        let mut out = String::new();
        s.read_to_string(&mut out).await.expect("read");
        let status = out.split_whitespace().nth(1).and_then(|c| c.parse().ok()).expect("status");
        let json = out.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str(b).ok()).unwrap_or(Value::Null);
        (status, json)
    }

    async fn internal(&self, path: &str, body: Value) -> (u16, Value) {
        self.http("POST", &format!("/v1/internal/promotions/{path}"), &[("x-internal-secret", SECRET.into())], Some(body)).await
    }

    fn token(&self, tenant: Uuid, account: Uuid, permissions: &[&str]) -> (&'static str, String) {
        let claims = Claims::new(
            account,
            tenant,
            "demo".into(),
            "business".into(),
            "c@example.com".into(),
            vec!["customer".into()],
            permissions.iter().map(|p| (*p).to_owned()).collect(),
            600,
        );
        let t = JwtService::new(JWT, 3600, 86400).issue_access_token(claims).expect("token");
        ("Authorization", format!("Bearer {t}"))
    }

    async fn me(&self, tenant: Uuid, account: Uuid) -> Value {
        let (status, body) = self.http("GET", "/v1/promotions/points/me", &[self.token(tenant, account, &[])], None).await;
        assert_eq!(status, 200, "{body}");
        body["data"].clone()
    }

    async fn balance(&self, account: Uuid) -> i64 {
        self.me(self.tenant, account).await["balance"].as_i64().expect("balance")
    }

    async fn event(&self, topic: &str, data: Value) {
        let envelope = json!({ "tenant_id": self.tenant, "time": Utc::now(), "data": data });
        handle(&self.promotions, &self.points, topic, envelope.to_string().as_bytes()).await.expect("handled");
    }

    async fn created(&self, account: Uuid, shipment: Uuid, kind: &str, cod: Option<i64>, customer: bool) {
        self.event(
            topics::SHIPMENT_CREATED,
            json!({ "shipment_id": shipment, "merchant_id": account, "booking_kind": kind,
                    "cod_amount_cents": cod, "booked_by_customer": customer }),
        )
        .await;
    }

    async fn delivered(&self, shipment: Uuid) {
        self.event(topics::DELIVERY_COMPLETED, json!({ "shipment_id": shipment, "completed_at": Utc::now() })).await;
    }

    async fn delivery(&self, account: Uuid, kind: &str, cod: Option<i64>) -> Uuid {
        let s = Uuid::new_v4();
        self.created(account, s, kind, cod, true).await;
        self.delivered(s).await;
        s
    }

    fn price_body(&self, account: Uuid, gross: i64, currency: &str, redeem: bool) -> Value {
        json!({ "tenant_id": self.tenant, "account_id": account, "gross_cents": gross, "currency": currency, "redeem": redeem })
    }

    async fn spend(&self, account: Uuid, shipment: Uuid, gross: i64, currency: &str) -> (u16, Value) {
        let mut body = self.price_body(account, gross, currency, true);
        body["shipment_id"] = json!(shipment);
        self.internal("points/spend", body).await
    }

    fn record(&self, account: Uuid, shipment: Uuid, kind: &str, day: Option<u32>, cancelled: bool) -> Value {
        json!({ "shipment_id": shipment, "tenant_id": self.tenant, "account_id": account, "booking_kind": kind,
                "cod": false, "booked_at": "2026-01-01T00:00:00Z",
                "completed_at": day.map(|d| format!("2026-02-{d:02}T00:00:00+00:00")), "cancelled": cancelled })
    }

    async fn import(&self, dry_run: bool, records: &[Value]) -> Value {
        let (status, body) = self.internal("points/import", json!({ "dry_run": dry_run, "records": records })).await;
        assert_eq!(status, 200, "{body}");
        body["data"].clone()
    }

    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT COUNT(*) FROM promotions.{table}")).fetch_one(&self.pool).await.expect("count")
    }
}

#[tokio::test]
async fn a_customer_earns_on_delivery_once() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    let parcel = Uuid::new_v4();
    s.created(account, parcel, "parcel", Some(5_000), true).await;
    assert_eq!(s.balance(account).await, 0, "nothing at booking");
    s.delivered(parcel).await;
    s.delivered(parcel).await;
    s.created(account, parcel, "parcel", Some(5_000), true).await;
    assert_eq!(s.balance(account).await, 170, "50 + COD 20 + first 100, once");
    s.delivery(account, "box", None).await;
    assert_eq!(s.balance(account).await, 320);
    // Silver now.
    s.delivery(account, "parcel", None).await;
    assert_eq!(s.balance(account).await, 380);

    s.delivery(account, "move", None).await;
    s.delivery(account, "crate", None).await;
    // Order-intake not yet sending the kind: the service type says nothing.
    let unsaid = Uuid::new_v4();
    s.event(
        topics::SHIPMENT_CREATED,
        json!({ "shipment_id": unsaid, "merchant_id": account, "service_type": "standard", "booked_by_customer": true }),
    )
    .await;
    s.delivered(unsaid).await;
    let merchant = Uuid::new_v4();
    s.created(account, merchant, "parcel", None, false).await;
    s.delivered(merchant).await;
    let old = Uuid::new_v4();
    s.event(topics::SHIPMENT_CREATED, json!({ "shipment_id": old, "merchant_id": account })).await;
    s.delivered(old).await;
    let cancelled = Uuid::new_v4();
    s.created(account, cancelled, "parcel", None, true).await;
    s.event(topics::SHIPMENT_CANCELLED, json!({ "shipment_id": cancelled })).await;
    s.delivered(cancelled).await;
    assert_eq!(s.balance(account).await, 380);
    s.drop_db().await;
}

#[tokio::test]
async fn spending_takes_points_once_and_release_gives_them_back_once() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    let none = Uuid::new_v4();
    let (_, empty) = s.spend(account, none, 100_000, "PHP").await;
    assert_eq!(empty["data"]["points_spent"], 0);
    s.delivery(account, "parcel", None).await; // 150
    s.delivery(account, "box", None).await; // 300, Silver
    let (_, same) = s.spend(account, none, 100_000, "PHP").await;
    assert_eq!(same, empty, "a spend that took nothing answers the same later");

    let (_, price) = s.internal("points/price", s.price_body(account, 4_000, "PHP", true)).await;
    assert_eq!(
        price["data"],
        json!({ "tier": "Silver", "percent": 5, "tier_off_cents": 200, "points_off_cents": 1900, "points_spent": 190, "balance": 300 })
    );
    let shipment = Uuid::new_v4();
    let (status, first) = s.spend(account, shipment, 4_000, "PHP").await;
    assert_eq!(status, 200);
    assert_eq!((first["data"]["points_spent"].as_i64(), first["data"]["balance"].as_i64()), (Some(190), Some(110)));
    assert_eq!(s.spend(account, shipment, 4_000, "PHP").await.1, first);
    assert_eq!(s.balance(account).await, 110);
    assert_eq!(s.spend(account, shipment, 9_000, "PHP").await.0, 409, "other terms");
    let me = s.me(s.tenant, account).await;
    assert_eq!((me["tier"].as_str(), me["earned_total"].as_i64()), (Some("Silver"), Some(300)), "spending keeps the tier");
    assert_eq!(me["next_tier"]["points_to_go"], 200);

    let (_, usd) = s.spend(account, Uuid::new_v4(), 10_000, "USD").await;
    assert_eq!((usd["data"]["tier_off_cents"].as_i64(), usd["data"]["points_spent"].as_i64()), (Some(500), Some(0)));

    for _ in 0..2 {
        assert_eq!(s.internal("release", json!({ "shipment_id": shipment })).await.0, 204);
    }
    assert_eq!(s.balance(account).await, 300);
    let (_, after) = s.spend(account, shipment, 4_000, "PHP").await;
    assert_eq!((after["data"]["points_spent"].as_i64(), after["data"]["points_off_cents"].as_i64()), (Some(0), Some(0)));
    assert_eq!(s.balance(account).await, 300);

    let cancelled = Uuid::new_v4();
    s.spend(account, cancelled, 100_000, "PHP").await;
    assert_eq!(s.balance(account).await, 0);
    s.event(topics::SHIPMENT_CANCELLED, json!({ "shipment_id": cancelled })).await;
    s.event(topics::SHIPMENT_CANCELLED, json!({ "shipment_id": cancelled })).await;
    assert_eq!(s.balance(account).await, 300);
    s.drop_db().await;
}

#[tokio::test]
async fn dirham_spends_with_and_without_the_member_discount() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    s.delivery(account, "box", None).await; // 250, Silver
    let me = s.me(s.tenant, account).await;
    assert_eq!((&me["cents_per_point"], me["min_to_redeem"].as_i64()), (&json!({ "AED": 1, "PHP": 10 }), Some(100)));

    // A body that does not mention the member discount gets it.
    let mut body = s.price_body(account, 30_000, "AED", true);
    let (_, with) = s.internal("points/price", body.clone()).await;
    assert_eq!(
        with["data"],
        json!({ "tier": "Silver", "percent": 5, "tier_off_cents": 1500, "points_off_cents": 250, "points_spent": 250, "balance": 250 })
    );
    body["member_discount"] = json!(false);
    let (_, without) = s.internal("points/price", body.clone()).await;
    assert_eq!(
        without["data"],
        json!({ "tier": "Silver", "percent": 0, "tier_off_cents": 0, "points_off_cents": 250, "points_spent": 250, "balance": 250 })
    );

    let shipment = Uuid::new_v4();
    body["shipment_id"] = json!(shipment);
    let (status, first) = s.internal("points/spend", body.clone()).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!((first["data"]["tier_off_cents"].as_i64(), first["data"]["points_spent"].as_i64()), (Some(0), Some(250)));
    assert_eq!(s.internal("points/spend", body).await.1, first);
    assert_eq!(s.balance(account).await, 0);

    s.event(topics::SHIPMENT_CANCELLED, json!({ "shipment_id": shipment })).await;
    assert_eq!(s.balance(account).await, 250);

    let (_, plain) = s.spend(account, Uuid::new_v4(), 10_000, "AED").await;
    assert_eq!(
        (plain["data"]["tier_off_cents"].as_i64(), plain["data"]["points_off_cents"].as_i64()),
        (Some(500), Some(250))
    );
    s.drop_db().await;
}

#[tokio::test]
async fn a_spend_that_arrives_after_its_release_takes_nothing() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    s.delivery(account, "box", None).await; // 250
    let shipment = Uuid::new_v4();
    // A credit on the same booking still comes back, once.
    sqlx::query(
        "INSERT INTO promotions.credit_entries (tenant_id, account_id, amount_cents, currency, kind, shipment_id, note)
         VALUES ($1, $2, -500, 'PHP', 'applied', $3, 'test')",
    )
    .bind(s.tenant)
    .bind(account)
    .bind(shipment)
    .execute(&s.pool)
    .await
    .expect("credit");
    for _ in 0..2 {
        assert_eq!(s.internal("release", json!({ "shipment_id": shipment })).await.0, 204);
    }
    assert_eq!(s.count("credit_entries").await, 2);
    for _ in 0..2 {
        assert_eq!(s.spend(account, shipment, 100_000, "PHP").await.0, 409);
    }
    assert_eq!(s.balance(account).await, 250);

    let cancelled = Uuid::new_v4();
    s.event(topics::SHIPMENT_CANCELLED, json!({ "shipment_id": cancelled })).await;
    assert_eq!(s.spend(account, cancelled, 100_000, "PHP").await.0, 409);
    assert_eq!(s.balance(account).await, 250);
    s.drop_db().await;
}

#[tokio::test]
async fn a_spend_and_its_release_at_once_never_lose_points() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    s.delivery(account, "box", None).await; // 250
    for round in 0..40 {
        let shipment = Uuid::new_v4();
        let spend = s.spend(account, shipment, 100_000, "PHP");
        let release = s.internal("release", json!({ "shipment_id": shipment }));
        // Alternate which request is sent first.
        let (spent, released) = if round % 2 == 0 {
            tokio::join!(spend, release)
        } else {
            let (released, spent) = tokio::join!(release, spend);
            (spent, released)
        };
        assert_eq!(released.0, 204);
        assert!(spent.0 == 200 || spent.0 == 409, "{spent:?}");
        assert_eq!(s.balance(account).await, 250, "round {round}");
    }
    s.drop_db().await;
}

#[tokio::test]
async fn concurrent_spends_never_go_below_zero() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    s.delivery(account, "parcel", None).await;
    s.delivery(account, "box", None).await; // 300
    let spends = |_| s.spend(account, Uuid::new_v4(), 100_000, "PHP");
    let [a, b, c, d] = [0, 1, 2, 3].map(spends);
    let (a, b, c, d) = tokio::join!(a, b, c, d);
    let taken: i64 = [a, b, c, d].iter().map(|r| r.1["data"]["points_spent"].as_i64().expect("spent")).sum();
    assert_eq!(taken, 300);
    assert_eq!(s.balance(account).await, 0);
    s.drop_db().await;
}

#[tokio::test]
async fn another_tenant_or_account_sees_and_takes_nothing() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    s.delivery(account, "box", None).await; // 250
    assert_eq!(s.me(Uuid::new_v4(), account).await["balance"], 0);
    assert_eq!(s.me(s.tenant, Uuid::new_v4()).await["balance"], 0);
    let mut other = s.price_body(account, 100_000, "PHP", true);
    other["tenant_id"] = json!(Uuid::new_v4());
    other["shipment_id"] = json!(Uuid::new_v4());
    assert_eq!(s.internal("points/spend", other).await.1["data"]["points_spent"], 0);
    let shipment = Uuid::new_v4();
    s.spend(account, shipment, 1_000, "PHP").await;
    assert_eq!(s.spend(Uuid::new_v4(), shipment, 1_000, "PHP").await.0, 409);
    s.drop_db().await;
}

#[tokio::test]
async fn the_switch_turns_points_off() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    s.delivery(account, "box", None).await; // 250
    let path = "/v1/promotions/admin/points-program";
    let off = Some(json!({ "enabled": false }));
    let customer = s.token(s.tenant, account, &[]);
    assert_eq!(s.http("PUT", path, &[customer], off.clone()).await.0, 403);
    let admin = s.token(s.tenant, Uuid::new_v4(), &[logisticos_auth::rbac::permissions::CAMPAIGNS_CREATE]);
    assert_eq!(s.http("PUT", path, &[admin], off).await.0, 200);

    let (_, q) = s.spend(account, Uuid::new_v4(), 10_000, "PHP").await;
    assert_eq!((q["data"]["tier_off_cents"].as_i64(), q["data"]["points_spent"].as_i64()), (Some(0), Some(0)));
    s.delivery(account, "parcel", None).await;
    let me = s.me(s.tenant, account).await;
    assert_eq!((me["enabled"].as_bool(), me["balance"].as_i64(), me["percent"].as_i64()), (Some(false), Some(250), Some(0)));
    s.drop_db().await;
}

#[tokio::test]
async fn nothing_that_moves_points_answers_without_the_secret() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    s.delivery(account, "box", None).await;
    let shipment = Uuid::new_v4();
    s.spend(account, shipment, 100_000, "PHP").await;
    let mut body = s.price_body(account, 100_000, "PHP", true);
    body["shipment_id"] = json!(Uuid::new_v4());
    body["dry_run"] = json!(false);
    body["records"] = json!([s.record(account, Uuid::new_v4(), "parcel", Some(1), false)]);
    for path in ["release", "points/price", "points/spend", "points/import"] {
        let path = format!("/v1/internal/promotions/{path}");
        let body = if path.ends_with("release") { json!({ "shipment_id": shipment }) } else { body.clone() };
        for headers in [vec![], vec![("x-internal-secret", "wrong".to_owned())], vec![s.token(s.tenant, account, &[])]] {
            assert_eq!(s.http("POST", &path, &headers, Some(body.clone())).await.0, 401, "{path}");
        }
    }
    assert_eq!(s.balance(account).await, 0, "the spent points did not come back");
    s.drop_db().await;
}

#[tokio::test]
async fn history_is_earned_in_delivery_order_and_a_dry_run_writes_nothing() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    let ship = |n: u128| Uuid::from_u128(n);
    // Sent out of order; day says when each was delivered.
    let records = vec![
        s.record(account, ship(5), "parcel", Some(5), false),
        s.record(account, ship(1), "box", Some(1), false),
        s.record(account, ship(3), "parcel", Some(3), false),
        s.record(account, ship(2), "box", Some(2), false),
        s.record(account, ship(4), "parcel", Some(4), false),
        s.record(account, ship(6), "parcel", None, true),
        s.record(account, ship(7), "parcel", None, false),
        s.record(account, ship(8), "move", Some(6), false),
    ];
    // 250, +150 = 400, +60 = 460, +60 = 520, +75 = 595
    let dry = s.import(true, &records).await;
    assert_eq!(dry["accounts"][0]["points_added"], 595);
    assert_eq!((dry["accounts"][0]["tier"].as_str(), dry["skipped"].as_i64()), (Some("Gold"), Some(1)));
    assert_eq!(dry["kinds"], json!({ "box": 2, "move": 1, "parcel": 5 }));
    assert_eq!((s.count("moves").await, s.count("point_entries").await), (0, 0));

    let applied = s.import(false, &records).await;
    assert_eq!(applied["accounts"][0], dry["accounts"][0]);
    let again = s.import(false, &records).await;
    assert_eq!(again["accounts"][0]["points_added"], 0);
    assert_eq!(s.balance(account).await, 595);

    s.delivered(ship(1)).await; // imported, then its event
    s.delivered(ship(6)).await; // cancelled
    assert_eq!(s.balance(account).await, 595);
    s.delivered(ship(7)).await; // open at import, delivered now
    assert_eq!(s.balance(account).await, 670);
    s.drop_db().await;
}

#[tokio::test]
async fn the_import_fills_in_a_move_of_unknown_kind() {
    let Some(s) = svc().await else { return };
    let account = Uuid::new_v4();
    // Rows as they are today: booked (and one completed) with no kind.
    let (done, open) = (Uuid::new_v4(), Uuid::new_v4());
    for shipment in [done, open] {
        s.event(topics::SHIPMENT_CREATED, json!({ "shipment_id": shipment, "merchant_id": account })).await;
    }
    s.delivered(done).await;
    assert_eq!(s.balance(account).await, 0);
    let records = [s.record(account, done, "parcel", Some(1), false), s.record(account, open, "parcel", None, false)];
    s.import(false, &records).await;
    assert_eq!(s.balance(account).await, 150);
    s.delivered(open).await;
    assert_eq!(s.balance(account).await, 200);
    // Event first, with its kind, then the import.
    let live = s.delivery(account, "parcel", None).await;
    assert_eq!(s.balance(account).await, 260);
    s.import(false, &[s.record(account, live, "parcel", Some(2), false)]).await;
    assert_eq!(s.balance(account).await, 260);
    s.drop_db().await;
}
