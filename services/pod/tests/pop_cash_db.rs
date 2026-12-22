//! Cash reported on a proof-of-pickup submission.
//!
//! Needs Postgres with the pod migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_pod::application::commands::SubmitPickupCommand;
use logisticos_pod::application::services::PodService;
use logisticos_pod::domain::entities::{PopStatus, ProofOfPickup};
use logisticos_pod::domain::repositories::PickupRepository;
use logisticos_pod::domain::value_objects::delivery_pin::DeliveryPinPolicy;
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

/// Save a draft of the given service, submit it, and return the outcome with
/// the stored row.
async fn submit(pool: &PgPool, service_code: &str, extra: serde_json::Value)
    -> (Result<Uuid, AppError>, ProofOfPickup) {
    let (tenant, driver) = (Uuid::new_v4(), Uuid::new_v4());
    let pop = ProofOfPickup::new(
        tenant, Uuid::new_v4(), Uuid::new_v4(), driver,
        14.5995, 120.9842, true, false, None, service_code.into(), Some(9_000_000), None,
    );
    let repo = PgPickupRepository::new(pool.clone());
    repo.save(&pop).await.expect("seed");
    let svc = PodService::new(
        Arc::new(PgPodRepository::new(pool.clone())),
        Arc::new(PgOtpRepository::new(pool.clone())),
        Arc::new(PgPickupRepository::new(pool.clone())),
        Arc::new(PgTelemetryRepository::new(pool.clone())),
        Arc::new(NoStorage),
        Arc::new(NoStorage),
        Arc::new(NoOpSmsAdapter),
        Arc::new(KafkaProducer::new("localhost:9092").expect("producer")),
        None,
        DeliveryPinPolicy::default(),
    );
    let mut body = serde_json::json!({ "pop_id": pop.id, "scanned_barcode": "CM-1" });
    for (k, v) in extra.as_object().expect("object") {
        body[k] = v.clone();
    }
    let cmd: SubmitPickupCommand = serde_json::from_value(body).expect("command");
    let outcome = svc
        .submit_pickup(&DriverId::from_uuid(driver), &TenantId::from_uuid(tenant), cmd, "PH1".into())
        .await;
    let stored = repo.find_by_id(tenant, pop.id).await.expect("read").expect("pop");
    (outcome, stored)
}

fn refused(outcome: &Result<Uuid, AppError>, stored: &ProofOfPickup) {
    assert!(matches!(outcome, Err(AppError::Validation(_))), "{outcome:?}");
    assert_eq!(stored.status, PopStatus::Draft);
    assert_eq!(stored.cash_collected_cents, None);
}

#[tokio::test]
async fn a_balikbayan_submission_stores_the_cash_collected() {
    let Some(pool) = pool().await else { return };
    for cents in [0, 250_000, 10_000_000] {
        let (outcome, stored) =
            submit(&pool, "balikbayan", serde_json::json!({ "cash_collected_cents": cents })).await;
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(stored.cash_collected_cents, Some(cents));
    }
}

#[tokio::test]
async fn an_absent_amount_stays_absent() {
    let Some(pool) = pool().await else { return };
    let (outcome, stored) = submit(&pool, "balikbayan", serde_json::json!({})).await;
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(stored.cash_collected_cents, None);
}

#[tokio::test]
async fn cash_is_refused_for_other_services() {
    let Some(pool) = pool().await else { return };
    for cents in [0, 100] {
        let (outcome, stored) =
            submit(&pool, "standard", serde_json::json!({ "cash_collected_cents": cents })).await;
        refused(&outcome, &stored);
    }
}

#[tokio::test]
async fn a_negative_or_oversized_amount_is_refused() {
    let Some(pool) = pool().await else { return };
    for cents in [-1, 10_000_001] {
        let (outcome, stored) =
            submit(&pool, "balikbayan", serde_json::json!({ "cash_collected_cents": cents })).await;
        refused(&outcome, &stored);
    }
}
