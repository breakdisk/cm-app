//! `POST /v1/location/bulk` over the real router: offline GPS breadcrumbs.
//!
//! Needs Postgres with driver-ops' migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_auth::{claims::Claims, jwt::JwtService};
use logisticos_driver_ops::api::http::{router, AppState};
use logisticos_driver_ops::application::services::{DriverService, LocationService, TaskService};
use logisticos_driver_ops::domain::entities::HosPolicy;
use logisticos_driver_ops::domain::value_objects::leave_policy::PenaltyPolicy;
use logisticos_driver_ops::infrastructure::db::{
    InMemoryProviderStore, PgCreditStore, PgDriverRepository, PgDutySessionRepository, PgHubDropStore,
    PgIdleDriverStore, PgJobDropRepository, PgLocationRepository, PgPartnerLinks, PgTaskRepository,
};
use logisticos_events::producer::KafkaProducer;

struct Env {
    pool: PgPool,
    url: String,
    tenant: Uuid,
    driver: Uuid,
    token: String,
}

async fn env() -> Option<Env> {
    let Ok(db) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return None;
    };
    let pool = PgPoolOptions::new().max_connections(4).connect(&db).await.expect("connect");
    // Nothing on this route publishes.
    let kafka = Arc::new(KafkaProducer::new("127.0.0.1:1").expect("producer"));
    let drivers = Arc::new(PgDriverRepository::new(pool.clone()));
    let locations = Arc::new(PgLocationRepository::new(pool.clone()));
    let duty = Arc::new(PgDutySessionRepository::new(pool.clone()));
    let jwt = Arc::new(JwtService::new("jwt", 3600, 86400));
    let state = Arc::new(AppState {
        driver_service: Arc::new(DriverService::new(drivers.clone() as _, duty.clone() as _)),
        task_service: Arc::new(TaskService::new(
            Arc::new(PgTaskRepository::new(pool.clone())),
            drivers.clone() as _,
            Arc::new(PgJobDropRepository::new(pool.clone())),
            locations.clone() as _,
            kafka.clone(),
            PenaltyPolicy { grace_minutes: 0, drop_fee_pct: 0, waiting_fee_cents_per_hour: 0, drop_counts_as_declines: 1 },
        )),
        location_service: Arc::new(LocationService::new(
            drivers as _,
            locations as _,
            kafka,
            duty as _,
            HosPolicy { max_on_duty_minutes: 600, window_hours: 24, enforce: false },
        )),
        jwt: jwt.clone(),
        roster_tx: tokio::sync::broadcast::channel(1).0,
        fcm: None,
        providers: Arc::new(InMemoryProviderStore::default()),
        credits: Arc::new(PgCreditStore::new(pool.clone())),
        idle: Arc::new(PgIdleDriverStore::new(pool.clone())),
        hub_drops: PgHubDropStore::new(pool.clone()),
        partner_links: PgPartnerLinks::new(pool.clone()),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, router(state)).await });

    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO driver_ops.drivers (id, tenant_id, user_id, first_name, last_name, phone, lat, lng)
         VALUES ($1, $2, $1, 'T', 'D', '+630000000', 1.5, 2.5)",
    )
    .bind(driver).bind(tenant)
    .execute(&pool).await.expect("seed driver");
    let claims = Claims::new(driver, tenant, "t".into(), "starter".into(), "d@example.test".into(), vec![], vec![], 3600);
    let token = jwt.issue_access_token(claims).expect("token");
    Some(Env { pool, url, tenant, driver, token })
}

impl Env {
    async fn send(&self, locations: Vec<Value>, token: Option<&str>) -> u16 {
        let mut req = reqwest::Client::new()
            .post(format!("{}/v1/location/bulk", self.url))
            .json(&json!({ "locations": locations }));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        req.send().await.expect("send").status().as_u16()
    }

    async fn rows(&self) -> Vec<(Uuid, f64, Option<f32>)> {
        sqlx::query_as(
            "SELECT tenant_id, lat, speed_kmh FROM driver_ops.driver_locations
             WHERE driver_id = $1 ORDER BY recorded_at",
        )
        .bind(self.driver)
        .fetch_all(&self.pool).await.expect("rows")
    }

    async fn position(&self) -> (Option<f64>, Option<f64>, Option<DateTime<Utc>>) {
        sqlx::query_as("SELECT lat, lng, last_location_at FROM driver_ops.drivers WHERE id = $1")
            .bind(self.driver)
            .fetch_one(&self.pool).await.expect("position")
    }
}

/// As the app serializes one.
fn point(lat: f64, at: DateTime<Utc>) -> Value {
    json!({ "lat": lat, "lng": 121.0, "accuracy_m": 8.0, "speed_kmh": 20.0, "heading": 90.0,
            "recorded_at": at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true) })
}

#[tokio::test]
async fn a_batch_is_stored_once_and_the_current_position_stays() {
    let Some(env) = env().await else { return };
    let before = env.position().await;
    let now = Utc::now();
    let mut batch = vec![
        point(14.1, now - Duration::hours(2)),
        point(14.2, now - Duration::hours(1)),
        // Skipped without failing the rest.
        point(99.0, now - Duration::minutes(30)),
        point(14.3, now - Duration::days(8)),
    ];
    assert_eq!(env.send(batch.clone(), Some(&env.token)).await, 204);
    let expected = vec![(env.tenant, 14.1, Some(20.0)), (env.tenant, 14.2, Some(20.0))];
    assert_eq!(env.rows().await, expected);

    // The answer was lost and the app sends it all again, with one point more.
    assert_eq!(env.send(batch.clone(), Some(&env.token)).await, 204);
    assert_eq!(env.rows().await, expected);
    batch.push(point(14.4, now - Duration::minutes(1)));
    assert_eq!(env.send(batch, Some(&env.token)).await, 204);
    assert_eq!(env.rows().await.len(), 3);

    assert_eq!(env.position().await, before);
}

#[tokio::test]
async fn it_needs_a_token_and_bounds_the_batch() {
    let Some(env) = env().await else { return };
    let now = Utc::now();
    assert_eq!(env.send(vec![point(14.1, now)], None).await, 401);
    assert_eq!(env.send(vec![], Some(&env.token)).await, 204);
    let many: Vec<Value> = (0..1001).map(|i| point(14.1, now - Duration::seconds(i))).collect();
    assert_eq!(env.send(many.clone(), Some(&env.token)).await, 422);
    assert!(env.rows().await.is_empty());
    assert_eq!(env.send(many[..1000].to_vec(), Some(&env.token)).await, 204);
    assert_eq!(env.rows().await.len(), 1000);
}
