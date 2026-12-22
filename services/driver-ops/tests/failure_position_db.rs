//! Failed-delivery reports carry the driver's position and time.
//!
//! Needs Postgres with driver-ops' migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::{sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use rdkafka::{
    consumer::{Consumer, StreamConsumer},
    mocking::MockCluster,
    producer::DefaultProducerContext,
    ClientConfig, Message,
};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_driver_ops::application::commands::{FailTaskCommand, LeaveTaskCommand};
use logisticos_driver_ops::application::services::TaskService;
use logisticos_driver_ops::domain::value_objects::leave_policy::PenaltyPolicy;
use logisticos_driver_ops::infrastructure::db::{
    PgDriverRepository, PgJobDropRepository, PgLocationRepository, PgTaskRepository,
};
use logisticos_errors::AppError;
use logisticos_events::{producer::KafkaProducer, topics};
use logisticos_types::{DriverId, TenantId};

struct Env {
    pool: PgPool,
    tasks: TaskService,
    consumer: StreamConsumer,
    tenant: Uuid,
    driver: Uuid,
    _cluster: MockCluster<'static, DefaultProducerContext>,
}

async fn env() -> Option<Env> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return None;
    };
    let pool = PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect");
    let cluster = MockCluster::new(1).expect("mock broker");
    cluster.create_topic(topics::DELIVERY_FAILED, 1, 1).expect("topic");
    let consumer: StreamConsumer = ClientConfig::new()
        .set("bootstrap.servers", cluster.bootstrap_servers())
        .set("group.id", Uuid::new_v4().to_string())
        .set("auto.offset.reset", "earliest")
        .create()
        .expect("consumer");
    consumer.subscribe(&[topics::DELIVERY_FAILED]).expect("subscribe");
    let tasks = TaskService::new(
        Arc::new(PgTaskRepository::new(pool.clone())),
        Arc::new(PgDriverRepository::new(pool.clone())),
        Arc::new(PgJobDropRepository::new(pool.clone())),
        Arc::new(PgLocationRepository::new(pool.clone())),
        Arc::new(KafkaProducer::new(&cluster.bootstrap_servers()).expect("producer")),
        PenaltyPolicy { grace_minutes: 10, drop_fee_pct: 0, waiting_fee_cents_per_hour: 0, drop_counts_as_declines: 1 },
    );
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO driver_ops.drivers (id, tenant_id, user_id, first_name, last_name, phone)
         VALUES ($1, $2, $1, 'T', 'D', '+630000000')",
    )
    .bind(driver).bind(tenant)
    .execute(&pool).await.expect("seed driver");
    Some(Env { pool, tasks, consumer, tenant, driver, _cluster: cluster })
}

impl Env {
    async fn task(&self) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO driver_ops.tasks
                (driver_id, route_id, shipment_id, task_type, sequence, status, address_line1, city,
                 lat, lng, customer_name, customer_phone)
             VALUES ($1, gen_random_uuid(), gen_random_uuid(), 'delivery', 1, 'in_progress', 'a', 'b',
                     14.5547, 121.0244, 'c', 'p')
             RETURNING id",
        )
        .bind(self.driver)
        .fetch_one(&self.pool).await.expect("seed task")
    }

    async fn fix(&self, lat: f64, lng: f64, minutes_ago: i64) {
        sqlx::query(
            "INSERT INTO driver_ops.driver_locations (driver_id, tenant_id, lat, lng, recorded_at)
             VALUES ($1, $2, $3, $4, NOW() - make_interval(mins => $5))",
        )
        .bind(self.driver).bind(self.tenant).bind(lat).bind(lng).bind(i32::try_from(minutes_ago).expect("mins"))
        .execute(&self.pool).await.expect("seed fix");
    }

    async fn fail(&self, task: Uuid, body: Value) -> Result<(), AppError> {
        // As the handler builds it: the body, then the id from the path.
        let cmd: FailTaskCommand = serde_json::from_value(body).expect("body");
        self.tasks
            .fail_task(&DriverId::from_uuid(self.driver), &TenantId::from_uuid(self.tenant), FailTaskCommand { task_id: task, ..cmd })
            .await
    }

    /// The `data` of the next delivery.failed event.
    async fn published(&self) -> Value {
        let msg = tokio::time::timeout(Duration::from_secs(20), self.consumer.recv())
            .await.expect("an event").expect("recv");
        let event: Value = serde_json::from_slice(msg.payload().expect("payload")).expect("json");
        event["data"].clone()
    }

    async fn status(&self, task: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM driver_ops.tasks WHERE id = $1")
            .bind(task).fetch_one(&self.pool).await.expect("status")
    }
}

fn has_no_position(data: &Value) -> bool {
    ["gps_lat", "gps_lng"].iter().all(|k| data.get(k).is_none())
}

fn time(v: &Value) -> DateTime<Utc> {
    serde_json::from_value(v.clone()).expect("timestamp")
}

#[tokio::test]
async fn an_old_app_sending_only_a_reason_is_unchanged() {
    let Some(env) = env().await else { return };
    let task = env.task().await;
    env.fail(task, json!({ "reason": "REFUSED" })).await.expect("fail");
    let data = env.published().await;
    assert_eq!(env.status(task).await, "failed");
    assert_eq!(data["reason"], "REFUSED");
    assert!(has_no_position(&data), "{data}");
    assert!(data.get("device_timestamp").is_none(), "{data}");
}

#[tokio::test]
async fn the_apps_position_and_time_are_published() {
    let Some(env) = env().await else { return };
    env.fix(1.0, 2.0, 0).await;
    let at = Utc::now() - chrono::Duration::hours(3);
    let task = env.task().await;
    env.fail(task, json!({ "reason": "REFUSED", "lat": 14.5548, "lng": 121.0245, "device_timestamp": at.to_rfc3339() }))
        .await.expect("fail");
    let data = env.published().await;
    assert_eq!((data["gps_lat"].as_f64(), data["gps_lng"].as_f64()), (Some(14.5548), Some(121.0245)));
    assert_eq!(time(&data["device_timestamp"]), at);
}

#[tokio::test]
async fn a_fresh_last_fix_stands_in_for_a_missing_position() {
    let Some(env) = env().await else { return };
    env.fix(14.5549, 121.0246, 2).await;
    let task = env.task().await;
    env.fail(task, json!({ "reason": "REFUSED" })).await.expect("fail");
    let data = env.published().await;
    assert_eq!((data["gps_lat"].as_f64(), data["gps_lng"].as_f64()), (Some(14.5549), Some(121.0246)));
}

#[tokio::test]
async fn a_stale_last_fix_is_not_used() {
    let Some(env) = env().await else { return };
    env.fix(14.5549, 121.0246, 6).await;
    let task = env.task().await;
    env.fail(task, json!({ "reason": "REFUSED" })).await.expect("fail");
    assert!(has_no_position(&env.published().await));
}

/// A report queued offline syncs later: where the driver is now says nothing
/// about where they were then.
#[tokio::test]
async fn a_fix_taken_long_after_the_failure_is_not_used() {
    let Some(env) = env().await else { return };
    env.fix(14.5549, 121.0246, 0).await;
    let task = env.task().await;
    let at = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    env.fail(task, json!({ "reason": "REFUSED", "device_timestamp": at })).await.expect("fail");
    let data = env.published().await;
    assert!(has_no_position(&data), "{data}");
    assert!(data.get("device_timestamp").is_some());
}

#[tokio::test]
async fn a_bad_or_future_time_is_ignored() {
    let Some(env) = env().await else { return };
    let future = (Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    for bad in [json!("yesterday"), json!(12), json!(future), json!(null)] {
        let task = env.task().await;
        env.fail(task, json!({ "reason": "REFUSED", "device_timestamp": bad })).await.expect("fail");
        assert!(env.published().await.get("device_timestamp").is_none(), "{bad}");
    }
}

#[tokio::test]
async fn half_a_position_or_one_off_the_map_is_refused() {
    let Some(env) = env().await else { return };
    let task = env.task().await;
    for body in [
        json!({ "reason": "REFUSED", "lat": 14.5 }),
        json!({ "reason": "REFUSED", "lng": 121.0 }),
        json!({ "reason": "REFUSED", "lat": 91.0, "lng": 121.0 }),
        json!({ "reason": "REFUSED", "lat": 14.5, "lng": -181.0 }),
    ] {
        let err = env.fail(task, body.clone()).await.expect_err("refused");
        assert!(matches!(err, AppError::Validation(_)), "{body}: {err:?}");
    }
    assert_eq!(env.status(task).await, "in_progress");
}

/// The other publisher: a driver released from the stop after the grace clock.
#[tokio::test]
async fn a_released_stop_is_published_with_a_position() {
    let Some(env) = env().await else { return };
    env.fix(14.5549, 121.0246, 1).await;
    for (sent, expected) in [
        (json!({ "reason_code": "x1", "lat": 14.5548, "lng": 121.0245 }), (14.5548, 121.0245)),
        (json!({ "reason_code": "x1" }), (14.5549, 121.0246)),
        (json!({ "reason_code": "x1", "lat": 99.0, "lng": 121.0 }), (14.5549, 121.0246)),
    ] {
        let task = env.task().await;
        sqlx::query("UPDATE driver_ops.tasks SET grace_expires_at = NOW() - INTERVAL '1 minute' WHERE id = $1")
            .bind(task).execute(&env.pool).await.expect("grace");
        let cmd: LeaveTaskCommand = serde_json::from_value(sent).expect("body");
        env.tasks
            .leave(&DriverId::from_uuid(env.driver), &TenantId::from_uuid(env.tenant), task, cmd)
            .await.expect("leave");
        let data = env.published().await;
        assert_eq!((data["gps_lat"].as_f64(), data["gps_lng"].as_f64()), (Some(expected.0), Some(expected.1)));
    }
}
