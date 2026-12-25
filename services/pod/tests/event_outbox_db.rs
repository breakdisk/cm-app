//! A proof and its event are written together, and the event reaches the broker
//! however long that takes. Needs Postgres with the pod migrations applied:
//! skipped locally without DATABASE_URL, fatal in CI.

mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rdkafka::{error::KafkaError, types::RDKafkaErrorCode};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_pod::application::commands::{SubmitPickupCommand, SubmitPodCommand};
use logisticos_pod::application::services::PodService;
use logisticos_pod::domain::entities::{PodStatus, PopStatus, ProofOfDelivery, ProofOfPickup};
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
use logisticos_errors::AppError;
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

/// Stands in for Kafka: records what it accepts. While `down` everything times
/// out, as does anything keyed to a `stuck` tenant; a payload containing
/// `too-big` is rejected for good.
#[derive(Default)]
struct Broker {
    down:  Mutex<bool>,
    stuck: Mutex<Option<Uuid>>,
    tries: Mutex<usize>,
    got:   Mutex<Vec<(String, String, String)>>,
}

/// An error as `KafkaProducer` reports it.
fn kafka(code: RDKafkaErrorCode) -> anyhow::Error {
    anyhow::Error::new(KafkaError::MessageProduction(code)).context("Kafka publish failed")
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
        *self.tries.lock().expect("lock") += 1;
        let stuck = self.stuck.lock().expect("lock").is_some_and(|t| key == t.to_string());
        if *self.down.lock().expect("lock") || stuck {
            return Err(kafka(RDKafkaErrorCode::MessageTimedOut));
        }
        if payload.contains("too-big") {
            return Err(kafka(RDKafkaErrorCode::MessageSizeTooLarge));
        }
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
    .checking_job_holder(Some(Arc::new(common::Holds)), Default::default())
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

async fn saved_pod(pool: &PgPool, tenant: Uuid, shipment: Uuid) -> ProofOfDelivery {
    let mut pod = ProofOfDelivery::new(
        tenant, shipment, Uuid::new_v4(), Uuid::new_v4(), "R".into(),
        14.5995, 120.9842, true, false, None, false, false,
    );
    // As a delivery opened through the service is.
    pod.service_code = Some("balikbayan".into());
    PgPodRepository::new(pool.clone()).save(&pod).await.expect("seed");
    pod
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
    let mut pod = ProofOfDelivery::new(
        tenant, shipment, Uuid::new_v4(), Uuid::new_v4(), "R".into(),
        14.5995, 120.9842, true, false, None, false, false,
    );
    pod.service_code = Some("balikbayan".into());
    PgPodRepository::new(pool.clone()).save(&pod).await.expect("seed");
    // Whatever earlier runs left behind, so it cannot fill the batch.
    while relay_once(&pool, &broker).await.expect("drain") > 0 {}

    submit_pickup(&pool, &pop).await.expect("pickup");
    submit_pod(&pool, &pod).await.expect("delivery");

    broker.set_down(true);
    assert_eq!(relay_once(&pool, &broker).await.expect("pass"), 0);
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

/// Puts a row in the outbox as a submit would.
async fn queue(pool: &PgPool, tenant: Uuid, body: &str) {
    sqlx::query(
        "INSERT INTO pod.event_outbox (event_id, tenant_id, topic, payload) VALUES ($1, $2, 't', $3)",
    )
    .bind(Uuid::new_v4())
    .bind(tenant)
    .bind(serde_json::json!({ "body": body }).to_string())
    .execute(pool)
    .await
    .expect("queue");
}

fn bodies(broker: &Broker, tenant: Uuid) -> Vec<String> {
    broker.received(tenant).iter().map(|(_, e)| e["body"].as_str().expect("body").to_owned()).collect()
}

async fn drain(pool: &PgPool) {
    let healthy = Broker::default();
    while relay_once(pool, &healthy).await.expect("drain") > 0 {}
}

async fn count(pool: &PgPool, tenant: Uuid, condition: &str) -> i64 {
    sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM pod.event_outbox WHERE tenant_id = $1 AND {condition}"
    ))
    .bind(tenant)
    .fetch_one(pool)
    .await
    .expect("count")
}

#[tokio::test]
async fn a_message_the_broker_will_never_take_is_parked_and_holds_nobody_up() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    drain(&pool).await;
    let broker = Broker::default();
    let (tenant, other) = (Uuid::new_v4(), Uuid::new_v4());
    queue(&pool, tenant, "too-big").await;
    queue(&pool, tenant, "next").await;
    queue(&pool, other, "theirs").await;

    assert_eq!(relay_once(&pool, &broker).await.expect("pass"), 2);

    assert_eq!(bodies(&broker, tenant), ["next"]);
    assert_eq!(bodies(&broker, other), ["theirs"]);
    assert_eq!(count(&pool, tenant, "parked_at IS NOT NULL AND last_error IS NOT NULL").await, 1);

    // The documented way to send it again.
    sqlx::query("UPDATE pod.event_outbox SET parked_at = NULL, payload = '{\"body\":\"fixed\"}' \
                  WHERE tenant_id = $1 AND parked_at IS NOT NULL")
        .bind(tenant).execute(&pool).await.expect("unpark");
    assert_eq!(relay_once(&pool, &broker).await.expect("pass"), 1);
    assert_eq!(bodies(&broker, tenant), ["next", "fixed"]);
}

#[tokio::test]
async fn one_tenants_passing_failure_does_not_hold_up_another() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    drain(&pool).await;
    let broker = Broker::default();
    let (stuck, other) = (Uuid::new_v4(), Uuid::new_v4());
    *broker.stuck.lock().expect("lock") = Some(stuck);
    queue(&pool, stuck, "a").await;
    queue(&pool, stuck, "b").await;
    queue(&pool, other, "theirs").await;

    assert_eq!(relay_once(&pool, &broker).await.expect("pass"), 1);
    assert_eq!(bodies(&broker, other), ["theirs"]);
    assert_eq!(*broker.tries.lock().expect("lock"), 2, "b must not be tried behind a");

    *broker.stuck.lock().expect("lock") = None;
    assert_eq!(relay_once(&pool, &broker).await.expect("pass"), 2);
    assert_eq!(bodies(&broker, stuck), ["a", "b"]);
}

/// More stuck rows than one pass reads must not hide everybody else's.
#[tokio::test]
async fn a_long_stuck_queue_does_not_starve_another_tenant() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    drain(&pool).await;
    let broker = Broker::default();
    let (stuck, other) = (Uuid::new_v4(), Uuid::new_v4());
    *broker.stuck.lock().expect("lock") = Some(stuck);
    for _ in 0..120 {
        queue(&pool, stuck, "a").await;
    }
    queue(&pool, other, "theirs").await;

    relay_once(&pool, &broker).await.expect("first pass");
    relay_once(&pool, &broker).await.expect("second pass");

    assert_eq!(bodies(&broker, other), ["theirs"]);
    drain(&pool).await;
}

#[tokio::test]
async fn an_outage_parks_nothing_and_everything_goes_out_later_in_order() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    drain(&pool).await;
    let broker = Broker::default();
    let tenants: Vec<Uuid> = (0..10).map(|_| Uuid::new_v4()).collect();
    for t in &tenants {
        queue(&pool, *t, "1").await;
        queue(&pool, *t, "2").await;
    }

    broker.set_down(true);
    for _ in 0..20 {
        assert_eq!(relay_once(&pool, &broker).await.expect("pass"), 0);
    }
    let tries = *broker.tries.lock().expect("lock");
    assert!(tries <= 60, "a pass must give up early, tried {tries}");
    for t in &tenants {
        assert_eq!(count(&pool, *t, "parked_at IS NULL AND published_at IS NULL").await, 2);
    }

    broker.set_down(false);
    while relay_once(&pool, &broker).await.expect("pass") > 0 {}
    for t in &tenants {
        assert_eq!(bodies(&broker, *t), ["1", "2"]);
    }
}

#[tokio::test]
async fn text_no_app_would_send_is_refused_before_anything_is_saved() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    let tenant = Uuid::new_v4();
    let long = "x".repeat(2_000);

    for field in ["customer_email", "customer_phone"] {
        let pod = saved_pod(&pool, tenant, Uuid::new_v4()).await;
        let mut body = serde_json::json!({ "pod_id": pod.id });
        body[field] = long.clone().into();
        let cmd: SubmitPodCommand = serde_json::from_value(body).expect("command");
        let outcome = service(&pool)
            .submit(&DriverId::from_uuid(pod.driver_id), &TenantId::from_uuid(tenant), cmd)
            .await;
        assert!(matches!(outcome, Err(AppError::Validation(_))), "{field}: {outcome:?}");
    }

    let mut pod = ProofOfDelivery::new(
        tenant, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), long.clone(),
        14.5995, 120.9842, true, false, None, false, false,
    );
    PgPodRepository::new(pool.clone()).save(&pod).await.expect("seed");
    let outcome = submit_pod(&pool, &pod).await;
    assert!(matches!(outcome, Err(AppError::Validation(_))), "recipient_name: {outcome:?}");
    pod = PgPodRepository::new(pool.clone()).find_by_id(tenant, pod.id).await.expect("read").expect("pod");
    assert_eq!(pod.status, PodStatus::Draft);

    for field in ["photo_s3_key", "scanned_barcode"] {
        let pop = saved_pickup(&pool, tenant, Uuid::new_v4()).await;
        let mut body = serde_json::json!({ "pop_id": pop.id, "scanned_barcode": "CM-1" });
        body[field] = long.clone().into();
        let cmd: SubmitPickupCommand = serde_json::from_value(body).expect("command");
        let outcome = service(&pool)
            .submit_pickup(&DriverId::from_uuid(pop.driver_id), &TenantId::from_uuid(tenant), cmd, "PH1".into())
            .await;
        assert!(matches!(outcome, Err(AppError::Validation(_))), "{field}: {outcome:?}");
        assert_eq!(status_of(&pool, &pop).await, PopStatus::Draft);
    }

    // A photo of another pickup, or of another tenant.
    let pop = saved_pickup(&pool, tenant, Uuid::new_v4()).await;
    let cmd: SubmitPickupCommand = serde_json::from_value(serde_json::json!({
        "pop_id": pop.id, "scanned_barcode": "CM-1",
        "photo_s3_key": format!("pop/{}/{}/{}/a.jpg", Uuid::new_v4(), pop.shipment_id, pop.id),
    })).expect("command");
    let outcome = service(&pool)
        .submit_pickup(&DriverId::from_uuid(pop.driver_id), &TenantId::from_uuid(tenant), cmd, "PH1".into())
        .await;
    assert!(matches!(outcome, Err(AppError::Validation(_))), "{outcome:?}");

    assert_eq!(queued(&pool, tenant).await, 0);
}

#[test]
fn an_oversized_event_is_never_built() {
    let id = Uuid::new_v4();
    let data = serde_json::json!({ "note": "x".repeat(100_000) });
    assert!(OutboxEvent::new(id, "t", "e", id, data).is_err());
    assert!(OutboxEvent::new(id, "t", "e", id, serde_json::json!({})).is_ok());
}

#[tokio::test]
async fn a_draft_saved_late_cannot_change_a_submitted_proof() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    let tenant = Uuid::new_v4();

    let pod = saved_pod(&pool, tenant, Uuid::new_v4()).await;
    submit_pod(&pool, &pod).await.expect("submitted");
    let pods = PgPodRepository::new(pool.clone());
    pods.save(&pod).await.expect_err("a stale draft");
    let stored = pods.find_by_id(tenant, pod.id).await.expect("read").expect("pod");
    assert_eq!((stored.status, stored.cod_collected_cents), (PodStatus::Submitted, Some(5_000)));

    let pop = saved_pickup(&pool, tenant, Uuid::new_v4()).await;
    submit_pickup(&pool, &pop).await.expect("submitted");
    PgPickupRepository::new(pool.clone()).save(&pop).await.expect_err("a stale draft");
    assert_eq!(status_of(&pool, &pop).await, PopStatus::Submitted);
}

/// Two drivers' drafts raced for one shipment: the second to submit is told so.
#[tokio::test]
async fn a_second_proof_for_a_submitted_shipment_is_a_conflict_not_a_500() {
    let Some(pool) = pool().await else { return };
    let _turn = TABLE.lock().await;
    let (tenant, shipment) = (Uuid::new_v4(), Uuid::new_v4());
    let first = saved_pickup(&pool, tenant, shipment).await;
    let second = saved_pickup(&pool, tenant, shipment).await;
    submit_pickup(&pool, &first).await.expect("first");

    let cmd: SubmitPickupCommand =
        serde_json::from_value(serde_json::json!({ "pop_id": second.id, "scanned_barcode": "CM-1" }))
            .expect("command");
    let outcome = service(&pool)
        .submit_pickup(&DriverId::from_uuid(second.driver_id), &TenantId::from_uuid(tenant), cmd, "PH1".into())
        .await;

    assert!(matches!(outcome, Err(AppError::Conflict(_))), "{outcome:?}");
    assert_eq!(status_of(&pool, &second).await, PopStatus::Draft);
    assert_eq!(queued(&pool, tenant).await, 1);
}
