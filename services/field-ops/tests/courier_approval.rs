//! Courier approval against a real database: the narrow writes, the migration
//! backfill and the supply query.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use sqlx::{postgres::PgPoolOptions, Executor, PgPool, Row};
use uuid::Uuid;

use logisticos_field_ops::domain::entities::{
    Courier, CourierAssignment, CourierLocation, CourierStatus, ProductKey,
};
use logisticos_field_ops::domain::repositories::CourierRepository;
use logisticos_field_ops::infrastructure::db::{
    AssignmentRepository, ClaimOutcome, LocationRepository, PgAssignmentRepository,
    PgCourierRepository, PgLocationRepository,
};

const APPROVAL_MIGRATION: &str = include_str!("../migrations/0013_courier_approval.sql");

fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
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

async fn pool(url: &str) -> PgPool {
    let pool = PgPoolOptions::new()
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO field_ops, public").execute(&mut *c).await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .expect("connect");
    logisticos_common::migrations::run(&pool, "field_ops", &sqlx::migrate!("./migrations"))
        .await
        .expect("migrate");
    pool
}

fn signup(tenant: Uuid) -> Courier {
    Courier::new(tenant, Uuid::new_v4(), "New".into(), "Signup".into(), "+639170000013".into())
}

async fn read(repo: &PgCourierRepository, tenant: Uuid, id: Uuid) -> Courier {
    repo.find_by_id(tenant, id).await.expect("read").expect("courier")
}

#[tokio::test]
async fn approval_is_stamped_once_and_only_in_the_callers_tenant() {
    let Some(url) = database_url() else { return };
    let repo = PgCourierRepository::new(pool(&url).await, false);
    let tenant = Uuid::new_v4();
    let c = signup(tenant);
    repo.save(&c).await.expect("save");
    let stored = read(&repo, tenant, c.id).await;
    assert!(stored.awaiting_approval());

    assert!(!repo.set_active(Uuid::new_v4(), c.id, true, Uuid::new_v4()).await.expect("foreign"));
    assert!(read(&repo, tenant, c.id).await.awaiting_approval());

    // Deactivating a signup is not an approval.
    assert!(repo.set_active(tenant, c.id, false, Uuid::new_v4()).await.expect("deactivate"));
    assert!(read(&repo, tenant, c.id).await.awaiting_approval());

    let ops = Uuid::new_v4();
    assert!(repo.set_active(tenant, c.id, true, ops).await.expect("approve"));
    let approved = read(&repo, tenant, c.id).await;
    assert!(approved.is_active);
    assert!(approved.approved_at.is_some());
    assert_eq!(approved.approved_by, Some(ops));

    repo.set_active(tenant, c.id, false, Uuid::new_v4()).await.expect("suspend");
    repo.set_active(tenant, c.id, true, Uuid::new_v4()).await.expect("reinstate");
    let again = read(&repo, tenant, c.id).await;
    assert_eq!((again.approved_at, again.approved_by), (approved.approved_at, Some(ops)));
}

/// A duty toggle or a whole-row save working from an earlier read must not undo
/// a suspension.
#[tokio::test]
async fn going_on_duty_after_a_suspension_leaves_the_courier_suspended() {
    let Some(url) = database_url() else { return };
    let repo = PgCourierRepository::new(pool(&url).await, false);
    let tenant = Uuid::new_v4();
    let c = signup(tenant);
    repo.save(&c).await.expect("save");
    repo.set_active(tenant, c.id, true, Uuid::new_v4()).await.expect("approve");
    let mut stale = read(&repo, tenant, c.id).await;
    repo.set_active(tenant, c.id, false, Uuid::new_v4()).await.expect("suspend");

    assert!(repo.set_status(tenant, c.id, CourierStatus::Available).await.expect("on duty"));
    assert!(!repo.set_status(Uuid::new_v4(), c.id, CourierStatus::Offline).await.expect("foreign"));
    let stored = read(&repo, tenant, c.id).await;
    assert!(!stored.is_active);
    assert_eq!(stored.status, CourierStatus::Available);

    stale.approved_at = None;
    stale.approved_by = None;
    repo.save(&stale).await.expect("stale save");
    let stored = read(&repo, tenant, c.id).await;
    assert!(!stored.is_active);
    assert!(stored.approved_at.is_some());
    assert!(stored.approved_by.is_some());
}

#[tokio::test]
async fn an_unapproved_courier_on_duty_is_not_found_by_the_proximity_search() {
    let Some(url) = database_url() else { return };
    let pool = pool(&url).await;
    let repo = PgCourierRepository::new(pool.clone(), false);
    let tenant = Uuid::new_v4();
    let c = signup(tenant);
    repo.save(&c).await.expect("save");
    repo.set_status(tenant, c.id, CourierStatus::Available).await.expect("on duty");
    PgLocationRepository::new(pool)
        .record(&CourierLocation::new(tenant, c.id, 14.5547, 121.0244, None))
        .await
        .expect("fix");

    let found = repo.find_available_near(tenant, 14.5547, 121.0244, 5.0, 5).await.expect("search");
    assert!(found.is_empty());

    repo.set_active(tenant, c.id, true, Uuid::new_v4()).await.expect("approve");
    let found = repo.find_available_near(tenant, 14.5547, 121.0244, 5.0, 5).await.expect("search");
    assert_eq!(found.len(), 1);
}

/// The claim itself refuses, so a suspension that lands after the service has
/// read the courier still holds.
#[tokio::test]
async fn a_suspended_courier_cannot_claim_an_offer_made_earlier() {
    let Some(url) = database_url() else { return };
    let pool = pool(&url).await;
    let repo = PgCourierRepository::new(pool.clone(), false);
    let assignments = PgAssignmentRepository::new(pool);
    let tenant = Uuid::new_v4();
    let c = signup(tenant);
    repo.save(&c).await.expect("save");
    repo.set_active(tenant, c.id, true, Uuid::new_v4()).await.expect("approve");
    let offer = CourierAssignment::offer(tenant, c.id, ProductKey::new("omnideliv"), Uuid::new_v4());
    assignments.save(&offer).await.expect("offer");

    repo.set_active(tenant, c.id, false, Uuid::new_v4()).await.expect("suspend");
    let outcome = assignments.try_claim(tenant, offer.id).await.expect("claim");
    assert_eq!(outcome, ClaimOutcome::Lost);

    repo.set_active(tenant, c.id, true, Uuid::new_v4()).await.expect("reinstate");
    let outcome = assignments.try_claim(tenant, offer.id).await.expect("claim");
    assert_eq!(outcome, ClaimOutcome::Won);
}

/// Replays the migration over a table that has no approval columns yet, inside a
/// transaction that is rolled back.
#[tokio::test]
async fn the_migration_keeps_existing_couriers_approved_and_reruns_harmlessly() {
    let Some(url) = database_url() else { return };
    let pool = pool(&url).await;
    let mut tx = pool.begin().await.expect("begin");

    tx.execute(
        "ALTER TABLE field_ops.couriers DROP COLUMN approved_at, DROP COLUMN approved_by;
         ALTER TABLE field_ops.couriers ALTER COLUMN is_active SET DEFAULT true;",
    )
    .await
    .expect("rewind");

    let insert = "INSERT INTO field_ops.couriers (id, tenant_id, user_id, first_name, last_name, phone, is_active)
                  VALUES ($1, $2, $1, 'Old', 'Row', '+63', $3)";
    let tenant = Uuid::new_v4();
    let (active, suspended) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, is_active) in [(active, true), (suspended, false)] {
        sqlx::query(insert).bind(id).bind(tenant).bind(is_active)
            .execute(&mut *tx).await.expect("existing row");
    }

    tx.execute(APPROVAL_MIGRATION).await.expect("migrate");

    let later = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO field_ops.couriers (id, tenant_id, user_id, first_name, last_name, phone)
         VALUES ($1, $2, $1, 'Later', 'Row', '+63')",
    )
    .bind(later).bind(tenant)
    .execute(&mut *tx).await.expect("later row");

    tx.execute(APPROVAL_MIGRATION).await.expect("rerun");

    for (id, is_active, approved) in
        [(active, true, true), (suspended, false, true), (later, false, false)]
    {
        let row = sqlx::query(
            "SELECT is_active, approved_at = created_at AS backfilled, approved_at IS NULL AS unapproved
               FROM field_ops.couriers WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .expect("read");
        assert_eq!(row.get::<bool, _>("is_active"), is_active);
        assert_eq!(row.get::<bool, _>("unapproved"), !approved);
        if approved {
            assert!(row.get::<bool, _>("backfilled"));
        }
    }

    tx.rollback().await.expect("rollback");
}
