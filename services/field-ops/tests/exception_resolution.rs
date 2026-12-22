//! The resolve SQL path against a real database: the exception stamp and the
//! assignment status change must commit together, and `failed` must release the
//! courier's single live claim.
//!
//! The unit tests prove the service's rules against a fake repository. What
//! only Postgres can prove is migration 0012 (the widened CHECKs and the new
//! column), the transaction, and `uq_courier_single_live_claim` ignoring a
//! `failed` row.

use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use logisticos_field_ops::domain::entities::{
    AssignmentException, AssignmentStatus, Courier, CourierAssignment, CourierEntryKind,
    CourierLedger, ExceptionReason, ExceptionResolution, ProductKey, ResolveOutcome,
};
use logisticos_field_ops::domain::repositories::CourierRepository;
use logisticos_field_ops::infrastructure::db::{
    AssignmentRepository, CourierLedgerRepository, ExceptionRepository, PgAssignmentRepository,
    PgCourierLedgerRepository, PgCourierRepository, PgExceptionRepository,
};

/// The database URL, or `None` when it is legitimate to skip. Fatal in CI,
/// where an absent DATABASE_URL means Postgres provisioning failed and a quiet
/// return would print a green pass for a test that never ran.
fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set — Postgres provisioning failed. \
                 These tests prove the resolve transaction; they must not be skipped here."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

struct Fx {
    pool: sqlx::PgPool,
    exceptions: PgExceptionRepository,
    assignments: PgAssignmentRepository,
    couriers: PgCourierRepository,
    tenant: Uuid,
    courier: Courier,
}

async fn fixture(url: &str) -> Fx {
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

    let tenant = Uuid::new_v4();
    let couriers = PgCourierRepository::new(pool.clone(), false);
    let mut courier = Courier::new(tenant, Uuid::new_v4(), "Res".into(), "Olve".into(), "+639170000012".into());
    courier.set_active(true, Uuid::new_v4(), chrono::Utc::now());
    couriers.save(&courier).await.expect("save courier");

    Fx {
        exceptions: PgExceptionRepository::new(pool.clone()),
        assignments: PgAssignmentRepository::new(pool.clone()),
        couriers,
        pool,
        tenant,
        courier,
    }
}

/// A claimed assignment with a declared attempt fee, and one open exception on it.
async fn claimed_with_exception(fx: &Fx, fee: i64) -> (CourierAssignment, AssignmentException) {
    let mut a = CourierAssignment::offer_with_earnings(
        fx.tenant, fx.courier.id, ProductKey::new("omnideliv"), Uuid::new_v4(), 3_500, 0, 0,
    )
    .with_attempt_fee(fee);
    a.claim();
    fx.assignments.save(&a).await.expect("save assignment");

    let e = AssignmentException::new(
        fx.tenant, a.id, fx.courier.id, ExceptionReason::CannotPay,
        None, None, None, Uuid::new_v4(), None,
    );
    assert!(fx.exceptions.record(&e).await.expect("record"));
    (a, e)
}

#[tokio::test]
async fn failed_stamps_the_exception_and_fails_the_assignment_together() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let (a, e) = claimed_with_exception(&fx, 1_750).await;
    let ops = Uuid::new_v4();

    let out = fx
        .exceptions
        .resolve(fx.tenant, e.id, ExceptionResolution::Failed, Some("customer gone"), ops)
        .await
        .expect("resolve");

    let ResolveOutcome::Resolved(r) = out else { panic!("expected Resolved, got {out:?}") };
    assert_eq!(r.attempt_fee_cents, 1_750, "the fee declared on the offer round-trips");
    assert_eq!(r.external_ref, a.external_ref);
    assert_eq!(r.reason, "cannot_pay");

    let stored = fx.assignments.find_by_id(fx.tenant, a.id).await.unwrap().unwrap();
    assert_eq!(stored.status, AssignmentStatus::Failed);
    assert_eq!(stored.attempt_fee_cents, 1_750);
    assert!(fx.exceptions.list_open(fx.tenant, 50).await.unwrap().is_empty());

    let (by, resolution, note): (Option<Uuid>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT resolved_by, resolution, resolution_note
           FROM field_ops.assignment_exceptions WHERE id = $1",
    )
    .bind(e.id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(by, Some(ops));
    assert_eq!(resolution.as_deref(), Some("failed"));
    assert_eq!(note.as_deref(), Some("customer gone"));
}

/// The migration's point: a failed assignment must not hold the courier. With
/// `status = 'claimed'` as the index predicate it cannot, so the courier can
/// claim the next job.
#[tokio::test]
async fn a_failed_assignment_frees_the_couriers_single_live_claim() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let (_, e) = claimed_with_exception(&fx, 0).await;

    fx.exceptions
        .resolve(fx.tenant, e.id, ExceptionResolution::Failed, None, Uuid::new_v4())
        .await
        .unwrap();

    let next = CourierAssignment::offer_with_earnings(
        fx.tenant, fx.courier.id, ProductKey::new("omnideliv"), Uuid::new_v4(), 3_500, 0, 0,
    );
    fx.assignments.save(&next).await.unwrap();
    let claim = fx.assignments.try_claim(fx.tenant, next.id).await.unwrap();
    assert_eq!(claim, logisticos_field_ops::infrastructure::db::ClaimOutcome::Won);
}

#[tokio::test]
async fn retry_leaves_the_assignment_claimed() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let (a, e) = claimed_with_exception(&fx, 1_750).await;

    let out = fx
        .exceptions
        .resolve(fx.tenant, e.id, ExceptionResolution::Retry, None, Uuid::new_v4())
        .await
        .unwrap();

    assert!(matches!(out, ResolveOutcome::Resolved(_)));
    let stored = fx.assignments.find_by_id(fx.tenant, a.id).await.unwrap().unwrap();
    assert_eq!(stored.status, AssignmentStatus::Claimed);
    assert!(fx.exceptions.list_open(fx.tenant, 50).await.unwrap().is_empty());
}

#[tokio::test]
async fn replay_conflict_and_unknown_id() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let (_, e) = claimed_with_exception(&fx, 0).await;
    let ops = Uuid::new_v4();

    fx.exceptions.resolve(fx.tenant, e.id, ExceptionResolution::Failed, None, ops).await.unwrap();

    let again = fx.exceptions
        .resolve(fx.tenant, e.id, ExceptionResolution::Failed, None, ops).await.unwrap();
    assert!(matches!(again, ResolveOutcome::Replayed(_)));

    let other = fx.exceptions
        .resolve(fx.tenant, e.id, ExceptionResolution::Retry, None, ops).await.unwrap();
    assert!(matches!(other, ResolveOutcome::Conflict { ref existing } if existing == "failed"));

    let missing = fx.exceptions
        .resolve(fx.tenant, Uuid::new_v4(), ExceptionResolution::Retry, None, ops).await.unwrap();
    assert!(matches!(missing, ResolveOutcome::NotFound));

    // Another tenant cannot see, let alone rule on, this exception.
    let foreign = fx.exceptions
        .resolve(Uuid::new_v4(), e.id, ExceptionResolution::Retry, None, ops).await.unwrap();
    assert!(matches!(foreign, ResolveOutcome::NotFound));
}

/// When `failed` is refused, the transaction must leave the exception open:
/// stamping it and refusing the assignment would strand it unresolvable.
#[tokio::test]
async fn failing_a_non_claimed_assignment_changes_nothing() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let (a, e) = claimed_with_exception(&fx, 1_750).await;
    let mut done = fx.assignments.find_by_id(fx.tenant, a.id).await.unwrap().unwrap();
    done.complete();
    fx.assignments.save(&done).await.unwrap();

    let out = fx.exceptions
        .resolve(fx.tenant, e.id, ExceptionResolution::Failed, None, Uuid::new_v4()).await.unwrap();

    assert!(matches!(out, ResolveOutcome::AssignmentNotClaimed));
    assert_eq!(fx.exceptions.list_open(fx.tenant, 50).await.unwrap().len(), 1);
    let stored = fx.assignments.find_by_id(fx.tenant, a.id).await.unwrap().unwrap();
    assert_eq!(stored.status, AssignmentStatus::Completed);
}

/// Migration 0012 widens the ledger kind CHECK; without it the first attempt
/// fee would be rejected by Postgres only in production.
#[tokio::test]
async fn an_attempt_fee_entry_is_accepted_and_idempotent_per_job() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let ledgers = PgCourierLedgerRepository::new(fx.pool.clone());
    let job = Uuid::new_v4();

    assert!(!ledgers
        .entry_exists_for_job_kind(fx.tenant, fx.courier.id, CourierEntryKind::AttemptFee, job)
        .await.unwrap());

    let mut l = CourierLedger::open(fx.tenant, fx.courier.id, "2026-W49".into());
    l.credit_attempt_fee(1_750, job);
    ledgers.save(&l).await.expect("attempt_fee passes the kind CHECK");

    assert!(ledgers
        .entry_exists_for_job_kind(fx.tenant, fx.courier.id, CourierEntryKind::AttemptFee, job)
        .await.unwrap());
    assert!(!ledgers
        .entry_exists_for_job_kind(fx.tenant, fx.courier.id, CourierEntryKind::TripEarning, job)
        .await.unwrap(), "the check is per kind");

    let _ = &fx.couriers;
}

#[tokio::test]
async fn an_unmarked_resolution_is_listed_until_marked_published() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let (_, e) = claimed_with_exception(&fx, 1_750).await;
    fx.exceptions
        .resolve(fx.tenant, e.id, ExceptionResolution::Failed, None, Uuid::new_v4())
        .await
        .expect("resolve");
    let listed = || async {
        fx.exceptions.list_unpublished_resolutions(100_000).await.expect("list")
            .into_iter()
            .find(|(r, _)| r.exception_id == e.id)
    };

    assert!(listed().await.is_none(), "the inline publish gets a minute first");

    sqlx::query(
        "UPDATE field_ops.assignment_exceptions
            SET resolved_at = NOW() - INTERVAL '5 minutes' WHERE id = $1",
    )
    .bind(e.id)
    .execute(&fx.pool)
    .await
    .expect("age the row");
    let (r, resolution) = listed().await.expect("listed");
    assert_eq!((r.attempt_fee_cents, resolution), (1_750, ExceptionResolution::Failed));

    fx.exceptions.mark_resolution_published(fx.tenant, e.id).await.expect("mark");
    assert!(listed().await.is_none());
}

/// Ops reads the queue by order, courier and product, not by short ids.
#[tokio::test]
async fn an_open_exception_names_its_job_and_courier_within_the_tenant() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let other = fixture(&url).await;
    let (a, e) = claimed_with_exception(&fx, 0).await;
    claimed_with_exception(&other, 0).await;

    let open = fx.exceptions.list_open(fx.tenant, 50).await.expect("list");

    assert_eq!(open.len(), 1);
    assert_eq!(open[0].exception.id, e.id);
    assert_eq!(open[0].external_ref, a.external_ref);
    assert_eq!(open[0].product, "omnideliv");
    assert_eq!(open[0].courier_name, "Res Olve");
}
