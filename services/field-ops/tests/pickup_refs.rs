//! Declared and collected pickups against a real database.
//!
//! Requires a running Postgres. Skipped locally when DATABASE_URL is unset;
//! fatal in CI.

use sqlx::postgres::{PgPool, PgPoolOptions};
use uuid::Uuid;

use logisticos_field_ops::domain::entities::{
    AssignmentStatus, Courier, CourierAssignment, ProductKey,
};
use logisticos_field_ops::domain::repositories::CourierRepository;
use logisticos_field_ops::infrastructure::db::{
    AssignmentRepository, PgAssignmentRepository, PgCourierRepository,
};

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

/// A courier with one assignment declaring two pickups, claimed if asked.
async fn job(pool: &PgPool, claim: bool) -> (PgAssignmentRepository, CourierAssignment, [Uuid; 2]) {
    let tenant = Uuid::new_v4();
    let couriers = PgCourierRepository::new(pool.clone(), false);
    let mut courier = Courier::new(
        tenant, Uuid::new_v4(), "Pick".into(), "Up".into(), "+639170000002".into(),
    );
    courier.set_active(true, Uuid::new_v4(), chrono::Utc::now());
    couriers.save(&courier).await.expect("save courier");

    let refs = [Uuid::new_v4(), Uuid::new_v4()];
    let repo = PgAssignmentRepository::new(pool.clone());
    let a = CourierAssignment::offer(tenant, courier.id, ProductKey::new("omnideliv"), Uuid::new_v4())
        .with_pickups(refs.to_vec());
    repo.save(&a).await.expect("save offer");
    if claim {
        repo.try_claim(tenant, a.id).await.expect("claim");
    }
    (repo, a, refs)
}

async fn stored(repo: &PgAssignmentRepository, a: &CourierAssignment) -> CourierAssignment {
    repo.find_by_id(a.tenant_id, a.id).await.expect("find").expect("assignment")
}

#[tokio::test]
async fn declared_and_collected_refs_round_trip_and_a_repeat_adds_nothing() {
    let Some(pool) = pool().await else { return };
    let (repo, a, [first, _]) = job(&pool, true).await;

    assert_eq!(stored(&repo, &a).await.pickup_refs, a.pickup_refs);
    assert!(stored(&repo, &a).await.collected_refs.is_empty());

    assert!(repo.record_collected(a.tenant_id, a.id, first).await.expect("record"));
    assert!(repo.record_collected(a.tenant_id, a.id, first).await.expect("repeat"));

    assert_eq!(stored(&repo, &a).await.collected_refs, vec![first]);
}

#[tokio::test]
async fn saving_the_assignment_again_keeps_what_was_collected() {
    let Some(pool) = pool().await else { return };
    let (repo, a, [first, _]) = job(&pool, true).await;
    let mut stale = stored(&repo, &a).await;
    assert!(repo.record_collected(a.tenant_id, a.id, first).await.expect("record"));

    // A copy read before the collection, with nothing declared either.
    stale.pickup_refs.clear();
    stale.complete();
    repo.save(&stale).await.expect("save");

    let after = stored(&repo, &a).await;
    assert_eq!(after.collected_refs, vec![first]);
    assert_eq!(after.pickup_refs, a.pickup_refs);
}

#[tokio::test]
async fn two_collections_at_once_are_both_kept() {
    let Some(pool) = pool().await else { return };
    for _ in 0..10 {
        let (repo, a, [first, second]) = job(&pool, true).await;

        let (x, y) = tokio::join!(
            repo.record_collected(a.tenant_id, a.id, first),
            repo.record_collected(a.tenant_id, a.id, second),
        );
        assert!(x.expect("first") && y.expect("second"));

        let mut got = stored(&repo, &a).await.collected_refs;
        got.sort();
        let mut want = vec![first, second];
        want.sort();
        assert_eq!(got, want);
    }
}

#[tokio::test]
async fn an_unclaimed_or_foreign_assignment_is_left_alone() {
    let Some(pool) = pool().await else { return };

    let (repo, offered, [first, _]) = job(&pool, false).await;
    assert!(!repo.record_collected(offered.tenant_id, offered.id, first).await.expect("offered"));
    assert!(stored(&repo, &offered).await.collected_refs.is_empty());

    let (repo, claimed, [first, _]) = job(&pool, true).await;
    assert!(!repo.record_collected(Uuid::new_v4(), claimed.id, first).await.expect("foreign"));
    assert!(stored(&repo, &claimed).await.collected_refs.is_empty());
}

#[tokio::test]
async fn a_ref_that_was_not_declared_is_not_stored() {
    let Some(pool) = pool().await else { return };
    let (repo, a, _) = job(&pool, true).await;

    assert!(!repo.record_collected(a.tenant_id, a.id, Uuid::new_v4()).await.expect("record"));
    assert!(stored(&repo, &a).await.collected_refs.is_empty());
}

#[tokio::test]
async fn only_a_claimed_assignment_of_the_tenant_is_completed() {
    let Some(pool) = pool().await else { return };
    let now = chrono::Utc::now();

    let (repo, a, _) = job(&pool, true).await;
    assert!(!repo.complete_claimed(Uuid::new_v4(), a.id, now).await.expect("foreign"));
    assert_eq!(stored(&repo, &a).await.status, AssignmentStatus::Claimed);
    assert!(repo.complete_claimed(a.tenant_id, a.id, now).await.expect("claimed"));
    let done = stored(&repo, &a).await;
    assert_eq!(done.status, AssignmentStatus::Completed);
    assert!(done.completed_at.is_some());
    assert!(!repo.complete_claimed(a.tenant_id, a.id, chrono::Utc::now()).await.expect("again"));
    assert_eq!(stored(&repo, &a).await.completed_at, done.completed_at);

    let (repo, a, _) = job(&pool, true).await;
    let mut failed = stored(&repo, &a).await;
    failed.status = AssignmentStatus::Failed;
    repo.save(&failed).await.expect("fail");
    assert!(!repo.complete_claimed(a.tenant_id, a.id, now).await.expect("failed"));
    let after = stored(&repo, &a).await;
    assert_eq!(after.status, AssignmentStatus::Failed);
    assert!(after.completed_at.is_none());
}

/// The product ended the job: the courier holding it is freed, unless goods are
/// already in the bag or their own report is waiting for ops.
#[tokio::test]
async fn an_ended_job_releases_only_a_claim_with_nothing_collected() {
    let Some(pool) = pool().await else { return };
    let omnideliv = ProductKey::new("omnideliv");

    let (repo, a, _) = job(&pool, true).await;
    for (tenant, product, external_ref) in [
        (Uuid::new_v4(), omnideliv.clone(), a.external_ref),
        (a.tenant_id, ProductKey::new("logistics"), a.external_ref),
        (a.tenant_id, omnideliv.clone(), Uuid::new_v4()),
    ] {
        assert_eq!(repo.release_uncollected_claims(tenant, &product, external_ref).await.unwrap(), 0);
    }
    assert_eq!(repo.release_uncollected_claims(a.tenant_id, &omnideliv, a.external_ref).await.unwrap(), 1);
    assert_eq!(stored(&repo, &a).await.status, AssignmentStatus::Released);
    assert_eq!(repo.release_uncollected_claims(a.tenant_id, &omnideliv, a.external_ref).await.unwrap(), 0);

    let (repo, carrying, [first, _]) = job(&pool, true).await;
    repo.record_collected(carrying.tenant_id, carrying.id, first).await.expect("record");
    assert_eq!(repo.release_uncollected_claims(carrying.tenant_id, &omnideliv, carrying.external_ref)
        .await.unwrap(), 0);
    assert_eq!(stored(&repo, &carrying).await.status, AssignmentStatus::Claimed);

    let (repo, reported, _) = job(&pool, true).await;
    sqlx::query(
        "INSERT INTO field_ops.assignment_exceptions
             (id, tenant_id, assignment_id, courier_id, reason, client_ref)
         VALUES ($1, $2, $3, $4, 'other', $5)",
    )
    .bind(Uuid::new_v4()).bind(reported.tenant_id).bind(reported.id)
    .bind(reported.courier_id).bind(Uuid::new_v4())
    .execute(&pool).await.expect("exception");
    assert_eq!(repo.release_uncollected_claims(reported.tenant_id, &omnideliv, reported.external_ref)
        .await.unwrap(), 0);
}
