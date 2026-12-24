//! `POST /v1/internal/drivers/:user_id/partner` over the real router.
//!
//! Needs Postgres with driver-ops' migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::sync::Arc;

use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_driver_ops::api::http::{router, AppState};
use logisticos_driver_ops::application::services::{DriverService, LocationService, TaskService};
use logisticos_driver_ops::domain::entities::HosPolicy;
use logisticos_driver_ops::domain::repositories::DriverRepository;
use logisticos_driver_ops::domain::value_objects::leave_policy::PenaltyPolicy;
use logisticos_driver_ops::infrastructure::db::{
    InMemoryProviderStore, PgCreditStore, PgDriverRepository, PgDutySessionRepository, PgHubDropStore,
    PgIdleDriverStore, PgJobDropRepository, PgLocationRepository, PgPartnerLinks, PgTaskRepository,
};
use logisticos_events::producer::KafkaProducer;

const SECRET: &str = "test-internal-secret";

struct Env {
    pool: PgPool,
    url: String,
}

async fn env() -> Option<Env> {
    let Ok(db) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return None;
    };
    // Every test here sets the same value.
    std::env::set_var(logisticos_auth::internal::SECRET_ENV, SECRET);
    // Report mode eases the rollout of older routes; this one has no old caller.
    std::env::set_var(logisticos_auth::internal::MODE_ENV, "report");
    let pool = PgPoolOptions::new().max_connections(8).connect(&db).await.expect("connect");
    // Nothing on these routes publishes.
    let kafka = Arc::new(KafkaProducer::new("127.0.0.1:1").expect("producer"));
    let drivers = Arc::new(PgDriverRepository::new(pool.clone()));
    let locations = Arc::new(PgLocationRepository::new(pool.clone()));
    let duty = Arc::new(PgDutySessionRepository::new(pool.clone()));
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
        jwt: Arc::new(logisticos_auth::jwt::JwtService::new("jwt", 3600, 86400)),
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
    Some(Env { pool, url })
}

impl Env {
    async fn driver(&self, tenant: Uuid, carrier: Option<Uuid>) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO driver_ops.drivers (id, tenant_id, user_id, first_name, last_name, phone, carrier_id)
             VALUES ($1, $2, $1, 'T', 'D', '+630000000', $3)",
        )
        .bind(id).bind(tenant).bind(carrier)
        .execute(&self.pool).await.expect("seed driver");
        id
    }

    async fn task(&self, driver: Uuid, status: &str) {
        sqlx::query(
            "INSERT INTO driver_ops.tasks
                (driver_id, route_id, shipment_id, task_type, sequence, status, address_line1, city,
                 customer_name, customer_phone)
             VALUES ($1, gen_random_uuid(), gen_random_uuid(), 'delivery', 1, $2, 'a', 'b', 'c', 'p')",
        )
        .bind(driver).bind(status)
        .execute(&self.pool).await.expect("seed task");
    }

    async fn link(&self, user: Uuid, tenant: Uuid, carrier: Uuid, secret: Option<&str>) -> (u16, Value) {
        let mut req = reqwest::Client::new()
            .post(format!("{}/v1/internal/drivers/{user}/partner", self.url))
            .json(&json!({ "tenant_id": tenant, "carrier_id": carrier }));
        if let Some(s) = secret {
            req = req.header(logisticos_auth::internal::HEADER, s);
        }
        let res = req.send().await.expect("send");
        let status = res.status().as_u16();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    async fn carrier_of(&self, driver: Uuid) -> Option<Uuid> {
        sqlx::query_scalar("SELECT carrier_id FROM driver_ops.drivers WHERE id = $1")
            .bind(driver).fetch_one(&self.pool).await.expect("carrier")
    }
}

#[tokio::test]
async fn links_a_free_driver_and_repeating_changes_nothing() {
    let Some(env) = env().await else { return };
    let (tenant, store) = (Uuid::new_v4(), Uuid::new_v4());
    let driver = env.driver(tenant, None).await;
    env.task(driver, "completed").await;
    let (status, body) = env.link(driver, tenant, store, Some(SECRET)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(env.carrier_of(driver).await, Some(store));

    // A rider already at this store may be busy with its work.
    env.task(driver, "pending").await;
    let stamp = || async {
        sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>("SELECT updated_at FROM driver_ops.drivers WHERE id = $1")
            .bind(driver).fetch_one(&env.pool).await.expect("updated_at")
    };
    let before = stamp().await;
    assert_eq!(env.link(driver, tenant, store, Some(SECRET)).await.0, 200);
    assert_eq!(stamp().await, before);
}

#[tokio::test]
async fn refusals_carry_a_code_and_change_nothing() {
    let Some(env) = env().await else { return };
    let (tenant, store, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

    let taken = env.driver(tenant, Some(other)).await;
    let (status, body) = env.link(taken, tenant, store, Some(SECRET)).await;
    assert_eq!((status, body["error"]["code"].as_str()), (409, Some("other_partner")), "{body}");
    assert!(body["error"]["message"].is_string());
    assert_eq!(env.carrier_of(taken).await, Some(other));

    for open in ["pending", "in_progress"] {
        let busy = env.driver(tenant, None).await;
        env.task(busy, open).await;
        let (status, body) = env.link(busy, tenant, store, Some(SECRET)).await;
        assert_eq!((status, body["error"]["code"].as_str()), (409, Some("driver_busy")), "{open}: {body}");
        assert_eq!(env.carrier_of(busy).await, None);
    }

    let inactive = env.driver(tenant, None).await;
    sqlx::query("UPDATE driver_ops.drivers SET is_active = FALSE WHERE id = $1")
        .bind(inactive).execute(&env.pool).await.expect("deactivate");
    let elsewhere = env.driver(Uuid::new_v4(), None).await;
    for user in [inactive, elsewhere, Uuid::new_v4()] {
        let (status, body) = env.link(user, tenant, store, Some(SECRET)).await;
        assert_eq!((status, body["error"]["code"].as_str()), (404, Some("driver_not_found")), "{body}");
    }
    assert_eq!(env.carrier_of(elsewhere).await, None);
}

#[tokio::test]
async fn two_stores_asking_at_once_one_wins() {
    let Some(env) = env().await else { return };
    let tenant = Uuid::new_v4();
    for _ in 0..10 {
        let driver = env.driver(tenant, None).await;
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let (ra, rb) = tokio::join!(
            env.link(driver, tenant, a, Some(SECRET)),
            env.link(driver, tenant, b, Some(SECRET)),
        );
        let mut statuses = [ra.0, rb.0];
        statuses.sort_unstable();
        assert_eq!(statuses, [200, 409], "{ra:?} {rb:?}");
        let (winner, loser) = if ra.0 == 200 { (a, rb) } else { (b, ra) };
        assert_eq!(loser.1["error"]["code"], "other_partner");
        assert_eq!(env.carrier_of(driver).await, Some(winner));
    }
}

#[tokio::test]
async fn refused_without_the_internal_secret_even_in_report_mode() {
    let Some(env) = env().await else { return };
    let tenant = Uuid::new_v4();
    let driver = env.driver(tenant, None).await;
    for secret in [None, Some("wrong")] {
        assert_eq!(env.link(driver, tenant, Uuid::new_v4(), secret).await.0, 401);
    }
    assert_eq!(env.carrier_of(driver).await, None);
}

#[tokio::test]
async fn a_save_read_before_the_link_does_not_undo_it() {
    let Some(env) = env().await else { return };
    let (tenant, store) = (Uuid::new_v4(), Uuid::new_v4());
    let driver = env.driver(tenant, None).await;
    let repo = PgDriverRepository::new(env.pool.clone());
    let stale = repo.find_by_user_id(driver).await.expect("read").expect("driver");
    assert_eq!(env.link(driver, tenant, store, Some(SECRET)).await.0, 200);

    repo.save(&stale).await.expect("save");
    assert_eq!(env.carrier_of(driver).await, Some(store));
}

impl Env {
    async fn unlink(&self, user: Uuid, tenant: Uuid, carrier: Uuid, secret: Option<&str>) -> (u16, Value) {
        let url = format!("{}/v1/internal/drivers/{user}/partner?tenant_id={tenant}&carrier_id={carrier}", self.url);
        let mut req = reqwest::Client::new().delete(url);
        if let Some(s) = secret {
            req = req.header(logisticos_auth::internal::HEADER, s);
        }
        let res = req.send().await.expect("send");
        let status = res.status().as_u16();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    /// The columns of dispatch's table that unlinking reads.
    async fn assignment(&self, driver: Uuid, status: &str) {
        for sql in [
            "CREATE SCHEMA IF NOT EXISTS dispatch",
            "CREATE TABLE IF NOT EXISTS dispatch.driver_assignments (driver_id UUID NOT NULL, status TEXT NOT NULL)",
        ] {
            // Two tests may create it at the same moment; the insert below is the check.
            let _ = sqlx::query(sql).execute(&self.pool).await;
        }
        sqlx::query("INSERT INTO dispatch.driver_assignments (driver_id, status) VALUES ($1, $2)")
            .bind(driver).bind(status)
            .execute(&self.pool).await.expect("seed assignment");
    }
}

#[tokio::test]
async fn unlinking_clears_only_this_stores_free_rider() {
    let Some(env) = env().await else { return };
    let (tenant, store, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let driver = env.driver(tenant, Some(store)).await;
    env.task(driver, "completed").await;
    env.assignment(driver, "completed").await;

    for secret in [None, Some("wrong")] {
        assert_eq!(env.unlink(driver, tenant, store, secret).await.0, 401);
    }
    // Another store's or another tenant's request changes nothing.
    assert_eq!(env.unlink(driver, tenant, other, Some(SECRET)).await.0, 204);
    assert_eq!(env.unlink(driver, Uuid::new_v4(), store, Some(SECRET)).await.0, 204);
    assert_eq!(env.carrier_of(driver).await, Some(store));

    for _ in 0..2 {
        assert_eq!(env.unlink(driver, tenant, store, Some(SECRET)).await.0, 204);
        assert_eq!(env.carrier_of(driver).await, None);
    }
}

#[tokio::test]
async fn a_rider_with_open_work_is_not_unlinked() {
    let Some(env) = env().await else { return };
    let (tenant, store) = (Uuid::new_v4(), Uuid::new_v4());
    for (task, assignment) in [(Some("pending"), None), (Some("in_progress"), None), (None, Some("accepted")), (None, Some("pending"))] {
        let driver = env.driver(tenant, Some(store)).await;
        if let Some(s) = task {
            env.task(driver, s).await;
        }
        // A batch just given: its tasks may not have arrived yet.
        env.assignment(driver, assignment.unwrap_or("completed")).await;
        let (status, body) = env.unlink(driver, tenant, store, Some(SECRET)).await;
        assert_eq!((status, body["error"]["code"].as_str()), (409, Some("driver_busy")), "{body}");
        assert_eq!(env.carrier_of(driver).await, Some(store));
    }
}
