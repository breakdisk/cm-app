//! Only the driver who holds a job may open its proof of pickup or delivery,
//! or read what is due at pickup.
//!
//! Needs Postgres with the pod migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_errors::AppError;
use logisticos_pod::application::commands::{InitiatePickupCommand, InitiatePodCommand};
use logisticos_pod::application::services::PodService;
use logisticos_pod::domain::repositories::{
    JobHolderSource, JobLeg, ShipmentBillingContext, ShipmentBillingContextSource,
};
use logisticos_pod::domain::value_objects::delivery_pin::DeliveryPinPolicy;
use logisticos_pod::domain::value_objects::JobHolderCheck;
use logisticos_pod::infrastructure::db::{
    PgOtpRepository, PgPickupRepository, PgPodRepository, PgTelemetryRepository,
};
use logisticos_pod::infrastructure::external::sms::NoOpSmsAdapter;
use logisticos_pod::infrastructure::external::storage::{PresignedUpload, StorageAdapter};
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

struct Booked;

#[async_trait]
impl ShipmentBillingContextSource for Booked {
    async fn fetch(&self, _tenant_id: Uuid, _shipment_id: Uuid) -> anyhow::Result<ShipmentBillingContext> {
        Ok(ShipmentBillingContext {
            service_code: "standard".into(),
            declared_value_cents: None,
            customer_phone: None,
            merchant_id: None,
            due: None,
        })
    }
}

type Asked = (Uuid, Uuid, Uuid, JobLeg, Option<Uuid>);

/// driver-ops stand-in. `answer: None` is an outage.
struct Holder {
    answer: Option<bool>,
    asked: Mutex<Vec<Asked>>,
}

fn holder(answer: Option<bool>) -> Arc<Holder> {
    Arc::new(Holder { answer, asked: Mutex::default() })
}

#[async_trait]
impl JobHolderSource for Holder {
    async fn holds(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        driver_id: Uuid,
        leg: JobLeg,
        task_id: Option<Uuid>,
    ) -> anyhow::Result<bool> {
        self.asked.lock().expect("lock").push((tenant_id, shipment_id, driver_id, leg, task_id));
        self.answer.ok_or_else(|| anyhow::anyhow!("driver-ops unreachable"))
    }
}

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set; these tests must not be skipped here."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

fn service(pool: &PgPool, source: Option<Arc<Holder>>, check: JobHolderCheck) -> PodService {
    PodService::new(
        Arc::new(PgPodRepository::new(pool.clone())),
        Arc::new(PgOtpRepository::new(pool.clone())),
        Arc::new(PgPickupRepository::new(pool.clone())),
        Arc::new(PgTelemetryRepository::new(pool.clone())),
        Arc::new(NoStorage),
        Arc::new(NoStorage),
        Arc::new(NoOpSmsAdapter),
        Some(Arc::new(Booked)),
        DeliveryPinPolicy::default(),
    )
    .checking_job_holder(source.map(|s| s as Arc<dyn JobHolderSource>), check)
}

#[derive(Clone, Copy)]
struct Job {
    tenant: Uuid,
    driver: Uuid,
    shipment: Uuid,
    task: Uuid,
}

fn job() -> Job {
    let [tenant, driver, shipment, task] = [(); 4].map(|()| Uuid::new_v4());
    Job { tenant, driver, shipment, task }
}

fn pod_cmd(job: Job) -> InitiatePodCommand {
    serde_json::from_value(serde_json::json!({
        "shipment_id": job.shipment, "task_id": job.task, "recipient_name": "R",
        "capture_lat": 14.5995, "capture_lng": 120.9842,
    }))
    .expect("command")
}

fn pop_cmd(job: Job) -> InitiatePickupCommand {
    serde_json::from_value(serde_json::json!({
        "shipment_id": job.shipment, "task_id": job.task,
        "capture_lat": 14.5995, "capture_lng": 120.9842,
        "pickup_lat": 14.5995, "pickup_lng": 120.9842,
    }))
    .expect("command")
}

async fn open_pod(svc: &PodService, job: Job) -> Result<Uuid, AppError> {
    svc.initiate(&DriverId::from_uuid(job.driver), &TenantId::from_uuid(job.tenant), pod_cmd(job), 14.5995, 120.9842)
        .await
        .map(|p| p.id)
}

async fn open_pop(svc: &PodService, job: Job) -> Result<Uuid, AppError> {
    svc.initiate_pickup(&DriverId::from_uuid(job.driver), &TenantId::from_uuid(job.tenant), pop_cmd(job))
        .await
        .map(|p| p.id)
}

async fn read_due(svc: &PodService, job: Job) -> Result<(), AppError> {
    svc.pickup_payment(&DriverId::from_uuid(job.driver), &TenantId::from_uuid(job.tenant), job.shipment)
        .await
        .map(|_| ())
}

async fn rows(pool: &PgPool, job: Job) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM pod.proofs WHERE shipment_id = $1)
              + (SELECT count(*) FROM pod.proofs_of_pickup WHERE shipment_id = $1)",
    )
    .bind(job.shipment)
    .fetch_one(pool)
    .await
    .expect("count")
}

fn not_yours<T: std::fmt::Debug>(outcome: Result<T, AppError>) {
    match outcome {
        Err(AppError::BusinessRule(m)) => assert_eq!(m, "This job is not assigned to you"),
        other => panic!("expected a refusal: {other:?}"),
    }
}

fn unavailable<T: std::fmt::Debug>(outcome: Result<T, AppError>) {
    assert!(matches!(outcome, Err(AppError::ServiceUnavailable(_))), "{outcome:?}");
}

#[tokio::test]
async fn a_driver_who_does_not_hold_the_job_is_refused_and_nothing_is_written() {
    let Some(pool) = pool().await else { return };
    let source = holder(Some(false));
    let svc = service(&pool, Some(Arc::clone(&source)), JobHolderCheck::Enforce);
    let j = job();
    not_yours(open_pod(&svc, j).await);
    not_yours(open_pop(&svc, j).await);
    not_yours(read_due(&svc, j).await);
    assert_eq!(rows(&pool, j).await, 0);
    assert_eq!(
        *source.asked.lock().expect("lock"),
        vec![
            (j.tenant, j.shipment, j.driver, JobLeg::Delivery, Some(j.task)),
            (j.tenant, j.shipment, j.driver, JobLeg::Pickup, Some(j.task)),
            (j.tenant, j.shipment, j.driver, JobLeg::Pickup, None),
        ]
    );
}

#[tokio::test]
async fn without_an_answer_nothing_is_opened() {
    let Some(pool) = pool().await else { return };
    for source in [Some(holder(None)), None] {
        let svc = service(&pool, source, JobHolderCheck::Enforce);
        let j = job();
        unavailable(open_pod(&svc, j).await);
        unavailable(open_pop(&svc, j).await);
        unavailable(read_due(&svc, j).await);
        assert_eq!(rows(&pool, j).await, 0);
    }
}

#[tokio::test]
async fn the_holder_opens_both_proofs() {
    let Some(pool) = pool().await else { return };
    let svc = service(&pool, Some(holder(Some(true))), JobHolderCheck::Enforce);
    let j = job();
    open_pod(&svc, j).await.expect("delivery");
    open_pop(&svc, j).await.expect("pickup");
    read_due(&svc, j).await.expect("payment");
    assert_eq!(rows(&pool, j).await, 2);
}

#[tokio::test]
async fn a_drivers_own_draft_is_returned_without_asking_again() {
    let Some(pool) = pool().await else { return };
    let j = job();
    let first = service(&pool, Some(holder(Some(true))), JobHolderCheck::Enforce);
    let pod = open_pod(&first, j).await.expect("delivery");
    let pop = open_pop(&first, j).await.expect("pickup");

    let source = holder(None);
    let svc = service(&pool, Some(Arc::clone(&source)), JobHolderCheck::Enforce);
    assert_eq!(open_pod(&svc, j).await.expect("delivery again"), pod);
    assert_eq!(open_pop(&svc, j).await.expect("pickup again"), pop);
    assert!(source.asked.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn another_drivers_draft_is_not_named_to_a_driver_without_the_job() {
    let Some(pool) = pool().await else { return };
    let j = job();
    let first = service(&pool, Some(holder(Some(true))), JobHolderCheck::Enforce);
    open_pod(&first, j).await.expect("delivery");
    open_pop(&first, j).await.expect("pickup");

    let other = Job { driver: Uuid::new_v4(), ..j };
    let svc = service(&pool, Some(holder(Some(false))), JobHolderCheck::Enforce);
    not_yours(open_pod(&svc, other).await);
    not_yours(open_pop(&svc, other).await);
}

#[tokio::test]
async fn report_mode_lets_a_refusal_and_an_outage_through() {
    let Some(pool) = pool().await else { return };
    for source in [Some(holder(Some(false))), Some(holder(None)), None] {
        let svc = service(&pool, source, JobHolderCheck::Report);
        let j = job();
        open_pod(&svc, j).await.expect("delivery");
        open_pop(&svc, j).await.expect("pickup");
        read_due(&svc, j).await.expect("payment");
        assert_eq!(rows(&pool, j).await, 2);
    }
}
