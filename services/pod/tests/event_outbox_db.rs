//! A proof and its event are written together, and the event reaches the broker
//! however long that takes. Needs Postgres with the pod migrations applied:
//! skipped locally without DATABASE_URL, fatal in CI.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_pod::application::commands::{SubmitPickupCommand, SubmitPodCommand};
use logisticos_pod::application::services::PodService;
use logisticos_pod::domain::entities::{PopStatus, ProofOfDelivery, ProofOfPickup};
use logisticos_pod::domain::events::OutboxEvent;
use logisticos_pod::domain::repositories::{PickupRepository, PodRepository};
use logisticos_pod::domain::value_objects::delivery_pin::DeliveryPinPolicy;
use logisticos_pod::infrastructure::db::outbox::relay_once;
use logisticos_pod::infrastructure::db::{
    PgOtpRepository, PgPickupRepository, PgPodRepository, PgTelemetryRepository,
};
use logisticos_pod::infrastructure::external::sms::NoOpSmsAdapter;
use logisticos_pod::infrastructure::external::storage::{PresignedUpload, StorageAdapter};
use logisticos_pod::infrastructure::messaging::EventSink;
use logisticos_types::{DriverId, TenantId};

struct NoStorage;

#[async_trait]
impl StorageAdapter for NoStorage {
    async fn presign_upload(&self, key: &str, _ct: &str, _ttl: u32) -> anyhow::Result<PresignedUpload> {
        Ok(PresignedUpload { url: format!("https://s3.test/{key}"), headers: Default::default() })
    }
    async fn presign_download(&self, key: &str, _ttl: u32) -> anyhow::Result<String> {
        Ok(format!("https://s3.test/dl/{key}"))
    }
    async fn object_exists(&self, _key: &str) -> anyhow::Result<bool> { Ok(true) }
    async fn delete(&self, _key: &str) -> anyhow::Result<()> { Ok(()) }
}

/// The relay drains the whole table, so these tests take turns.
static TABLE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Stands in for Kafka: records what it accepts, refuses all while `down`.
#[derive(Default)]
struct Broker {
    down: Mutex<bool>,
    got:  Mutex<Vec<(String, String, String)>>,
}

impl Broker {
    fn set_down(&self, down: bool) {
        *self.down.lock().expect("lock") = down;
    }

    /// `(topic, envelope)` of one tenant's events, in the order they arrived.
    fn received(&self, tenant: Uuid) -> Vec<(String, serde_json::Value)> {
        self.got.lock().expect("lock").iter()
            .filter(|(_, key, _)| *key == tenant.to_string())
            .map(|(topic, _, payload)| (topic.clone(), serde_json::from_str(payload).expect("json")))
            .collect()
    }
}

#[async_trait]
impl EventSink for Broker {
    async fn publish(&self, topic: &str, key: &str, payload: &str) -> anyhow::Result<()> {
        // Long enough for a second relay to start while this one is sending.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        anyhow::ensure!(!*self.down.lock().expect("lock"), "broker down");
        self.got.lock().expect("lock").push((topic.into(), key.into(), payload.into()));
        Ok(())
    }
}

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(8).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

fn service(pool: &PgPool) -> PodService {
    PodService::new(
        Arc::new(PgPodRepository::new(pool.clone())),
        Arc::new(PgOtpRepository::new(pool.clone())),
        Arc::new(PgPickupRepository::new(pool.clone())),
        Arc::new(PgTelemetryRepository::new(pool.clone())),
        Arc::new(NoStorage),
        Arc::new(NoStorage),
        Arc::new(NoOpSmsAdapter),
        None,
        DeliveryPinPolicy { required: false, ..Default::default() },
    )
}

fn draft_pickup(tenant: Uuid, driver: Uuid, shipment: Uuid) -> ProofOfPickup {
    ProofOfPickup::new(
        tenant, shipment, Uuid::new_v4(), driver,
        14.5995, 120.9842, true, false, None, "balikbayan".into(), None, None,
    )
}

async fn submit_pickup(pool: &PgPool, pop: &ProofOfPickup) -> Result<Uuid, logisticos_errors::AppError> {
    let cmd: SubmitPickupCommand = serde_json::from_value(serde_json::json!({
        "pop_id": pop.id, "scanned_barcode": "CM-1", "cash_collected_cents": 250_000,
    }))
    .expect("command");
    service(pool)
        .submit_pickup(&DriverId::from_uuid(pop.driver_id), &TenantId::from_uuid(pop.tenant_id), cmd, "PH1".into())
        .await
}

#[tokio::test]
async fn a_pickup_submitted_while_the_broker_is_down_still_has_its_event() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    let pop = draft_pickup(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    PgPickupRepository::new(pool.clone()).save(&pop).await.expect("seed");

    submit_pickup(&pool, &pop).await.expect("submitted");

    let waiting: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pod.event_outbox WHERE tenant_id = $1 AND published_at IS NULL",
    )
    .bind(pop.tenant_id)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(waiting, 1);
}

async fn submit_pod(pool: &PgPool, pod: &ProofOfDelivery) -> Result<Uuid, logisticos_errors::AppError> {
    let cmd: SubmitPodCommand = serde_json::from_value(serde_json::json!({
        "pod_id": pod.id, "cod_collected_cents": 5_000,
    }))
    .expect("command");
    service(pool)
        .submit(&DriverId::from_uuid(pod.driver_id), &TenantId::from_uuid(pod.tenant_id), cmd)
        .await
}

async fn saved_pickup(pool: &PgPool, tenant: Uuid, shipment: Uuid) -> ProofOfPickup {
    let pop = draft_pickup(tenant, Uuid::new_v4(), shipment);
    PgPickupRepository::new(pool.clone()).save(&pop).await.expect("seed");
    pop
}

/// How many events a tenant has queued, sent or not.
async fn queued(pool: &PgPool, tenant: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM pod.event_outbox WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(pool)
        .await
        .expect("count")
}

async fn status_of(pool: &PgPool, pop: &ProofOfPickup) -> PopStatus {
    PgPickupRepository::new(pool.clone())
        .find_by_id(pop.tenant_id, pop.id).await.expect("read").expect("pop").status
}

#[tokio::test]
async fn a_failed_publish_is_sent_later_exactly_once_and_in_order() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    let broker = Broker::default();
    let (tenant, shipment) = (Uuid::new_v4(), Uuid::new_v4());
    let pop = saved_pickup(&pool, tenant, shipment).await;
    let pod = ProofOfDelivery::new(
        tenant, shipment, Uuid::new_v4(), Uuid::new_v4(), "R".into(),
        14.5995, 120.9842, true, false, None, false, false,
    );
    PgPodRepository::new(pool.clone()).save(&pod).await.expect("seed");
    // Whatever earlier runs left behind, so it cannot fill the batch.
    while relay_once(&pool, &broker).await.expect("drain") > 0 {}

    submit_pickup(&pool, &pop).await.expect("pickup");
    submit_pod(&pool, &pod).await.expect("delivery");

    broker.set_down(true);
    relay_once(&pool, &broker).await.expect_err("broker down");
    assert!(broker.received(tenant).is_empty());
    let attempts: Vec<i32> = sqlx::query_scalar(
        "SELECT attempts FROM pod.event_outbox WHERE tenant_id = $1 ORDER BY seq",
    )
    .bind(tenant).fetch_all(&pool).await.expect("attempts");
    assert_eq!(attempts, [1, 0], "the second must wait for the first");

    broker.set_down(false);
    assert_eq!(relay_once(&pool, &broker).await.expect("sent"), 2);
    assert_eq!(relay_once(&pool, &broker).await.expect("nothing left"), 0);

    let got = broker.received(tenant);
    let topics: Vec<&str> = got.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(topics, ["logisticos.pod.pickup.captured", "logisticos.pod.captured"]);
    // The envelope consumers already read, with an id that names the proof.
    for ((topic, event), proof) in got.iter().zip([pop.id, pod.id]) {
        assert_eq!(event["id"], serde_json::json!(Uuid::new_v5(&proof, topic.as_bytes())));
        assert_eq!(event["source"], "pod");
        assert_eq!(event["tenant_id"], serde_json::json!(tenant));
        assert_eq!(event["data"]["shipment_id"], serde_json::json!(shipment));
    }
    assert_eq!(got[0].1["event_type"], "pickup.captured");
    assert_eq!(got[0].1["data"]["cash_collected_cents"], 250_000);
    assert_eq!(got[1].1["event_type"], "pod.captured");
    assert_eq!(got[1].1["data"]["cod_amount_cents"], 5_000);
}

#[tokio::test]
async fn two_relays_at_once_send_each_event_once() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    let broker = Broker::default();
    while relay_once(&pool, &broker).await.expect("drain") > 0 {}
    let tenant = Uuid::new_v4();
    for _ in 0..5 {
        let pop = saved_pickup(&pool, tenant, Uuid::new_v4()).await;
        submit_pickup(&pool, &pop).await.expect("pickup");
    }

    let (a, b) = tokio::join!(relay_once(&pool, &broker), relay_once(&pool, &broker));

    assert_eq!(a.expect("a") + b.expect("b"), 5);
    assert_eq!(broker.received(tenant).len(), 5);
}

#[tokio::test]
async fn a_proof_that_is_rolled_back_leaves_no_event() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    let (tenant, shipment) = (Uuid::new_v4(), Uuid::new_v4());
    let second = saved_pickup(&pool, tenant, shipment).await;
    let first = saved_pickup(&pool, tenant, shipment).await;
    submit_pickup(&pool, &first).await.expect("first");

    // The database allows one submitted pickup per shipment.
    submit_pickup(&pool, &second).await.expect_err("duplicate pickup");

    assert_eq!(queued(&pool, tenant).await, 1);
    assert_eq!(status_of(&pool, &second).await, PopStatus::Draft);
}

#[tokio::test]
async fn an_event_that_cannot_be_stored_takes_the_proof_with_it() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    let mut pop = saved_pickup(&pool, Uuid::new_v4(), Uuid::new_v4()).await;
    pop.submit();
    // Postgres text takes no NUL, so the outbox insert fails.
    let event = OutboxEvent {
        id: Uuid::new_v4(), tenant_id: pop.tenant_id, topic: "t", payload: "\0".into(),
    };

    PgPickupRepository::new(pool.clone())
        .save_submitted(&pop, &event).await.expect_err("event refused");

    assert_eq!(status_of(&pool, &pop).await, PopStatus::Draft);
}

#[tokio::test]
async fn a_submit_that_arrives_twice_at_once_queues_one_event() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    let pop = saved_pickup(&pool, Uuid::new_v4(), Uuid::new_v4()).await;

    let (a, b) = tokio::join!(submit_pickup(&pool, &pop), submit_pickup(&pool, &pop));

    assert_eq!([a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(), 1, "{a:?} {b:?}");
    assert_eq!(queued(&pool, pop.tenant_id).await, 1);
}
