//! The job a courier holds, read back from the database so an app that was
//! closed, or lost the claim answer, can open it again.
//!
//! Requires a running Postgres. Skipped locally when DATABASE_URL is unset;
//! fatal in CI.

use std::sync::Arc;

use sqlx::postgres::{PgPool, PgPoolOptions};
use uuid::Uuid;

use logisticos_field_ops::application::services::dispatch_service::{
    CompliancePolicy, DispatchService, PayBounds,
};
use logisticos_field_ops::domain::entities::{Courier, CourierAssignment, ProductKey};
use logisticos_field_ops::domain::repositories::CourierRepository;
use logisticos_field_ops::infrastructure::db::{
    AssignmentRepository, PgAssignmentRepository, PgCourierLedgerRepository, PgCourierRepository,
    PgExceptionRepository, PgLocationRepository,
};
use logisticos_field_ops::infrastructure::messaging::NoopCourierEvents;

async fn pool() -> Option<PgPool> {
    let url = match std::env::var("DATABASE_URL") {
        Ok(url) => url,
        Err(_) => {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            return None;
        }
    };
    let pool = PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO field_ops, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(&url)
        .await
        .expect("connect");
    logisticos_common::migrations::run(&pool, "field_ops", &sqlx::migrate!("./migrations"))
        .await
        .expect("migrate");
    Some(pool)
}

fn service(pool: &PgPool) -> DispatchService {
    DispatchService::new(
        Arc::new(PgCourierRepository::new(pool.clone(), false)),
        Arc::new(PgAssignmentRepository::new(pool.clone())),
        Arc::new(PgLocationRepository::new(pool.clone())),
        Arc::new(PgCourierLedgerRepository::new(pool.clone())),
        Arc::new(NoopCourierEvents),
        Arc::new(PgExceptionRepository::new(pool.clone())),
        PayBounds::default(),
        CompliancePolicy::default(),
    )
}

async fn courier(pool: &PgPool, tenant: Uuid) -> Courier {
    let mut c = Courier::new(tenant, Uuid::new_v4(), "Held".into(), "Job".into(), "+639170000003".into());
    c.set_active(true, Uuid::new_v4(), chrono::Utc::now());
    PgCourierRepository::new(pool.clone(), false).save(&c).await.expect("save courier");
    c
}

async fn claimed_job(pool: &PgPool, c: &Courier) -> CourierAssignment {
    let repo = PgAssignmentRepository::new(pool.clone());
    let a = CourierAssignment::offer(c.tenant_id, c.id, ProductKey::new("omnideliv"), Uuid::new_v4());
    repo.save(&a).await.expect("save offer");
    repo.try_claim(c.tenant_id, a.id).await.expect("claim");
    a
}

async fn held(pool: &PgPool, tenant: Uuid, user: Uuid) -> Option<Uuid> {
    service(pool).claimed_for_user(tenant, user).await.expect("claimed").map(|a| a.id)
}

#[tokio::test]
async fn a_courier_reads_their_own_claimed_job_and_nobody_elses() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let (mine, other) = (courier(&pool, tenant).await, courier(&pool, tenant).await);
    let job = claimed_job(&pool, &mine).await;

    assert_eq!(held(&pool, tenant, mine.user_id).await, Some(job.id));
    assert_eq!(held(&pool, tenant, other.user_id).await, None, "another courier's job");
    assert_eq!(held(&pool, Uuid::new_v4(), mine.user_id).await, None, "another tenant");
    assert_eq!(held(&pool, tenant, Uuid::new_v4()).await, None, "not a courier");
}

/// They may be holding the goods and the cash, so unlike offers this is still
/// answered.
#[tokio::test]
async fn a_switched_off_courier_still_reads_the_job_they_hold() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let mut c = courier(&pool, tenant).await;
    let job = claimed_job(&pool, &c).await;
    c.set_active(false, Uuid::new_v4(), chrono::Utc::now());
    PgCourierRepository::new(pool.clone(), false).save(&c).await.expect("switch off");

    assert_eq!(held(&pool, tenant, c.user_id).await, Some(job.id));
}

#[tokio::test]
async fn an_offer_or_a_finished_job_is_not_a_held_one() {
    let Some(pool) = pool().await else { return };
    let tenant = Uuid::new_v4();
    let c = courier(&pool, tenant).await;
    let repo = PgAssignmentRepository::new(pool.clone());
    let offer = CourierAssignment::offer(tenant, c.id, ProductKey::new("omnideliv"), Uuid::new_v4());
    repo.save(&offer).await.expect("save offer");
    assert_eq!(held(&pool, tenant, c.user_id).await, None, "only offered");

    let job = claimed_job(&pool, &c).await;
    repo.complete_claimed(tenant, job.id, chrono::Utc::now()).await.expect("complete");
    assert_eq!(held(&pool, tenant, c.user_id).await, None, "completed");
}
