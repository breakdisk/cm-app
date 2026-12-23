//! Drives the analytics consumer's handler into a real database, through to the
//! KPI query the dashboard reads.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI, where a missing
//! database means the harness broke.

use chrono::NaiveDate;
use serde_json::{json, Value};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool};
use uuid::Uuid;

use logisticos_analytics::application::handlers::handle;
use logisticos_analytics::infrastructure::db::AnalyticsDb;
use logisticos_events::{topics, Event};

const COMPLETED: &str = include_str!("../../../libs/events/fixtures/delivery.completed.json");
const FAILED: &str = include_str!("../../../libs/events/fixtures/delivery.failed.json");

fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set — Postgres provisioning failed. \
                 These tests prove delivery events are recorded; they must not be skipped here."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

struct Scratch {
    admin: PgPool,
    name: String,
    pool: PgPool,
}

impl Scratch {
    async fn create(url: &str) -> Self {
        let base: PgConnectOptions = url.parse().expect("DATABASE_URL parses");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(base.clone())
            .await
            .expect("connect admin");
        let name = format!("analytics_consumer_{}", Uuid::new_v4().simple());
        sqlx::query(&format!(r#"CREATE DATABASE "{name}""#))
            .execute(&admin)
            .await
            .expect("create scratch database");

        let opts = base.database(&name).disable_statement_logging();
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .after_connect(|c, _| {
                Box::pin(async move {
                    // Same search_path the service uses.
                    sqlx::query("SET search_path TO analytics, public").execute(&mut *c).await?;
                    Ok(())
                })
            })
            .connect_with(opts)
            .await
            .expect("connect scratch");
        logisticos_common::migrations::run(&pool, "analytics", &sqlx::migrate!("./migrations"))
            .await
            .expect("migrate analytics");

        Self { admin, name, pool }
    }

    async fn rows(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM analytics.shipment_events")
            .fetch_one(&self.pool)
            .await
            .expect("count")
    }

    async fn drop_db(self) {
        self.pool.close().await;
        let _ = sqlx::query(&format!(r#"DROP DATABASE IF EXISTS "{}" WITH (FORCE)"#, self.name))
            .execute(&self.admin)
            .await;
    }
}

fn parsed(fixture: &str) -> Value {
    serde_json::from_str(fixture).expect("fixture is JSON")
}

fn uuid_at(v: &Value, pointer: &str) -> Uuid {
    v.pointer(pointer).and_then(Value::as_str).expect("field").parse().expect("uuid")
}

/// An envelope dated inside the queried range, as a producer would send it.
fn envelope(event_type: &str, tenant: Uuid, data: Value) -> Vec<u8> {
    let mut e = Event::new("test", event_type, tenant, data);
    e.time = "2026-01-15T06:00:00Z".parse().expect("time");
    serde_json::to_vec(&e).expect("event")
}

/// The fields payments' `CodReconciled` puts on `cod.collected`.
fn cod(tenant: Uuid, shipment: Uuid, amount_cents: i64) -> Vec<u8> {
    envelope(
        "cod.collected",
        tenant,
        json!({
            "cod_id": Uuid::new_v4(),
            "shipment_id": shipment,
            "tenant_id": tenant,
            "amount_cents": amount_cents,
            "merchant_credit_cents": amount_cents,
            "platform_fee_cents": 0,
            "tracking_number": "CM-PH1-S0000001X",
            "customer_phone": "",
            "customer_name": "",
        }),
    )
}

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, 15).expect("date")
}

#[tokio::test]
async fn lifecycle_events_reach_the_delivery_kpis_once_each() {
    let Some(url) = database_url() else { return };
    let s = Scratch::create(&url).await;
    let db = AnalyticsDb::new(s.pool.clone());

    let completed = parsed(COMPLETED);
    let tenant = uuid_at(&completed, "/tenant_id");
    let shipment = uuid_at(&completed, "/data/shipment_id");

    let created = envelope(
        "shipment.created",
        tenant,
        json!({ "shipment_id": shipment, "merchant_id": Uuid::new_v4(), "service_type": "standard" }),
    );
    let cancelled = envelope(
        "shipment.cancelled",
        tenant,
        json!({ "shipment_id": Uuid::new_v4(), "reason": "payment_expired" }),
    );

    // Every message twice: a redelivery must not be counted again.
    for _ in 0..2 {
        handle(&db, topics::SHIPMENT_CREATED, &created).await.expect("created");
        handle(&db, topics::DELIVERY_FAILED, FAILED.as_bytes()).await.expect("failed");
        handle(&db, topics::DELIVERY_COMPLETED, COMPLETED.as_bytes()).await.expect("completed");
        handle(&db, topics::SHIPMENT_CANCELLED, &cancelled).await.expect("cancelled");
    }
    handle(&db, topics::COD_COLLECTED, &cod(tenant, shipment, 125_000)).await.expect("cod");
    // Another tenant naming this shipment changes nothing.
    handle(&db, topics::COD_COLLECTED, &cod(Uuid::new_v4(), shipment, 1)).await.expect("foreign cod");

    let k = db.delivery_kpis(tenant, day(), day()).await.expect("kpis");
    assert_eq!(
        (k.total_shipments, k.delivered, k.failed, k.cancelled),
        (1, 1, 1, 1)
    );
    assert_eq!((k.cod_shipments, k.cod_collected_cents), (1, 125_000));
    assert_eq!(s.rows().await, 4);

    let days = db.daily_timeseries(tenant, day(), day()).await.expect("timeseries");
    assert_eq!(days.len(), 1);
    assert_eq!(days[0].cod_collected_cents, 125_000);
    let drivers = db.driver_performance(tenant, day(), day(), 10).await.expect("drivers");
    assert_eq!(drivers.len(), 1);
    assert_eq!((drivers[0].successful, drivers[0].failed), (1, 1));
    assert_eq!(drivers[0].cod_collected_cents, 125_000);

    s.drop_db().await;
}

#[tokio::test]
async fn an_event_without_a_tenant_is_not_recorded() {
    let Some(url) = database_url() else { return };
    let s = Scratch::create(&url).await;
    let db = AnalyticsDb::new(s.pool.clone());

    for tenant in [Some(Value::from(Uuid::nil().to_string())), None] {
        let mut event = parsed(COMPLETED);
        match tenant {
            Some(t) => event["tenant_id"] = t,
            None => {
                event.as_object_mut().expect("object").remove("tenant_id");
            }
        }
        let payload = serde_json::to_vec(&event).expect("event");
        handle(&db, topics::DELIVERY_COMPLETED, &payload).await.expect("skipped, not an error");
    }
    assert_eq!(s.rows().await, 0);

    s.drop_db().await;
}
