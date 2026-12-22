//! Ops reporting a courier who has gone quiet, against a real database: the
//! row lock, tenant and product scoping, and migration 0016.

use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use logisticos_field_ops::domain::entities::{
    AssignmentException, Courier, CourierAssignment, ExceptionReason, ExceptionResolution,
    ProductKey,
};
use logisticos_field_ops::domain::repositories::CourierRepository;
use logisticos_field_ops::infrastructure::db::{
    AssignmentRepository, ExceptionRepository, PgAssignmentRepository, PgCourierRepository,
    PgExceptionRepository,
};

/// `None` only where skipping is legitimate: a dev machine with no Postgres.
fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

struct Fx {
    pool: sqlx::PgPool,
    exceptions: PgExceptionRepository,
    assignments: PgAssignmentRepository,
    tenant: Uuid,
    courier: Courier,
    job: Uuid,
    assignment: CourierAssignment,
}

/// One courier holding one omnideliv job.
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
    let mut courier = Courier::new(tenant, Uuid::new_v4(), "Qui".into(), "Et".into(), "+639170000016".into());
    courier.set_active(true, Uuid::new_v4(), chrono::Utc::now());
    couriers.save(&courier).await.expect("save courier");

    let job = Uuid::new_v4();
    let assignments = PgAssignmentRepository::new(pool.clone());
    let mut assignment = CourierAssignment::offer_with_earnings(
        tenant, courier.id, ProductKey::new("omnideliv"), job, 3_500, 0, 0,
    )
    .with_attempt_fee(1_750);
    assignment.claim();
    assignments.save(&assignment).await.expect("save assignment");

    Fx {
        exceptions: PgExceptionRepository::new(pool.clone()),
        assignments,
        pool,
        tenant,
        courier,
        job,
        assignment,
    }
}

async fn rows(fx: &Fx) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM field_ops.assignment_exceptions WHERE assignment_id = $1",
    )
    .bind(fx.assignment.id)
    .fetch_one(&fx.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_report_records_the_operator_and_reads_back_with_its_reason() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let ops = Uuid::new_v4();

    let r = fx.exceptions
        .report(fx.tenant, "omnideliv", fx.job, Some("phone is off"), ops)
        .await.unwrap().expect("held job");

    assert!(r.created);
    assert_eq!(r.courier_id, fx.courier.id);
    assert_eq!(r.reason, "courier_unresponsive");
    let open = fx.exceptions.list_open(fx.tenant, 50).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].exception.id, r.exception_id);
    assert_eq!(open[0].exception.reason, ExceptionReason::CourierUnresponsive);
    assert_eq!(open[0].exception.note.as_deref(), Some("phone is off"));
    assert!(open[0].exception.device_timestamp.is_none());
    assert!(open[0].exception.capture_lat.is_none());
    let by: Option<Uuid> = sqlx::query_scalar(
        "SELECT raised_by FROM field_ops.assignment_exceptions WHERE id = $1",
    )
    .bind(r.exception_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(by, Some(ops));
}

#[tokio::test]
async fn two_reports_at_once_leave_one_row() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;

    for _ in 0..10 {
        let (a, b) = tokio::join!(
            fx.exceptions.report(fx.tenant, "omnideliv", fx.job, None, Uuid::new_v4()),
            fx.exceptions.report(fx.tenant, "omnideliv", fx.job, None, Uuid::new_v4()),
        );
        let (a, b) = (a.unwrap().unwrap(), b.unwrap().unwrap());

        assert_eq!(a.exception_id, b.exception_id);
        assert_eq!([a.created, b.created].iter().filter(|c| **c).count(), 1);
        assert_eq!(rows(&fx).await, 1);
        sqlx::query("DELETE FROM field_ops.assignment_exceptions WHERE assignment_id = $1")
            .bind(fx.assignment.id)
            .execute(&fx.pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn the_couriers_own_open_report_is_returned_instead() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let own = AssignmentException::new(
        fx.tenant, fx.assignment.id, fx.courier.id, ExceptionReason::CannotPay,
        None, None, None, Uuid::new_v4(), None,
    );
    assert!(fx.exceptions.record(&own).await.unwrap());

    let r = fx.exceptions
        .report(fx.tenant, "omnideliv", fx.job, None, Uuid::new_v4())
        .await.unwrap().expect("held job");

    assert_eq!((r.exception_id, r.reason.as_str(), r.created), (own.id, "cannot_pay", false));
    assert_eq!(rows(&fx).await, 1);
}

/// A report that was settled as `retry` does not stop a later one.
#[tokio::test]
async fn a_resolved_report_does_not_block_a_new_one() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let first = fx.exceptions
        .report(fx.tenant, "omnideliv", fx.job, None, Uuid::new_v4())
        .await.unwrap().unwrap();
    fx.exceptions
        .resolve(fx.tenant, first.exception_id, ExceptionResolution::Retry, None, Uuid::new_v4())
        .await.unwrap();

    let second = fx.exceptions
        .report(fx.tenant, "omnideliv", fx.job, None, Uuid::new_v4())
        .await.unwrap().unwrap();

    assert!(second.created);
    assert_ne!(second.exception_id, first.exception_id);
}

#[tokio::test]
async fn another_tenant_product_or_an_unheld_job_is_not_found() {
    let Some(url) = database_url() else { return };
    let fx = fixture(&url).await;
    let ops = Uuid::new_v4();

    for (tenant, product, job) in [
        (Uuid::new_v4(), "omnideliv", fx.job),
        (fx.tenant, "logistics", fx.job),
        (fx.tenant, "omnideliv", Uuid::new_v4()),
    ] {
        let out = fx.exceptions.report(tenant, product, job, None, ops).await.unwrap();
        assert!(out.is_none(), "{tenant} {product} {job}");
    }

    let mut done = fx.assignments.find_by_id(fx.tenant, fx.assignment.id).await.unwrap().unwrap();
    done.complete();
    fx.assignments.save(&done).await.unwrap();
    let out = fx.exceptions.report(fx.tenant, "omnideliv", fx.job, None, ops).await.unwrap();
    assert!(out.is_none(), "a finished job cannot be reported");
    assert_eq!(rows(&fx).await, 0);
}
