//! Proves, against a real database, that a marketplace booking's hold keeps a
//! shipment out of platform dispatch: only a pending row can be held, a second
//! booking is refused, redelivered SHIPMENT_CREATED / reset / the sweeper never
//! un-hold it, and the hold closes open gig offers.
//!
//! Requires Postgres with PostGIS. Skipped locally when DATABASE_URL is unset;
//! fatal in CI, where a missing database means the harness broke.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool};
use uuid::Uuid;

use logisticos_dispatch::infrastructure::db::{
    CancelOutcome, CanEnd, ClaimOutcome, DispatchQueueRepository, ReleaseCause, DispatchQueueRow, EndedRelease, HoldOutcome, PgDispatchQueueRepository,
    PgTaskOfferRepository,
};

fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set — Postgres provisioning failed. \
                 These tests prove a held shipment is never auto-dispatched; they must not be skipped here."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

static MIGRATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Scratch {
    admin: PgPool,
    name: String,
    pool: PgPool,
}

impl Scratch {
    async fn create(url: &str) -> Self {
        let base: PgConnectOptions = url.parse().expect("DATABASE_URL parses");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(base.clone())
            .await
            .expect("connect admin");
        let name = format!("dispatch_hold_{}", Uuid::new_v4().simple());
        sqlx::query(&format!(r#"CREATE DATABASE "{name}""#))
            .execute(&admin)
            .await
            .expect("create scratch database");

        let opts = base.database(&name).disable_statement_logging();
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .after_connect(|c, _| {
                Box::pin(async move {
                    // Same search_path the service uses.
                    sqlx::query("SET search_path TO dispatch, driver_ops, public")
                        .execute(&mut *c)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(opts)
            .await
            .expect("connect scratch");

        sqlx::query(r#"CREATE EXTENSION IF NOT EXISTS "uuid-ossp""#).execute(&pool).await.expect("uuid-ossp");
        sqlx::query("CREATE EXTENSION IF NOT EXISTS postgis").execute(&pool).await.expect("postgis");
        sqlx::query("CREATE SCHEMA IF NOT EXISTS dispatch").execute(&pool).await.expect("schema");
        // Migration 0009 runs ALTER ROLE, which is cluster-global: parallel
        // scratch databases race on the role row ("tuple concurrently updated").
        let _serial = MIGRATE_LOCK.lock().await;
        logisticos_common::migrations::run(&pool, "dispatch", &sqlx::migrate!("./migrations"))
            .await
            .expect("migrate dispatch");

        // CI migrates only dispatch's own schema, so driver-ops' table is a
        // minimal fixture with just the columns the queries read.
        sqlx::query("CREATE SCHEMA IF NOT EXISTS driver_ops").execute(&pool).await.expect("driver_ops");
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS driver_ops.tasks (
                id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
                route_id    UUID NOT NULL,
                shipment_id UUID NOT NULL,
                driver_id   UUID NOT NULL DEFAULT gen_random_uuid(),
                task_type   TEXT NOT NULL DEFAULT 'delivery',
                status      TEXT NOT NULL DEFAULT 'pending'
             )",
        )
        .execute(&pool)
        .await
        .expect("tasks fixture");

        Self { admin, name, pool }
    }

    async fn drop_db(self) {
        self.pool.close().await;
        let _ = sqlx::query(&format!(r#"DROP DATABASE IF EXISTS "{}" WITH (FORCE)"#, self.name))
            .execute(&self.admin)
            .await;
    }
}


fn row(tenant: Uuid, shipment: Uuid) -> DispatchQueueRow {
    DispatchQueueRow {
        id: Uuid::new_v4(),
        tenant_id: tenant,
        shipment_id: shipment,
        customer_id: Uuid::new_v4(),
        customer_name: "Cust".into(),
        customer_phone: "+639000000000".into(),
        customer_email: None,
        tracking_number: None,
        dest_address_line1: "1 Dest".into(),
        dest_city: "Manila".into(),
        dest_province: "NCR".into(),
        dest_postal_code: "1000".into(),
        dest_lat: Some(14.6),
        dest_lng: Some(121.0),
        origin_address_line1: "1 Origin".into(),
        origin_city: "Manila".into(),
        origin_province: "NCR".into(),
        origin_postal_code: "1000".into(),
        origin_lat: Some(14.5),
        origin_lng: Some(121.0),
        cod_amount_cents: None,
        special_instructions: None,
        service_type: "standard".into(),
        merchant_name: "M".into(),
        delivery_category: "heavy".into(),
        weight_grams: 5000,
        status: "pending".into(),
        auto_dispatch_attempts: 0,
        last_dispatch_error: None,
        last_attempt_at: None,
        queued_at: None,
        dispatched_at: None,
        marketplace_booking_id: None,
        not_before: None,
        cross_border: false,
        at_hub: false,
        partner_carrier_id: None,
    }
}

async fn queued(repo: &PgDispatchQueueRepository) -> (Uuid, Uuid) {
    let (t, s) = (Uuid::new_v4(), Uuid::new_v4());
    repo.upsert(&row(t, s)).await.expect("upsert");
    (t, s)
}

async fn state(repo: &PgDispatchQueueRepository, s: Uuid) -> (String, Option<Uuid>) {
    let r = repo.find_by_shipment(s).await.expect("find").expect("row");
    (r.status, r.marketplace_booking_id)
}

macro_rules! db_test {
    ($name:ident, |$pool:ident, $repo:ident| $body:block) => {
        #[tokio::test]
        async fn $name() {
            let Some(url) = database_url() else { return };
            let scratch = Scratch::create(&url).await;
            {
                let $pool = scratch.pool.clone();
                let $repo = PgDispatchQueueRepository::new($pool.clone());
                let _ = &$pool;
                $body
            }
            scratch.drop_db().await;
        }
    };
}

db_test!(hold_moves_pending_to_held, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let b = Uuid::new_v4();
    assert_eq!(repo.place_marketplace_hold(t, s, b).await.unwrap(), HoldOutcome::Held);
    assert_eq!(state(&repo, s).await, ("held".into(), Some(b)));
});

db_test!(hold_is_idempotent_for_the_same_booking, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let b = Uuid::new_v4();
    assert_eq!(repo.place_marketplace_hold(t, s, b).await.unwrap(), HoldOutcome::Held);
    assert_eq!(repo.place_marketplace_hold(t, s, b).await.unwrap(), HoldOutcome::Held);
});

db_test!(second_hold_for_another_booking_is_refused, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    assert_eq!(repo.place_marketplace_hold(t, s, a).await.unwrap(), HoldOutcome::Held);
    assert_eq!(repo.place_marketplace_hold(t, s, b).await.unwrap(), HoldOutcome::AlreadyBooked);
    assert_eq!(state(&repo, s).await, ("held".into(), Some(a)));
});

db_test!(hold_refuses_dispatched_and_cancelled_and_missing, |pool, repo| {
    let b = Uuid::new_v4();
    let (t, s) = queued(&repo).await;
    repo.mark_dispatched(s).await.unwrap();
    assert_eq!(repo.place_marketplace_hold(t, s, b).await.unwrap(), HoldOutcome::AlreadyDispatched);

    let (t2, s2) = queued(&repo).await;
    repo.cancel_for_shipment(t2, s2).await.unwrap();
    assert_eq!(repo.place_marketplace_hold(t2, s2, b).await.unwrap(), HoldOutcome::ShipmentCancelled);

    // Cancelled upstream before it ever reached the queue.
    let (t3, s3) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO dispatch.shipment_cancellations (shipment_id, tenant_id) VALUES ($1, $2)")
        .bind(s3)
        .bind(t3)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(repo.place_marketplace_hold(t3, s3, b).await.unwrap(), HoldOutcome::ShipmentCancelled);

    assert_eq!(
        repo.place_marketplace_hold(Uuid::new_v4(), Uuid::new_v4(), b).await.unwrap(),
        HoldOutcome::NotInDispatch
    );
});

db_test!(hold_for_wrong_tenant_is_not_in_dispatch, |_pool, repo| {
    let (_t, s) = queued(&repo).await;
    assert_eq!(
        repo.place_marketplace_hold(Uuid::new_v4(), s, Uuid::new_v4()).await.unwrap(),
        HoldOutcome::NotInDispatch
    );
    assert_eq!(state(&repo, s).await.0, "pending");
});

db_test!(upsert_keeps_a_held_row_held, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let b = Uuid::new_v4();
    repo.place_marketplace_hold(t, s, b).await.unwrap();
    repo.upsert(&row(t, s)).await.unwrap(); // redelivered SHIPMENT_CREATED
    assert_eq!(state(&repo, s).await, ("held".into(), Some(b)));
});

db_test!(reset_to_pending_does_not_unhold, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let b = Uuid::new_v4();
    repo.place_marketplace_hold(t, s, b).await.unwrap();
    repo.reset_to_pending(s).await.unwrap();
    assert_eq!(state(&repo, s).await, ("held".into(), Some(b)));
});

db_test!(list_all_pending_skips_held, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    repo.place_marketplace_hold(t, s, Uuid::new_v4()).await.unwrap();
    let pending = repo.list_all_pending().await.unwrap();
    assert!(pending.iter().all(|r| r.shipment_id != s));
});

db_test!(release_returns_held_row_to_pending, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let b = Uuid::new_v4();
    repo.place_marketplace_hold(t, s, b).await.unwrap();
    assert!(!repo.release_marketplace_hold(t, s, Uuid::new_v4()).await.unwrap());
    assert_eq!(state(&repo, s).await, ("held".into(), Some(b)));
    assert!(repo.release_marketplace_hold(t, s, b).await.unwrap());
    assert_eq!(state(&repo, s).await, ("pending".into(), None));
});

db_test!(hold_cancels_open_offers, |pool, repo| {
    let (t, s) = queued(&repo).await;
    let queue_id = repo.find_by_shipment(s).await.unwrap().unwrap().id;
    sqlx::query(
        "INSERT INTO dispatch.task_offers (tenant_id, shipment_id, queue_id, expires_at)
         VALUES ($1, $2, $3, NOW() + INTERVAL '5 minutes')",
    )
    .bind(t)
    .bind(s)
    .bind(queue_id)
    .execute(&pool)
    .await
    .unwrap();
    repo.place_marketplace_hold(t, s, Uuid::new_v4()).await.unwrap();
    let open: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM dispatch.task_offers WHERE shipment_id = $1 AND status = 'open'",
    )
    .bind(s)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(open, 0);
});

db_test!(claim_for_dispatch_refuses_a_held_row, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let b = Uuid::new_v4();
    repo.place_marketplace_hold(t, s, b).await.unwrap();
    assert!(!repo.claim_for_dispatch(s).await.unwrap());
    assert_eq!(state(&repo, s).await, ("held".into(), Some(b)));

    let (_t2, s2) = queued(&repo).await;
    assert!(repo.claim_for_dispatch(s2).await.unwrap());
    assert!(!repo.claim_for_dispatch(s2).await.unwrap());
    assert_eq!(state(&repo, s2).await.0, "dispatched");
});

db_test!(offer_claim_fails_when_the_row_was_held, |pool, repo| {
    let (t, s) = queued(&repo).await;
    let queue_id = repo.find_by_shipment(s).await.unwrap().unwrap().id;
    let (offer, driver, b) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO dispatch.task_offers (id, tenant_id, shipment_id, queue_id, expires_at)
         VALUES ($1, $2, $3, $4, NOW() + INTERVAL '5 minutes')",
    )
    .bind(offer).bind(t).bind(s).bind(queue_id)
    .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO dispatch.task_offer_candidates (offer_id, driver_id) VALUES ($1, $2)")
        .bind(offer).bind(driver)
        .execute(&pool).await.unwrap();
    // The race: the hold lands after the grab started. Force the held state
    // directly (a real hold would also close the offer).
    sqlx::query("UPDATE dispatch.dispatch_queue SET status = 'held', marketplace_booking_id = $2 WHERE shipment_id = $1")
        .bind(s).bind(b)
        .execute(&pool).await.unwrap();

    let offers = PgTaskOfferRepository::new(pool.clone());
    let outcome = offers.claim(offer, driver).await.unwrap();
    assert!(!matches!(outcome, ClaimOutcome::Won { .. }));
    assert_eq!(state(&repo, s).await, ("held".into(), Some(b)));
    let assignments: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE driver_id = $1")
        .bind(driver).fetch_one(&pool).await.unwrap();
    assert_eq!(assignments, 0);
});

db_test!(claim_held_takes_only_this_bookings_held_row, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let (a, other, asg) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());

    // A pending row is never claimable by the marketplace path.
    assert!(!repo.claim_held_for_marketplace(t, s, a, asg).await.unwrap());
    assert_eq!(state(&repo, s).await.0, "pending");

    repo.place_marketplace_hold(t, s, a).await.unwrap();
    // Another booking, or another tenant, cannot take it.
    assert!(!repo.claim_held_for_marketplace(t, s, other, asg).await.unwrap());
    assert!(!repo.claim_held_for_marketplace(Uuid::new_v4(), s, a, asg).await.unwrap());
    assert_eq!(state(&repo, s).await, ("held".into(), Some(a)));
    assert_eq!(repo.marketplace_assignment_id(t, s, a).await.unwrap(), None);

    // The owner takes it exactly once and the assignment id is recorded.
    assert!(repo.claim_held_for_marketplace(t, s, a, asg).await.unwrap());
    assert!(!repo.claim_held_for_marketplace(t, s, a, Uuid::new_v4()).await.unwrap());
    assert_eq!(state(&repo, s).await, ("dispatched".into(), Some(a)));
    assert_eq!(repo.marketplace_assignment_id(t, s, a).await.unwrap(), Some(asg));
    assert_eq!(repo.marketplace_assignment_id(t, s, other).await.unwrap(), None);
});

db_test!(revert_marketplace_claim_returns_to_held_never_pending, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let (a, asg) = (Uuid::new_v4(), Uuid::new_v4());
    repo.place_marketplace_hold(t, s, a).await.unwrap();
    repo.claim_held_for_marketplace(t, s, a, asg).await.unwrap();

    assert!(!repo.revert_marketplace_claim(t, s, Uuid::new_v4()).await.unwrap());
    assert!(repo.revert_marketplace_claim(t, s, a).await.unwrap());
    assert_eq!(state(&repo, s).await, ("held".into(), Some(a)));
    assert_eq!(repo.marketplace_assignment_id(t, s, a).await.unwrap(), None);
    // And it can be claimed again.
    assert!(repo.claim_held_for_marketplace(t, s, a, Uuid::new_v4()).await.unwrap());
});

db_test!(admin_cancel_dispatch_refuses_a_marketplace_row, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let (a, asg) = (Uuid::new_v4(), Uuid::new_v4());
    repo.place_marketplace_hold(t, s, a).await.unwrap();
    repo.claim_held_for_marketplace(t, s, a, asg).await.unwrap();

    // Ops' cancel-dispatch must not hand a truck booking to the platform sweeper.
    assert_eq!(repo.cancel_dispatch(s, t, ReleaseCause::Ops).await.unwrap(), CancelOutcome::MarketplaceBooking);
    assert_eq!(state(&repo, s).await, ("dispatched".into(), Some(a)));

    // An ordinary dispatched row is still cancellable.
    let (t2, s2) = queued(&repo).await;
    repo.mark_dispatched(s2).await.unwrap();
    assert_eq!(repo.cancel_dispatch(s2, t2, ReleaseCause::Ops).await.unwrap(), CancelOutcome::Released(vec![]));
    assert_eq!(state(&repo, s2).await.0, "pending");
});

/// A booked truck row: held, then claimed by its own booking (status dispatched).
async fn booked(repo: &PgDispatchQueueRepository) -> (Uuid, Uuid, Uuid) {
    let (t, s) = queued(repo).await;
    let b = Uuid::new_v4();
    repo.place_marketplace_hold(t, s, b).await.unwrap();
    assert!(repo.claim_held_for_marketplace(t, s, b, Uuid::new_v4()).await.unwrap());
    (t, s, b)
}

db_test!(requeue_leaves_a_marketplace_row_alone, |_pool, repo| {
    let (_t, s, b) = booked(&repo).await;
    // The delivery-failed requeue (internal route / offer expiry) must not
    // hand a booked truck shipment back to platform auto-dispatch.
    repo.reset_to_pending(s).await.unwrap();
    assert_eq!(state(&repo, s).await, ("dispatched".into(), Some(b)));

    // An ordinary dispatched row is still requeued.
    let (_t2, s2) = queued(&repo).await;
    repo.mark_dispatched(s2).await.unwrap();
    repo.reset_to_pending(s2).await.unwrap();
    assert_eq!(state(&repo, s2).await.0, "pending");
});

db_test!(drop_requeue_leaves_a_marketplace_row_alone, |pool, repo| {
    let (t, s, b) = booked(&repo).await;
    let (driver, route) = (Uuid::new_v4(), Uuid::new_v4());
    let _ = &pool;
    let other = Uuid::new_v4();
    repo.upsert(&row(t, other)).await.unwrap();
    repo.mark_dispatched(other).await.unwrap();

    let requeued = repo.requeue_after_drop(t, driver, route, &[s, other], chrono::Utc::now()).await.unwrap();
    // The caller logs "back in the queue" and rebroadcasts whatever is returned.
    assert_eq!(requeued, vec![other]);
    assert_eq!(state(&repo, s).await, ("dispatched".into(), Some(b)));
    assert_eq!(state(&repo, other).await.0, "pending");
});

/// A booked row with a driver assignment in `assignment_status`.
/// Returns (tenant, shipment, booking, assignment).
async fn booked_with_assignment(
    pool: &PgPool,
    repo: &PgDispatchQueueRepository,
    assignment_status: &str,
) -> (Uuid, Uuid, Uuid, Uuid) {
    let (t, s) = queued(repo).await;
    let (b, asg, driver, route) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    repo.place_marketplace_hold(t, s, b).await.unwrap();
    assert!(repo.claim_held_for_marketplace(t, s, b, asg).await.unwrap());
    sqlx::query("INSERT INTO dispatch.routes (id, tenant_id, driver_id, vehicle_id) VALUES ($1, $2, $3, $4)")
        .bind(route).bind(t).bind(driver).bind(Uuid::new_v4())
        .execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO dispatch.driver_assignments (id, tenant_id, driver_id, route_id, status)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(asg).bind(t).bind(driver).bind(route).bind(assignment_status)
    .execute(pool).await.unwrap();
    (t, s, b, asg)
}

/// (status, booking id, assignment id, dispatched_at is set)
async fn full_state(pool: &PgPool, s: Uuid) -> (String, Option<Uuid>, Option<Uuid>, bool) {
    sqlx::query_as(
        "SELECT status, marketplace_booking_id, marketplace_assignment_id, dispatched_at IS NOT NULL
           FROM dispatch.dispatch_queue WHERE shipment_id = $1",
    )
    .bind(s)
    .fetch_one(pool)
    .await
    .unwrap()
}

db_test!(ended_release_frees_a_dispatched_row_whose_assignment_ended, |pool, repo| {
    // 'completed' is what a disputed delivery, or Cancel Active Tasks, ends in.
    for ended in ["cancelled", "rejected", "completed"] {
        let (t, s, b, _asg) = booked_with_assignment(&pool, &repo, ended).await;
        assert_eq!(repo.release_ended_marketplace_booking(t, s, b).await.unwrap(), EndedRelease::Released, "{ended}");
        assert_eq!(full_state(&pool, s).await, ("pending".into(), None, None, false));
        assert!(repo.claim_for_dispatch(s).await.unwrap());
    }
});

db_test!(ended_release_refuses_while_the_driver_is_active, |pool, repo| {
    for active in ["pending", "accepted"] {
        let (t, s, b, asg) = booked_with_assignment(&pool, &repo, active).await;
        assert_eq!(repo.release_ended_marketplace_booking(t, s, b).await.unwrap(), EndedRelease::DriverActive, "{active}");
        assert_eq!(full_state(&pool, s).await, ("dispatched".into(), Some(b), Some(asg), true));
    }
});

db_test!(ended_release_refuses_while_the_driver_still_has_an_open_task, |pool, repo| {
    // cancel-assignment ends the assignment but leaves the tasks in the
    // driver's app: releasing then would put a second driver on the shipment.
    for open in ["pending", "in_progress"] {
        let (t, s, b, asg) = booked_with_assignment(&pool, &repo, "cancelled").await;
        sqlx::query("INSERT INTO driver_ops.tasks (route_id, shipment_id, status) VALUES ($1, $2, 'completed'), ($1, $2, $3)")
            .bind(Uuid::new_v4()).bind(s).bind(open)
            .execute(&pool).await.unwrap();
        assert_eq!(repo.release_ended_marketplace_booking(t, s, b).await.unwrap(), EndedRelease::DriverActive, "{open}");
        assert_eq!(full_state(&pool, s).await, ("dispatched".into(), Some(b), Some(asg), true));

        sqlx::query("UPDATE driver_ops.tasks SET status = 'cancelled' WHERE shipment_id = $1 AND status = $2")
            .bind(s).bind(open).execute(&pool).await.unwrap();
        assert_eq!(repo.release_ended_marketplace_booking(t, s, b).await.unwrap(), EndedRelease::Released, "{open}");
    }
});

db_test!(ended_release_frees_a_held_row, |pool, repo| {
    let (t, s) = queued(&repo).await;
    let b = Uuid::new_v4();
    repo.place_marketplace_hold(t, s, b).await.unwrap();
    assert_eq!(repo.release_ended_marketplace_booking(t, s, b).await.unwrap(), EndedRelease::Released);
    assert_eq!(full_state(&pool, s).await, ("pending".into(), None, None, false));
    // A retry after a lost response finds nothing left to do.
    assert_eq!(repo.release_ended_marketplace_booking(t, s, b).await.unwrap(), EndedRelease::NothingHeld);
});

db_test!(ended_release_ignores_another_booking_or_tenant, |pool, repo| {
    let (t, s, b, asg) = booked_with_assignment(&pool, &repo, "cancelled").await;
    assert_eq!(repo.release_ended_marketplace_booking(t, s, Uuid::new_v4()).await.unwrap(), EndedRelease::NothingHeld);
    assert_eq!(repo.release_ended_marketplace_booking(Uuid::new_v4(), s, b).await.unwrap(), EndedRelease::NothingHeld);
    assert_eq!(full_state(&pool, s).await, ("dispatched".into(), Some(b), Some(asg), true));
});

db_test!(plain_release_never_frees_a_dispatched_row, |pool, repo| {
    let (t, s, b, asg) = booked_with_assignment(&pool, &repo, "cancelled").await;
    assert!(!repo.release_marketplace_hold(t, s, b).await.unwrap());
    assert_eq!(full_state(&pool, s).await, ("dispatched".into(), Some(b), Some(asg), true));
});

db_test!(claim_for_dispatch_refuses_a_marketplace_row, |pool, repo| {
    // Second line of defence: even a pending row that carries a booking id
    // (an inconsistent state) is never claimable by the platform path.
    let (t, s) = queued(&repo).await;
    let b = Uuid::new_v4();
    sqlx::query("UPDATE dispatch.dispatch_queue SET marketplace_booking_id = $2 WHERE shipment_id = $1 AND tenant_id = $3")
        .bind(s).bind(b).bind(t)
        .execute(&pool).await.unwrap();
    assert!(!repo.claim_for_dispatch(s).await.unwrap());
    assert_eq!(state(&repo, s).await, ("pending".into(), Some(b)));
});

db_test!(gig_claim_refuses_a_marketplace_row, |pool, repo| {
    // A broadcast read the row as pending, the hold committed, and the offer was
    // inserted open afterwards. Once the carrier's driver is assigned the row
    // reads 'dispatched', which an ordinary broadcast row also does.
    let (t, s, b) = booked(&repo).await;
    let before = full_state(&pool, s).await;
    assert_eq!((before.0.as_str(), before.1), ("dispatched", Some(b)));

    let (offer, driver) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO dispatch.task_offers (id, tenant_id, shipment_id, queue_id, status, expires_at)
         VALUES ($1, $2, $3, $1, 'open', NOW() + INTERVAL '10 minutes')",
    )
    .bind(offer).bind(t).bind(s)
    .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO dispatch.task_offer_candidates (offer_id, driver_id) VALUES ($1, $2)")
        .bind(offer).bind(driver)
        .execute(&pool).await.unwrap();

    let outcome = PgTaskOfferRepository::new(pool.clone()).claim(offer, driver).await.unwrap();
    assert!(matches!(outcome, ClaimOutcome::Expired), "a booked shipment must not be grabbed");
    let assignments: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE driver_id = $1")
            .bind(driver)
            .fetch_one(&pool).await.unwrap();
    assert_eq!(assignments, 0);
    assert_eq!(full_state(&pool, s).await, before);
});

// ── can-end: the read-only question asked before an operator cancels ────────

async fn task(pool: &PgPool, route: Uuid, shipment: Uuid, kind: &str, status: &str) {
    sqlx::query("INSERT INTO driver_ops.tasks (route_id, shipment_id, task_type, status) VALUES ($1, $2, $3, $4)")
        .bind(route).bind(shipment).bind(kind).bind(status)
        .execute(pool).await.unwrap();
}

async fn route_of(pool: &PgPool, assignment: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT route_id FROM dispatch.driver_assignments WHERE id = $1")
        .bind(assignment).fetch_one(pool).await.unwrap()
}

db_test!(can_end_a_held_row_and_leave_it_held, |_pool, repo| {
    let (t, s) = queued(&repo).await;
    let b = Uuid::new_v4();
    repo.place_marketplace_hold(t, s, b).await.unwrap();
    assert_eq!(repo.can_end_marketplace_booking(t, s, b).await.unwrap(), CanEnd::Clear);
    assert_eq!(state(&repo, s).await, ("held".into(), Some(b)));
});

db_test!(can_end_when_nothing_is_held_for_the_booking, |_pool, repo| {
    let (t, s, b) = booked(&repo).await;
    assert_eq!(repo.can_end_marketplace_booking(t, s, Uuid::new_v4()).await.unwrap(), CanEnd::Clear);
    assert_eq!(repo.can_end_marketplace_booking(Uuid::new_v4(), s, b).await.unwrap(), CanEnd::Clear);
    assert_eq!(repo.can_end_marketplace_booking(t, Uuid::new_v4(), b).await.unwrap(), CanEnd::Clear);
});

db_test!(can_end_refuses_exactly_when_the_ended_release_would, |pool, repo| {
    for (assignment, open_task, expected) in [
        ("pending", None, CanEnd::DriverActive),
        ("accepted", None, CanEnd::DriverActive),
        ("cancelled", Some("pending"), CanEnd::DriverActive),
        ("completed", Some("in_progress"), CanEnd::DriverActive),
        ("cancelled", None, CanEnd::Clear),
        ("completed", None, CanEnd::Clear),
    ] {
        let (t, s, b, asg) = booked_with_assignment(&pool, &repo, assignment).await;
        if let Some(status) = open_task {
            task(&pool, route_of(&pool, asg).await, s, "delivery", status).await;
        }
        assert_eq!(repo.can_end_marketplace_booking(t, s, b).await.unwrap(), expected, "{assignment} {open_task:?}");
        assert_eq!(full_state(&pool, s).await, ("dispatched".into(), Some(b), Some(asg), true), "read only");
        let released = repo.release_ended_marketplace_booking(t, s, b).await.unwrap();
        assert_eq!(released == EndedRelease::DriverActive, expected == CanEnd::DriverActive, "{assignment} {open_task:?}");
    }
});

db_test!(can_end_refuses_once_the_cargo_was_collected, |pool, repo| {
    // Collected wins over "driver active": cancelling the driver's job would
    // not bring the cargo back.
    for (assignment, delivery) in [("accepted", "pending"), ("cancelled", "cancelled")] {
        let (t, s, b, asg) = booked_with_assignment(&pool, &repo, assignment).await;
        let route = route_of(&pool, asg).await;
        task(&pool, route, s, "pickup", "completed").await;
        task(&pool, route, s, "delivery", delivery).await;
        assert_eq!(repo.can_end_marketplace_booking(t, s, b).await.unwrap(), CanEnd::AlreadyCollected, "{assignment}");
    }
});

db_test!(can_end_ignores_a_pickup_from_another_assignment, |pool, repo| {
    // The same shipment collected earlier, on a route that is not this booking's.
    let (t, s, b, _asg) = booked_with_assignment(&pool, &repo, "cancelled").await;
    task(&pool, Uuid::new_v4(), s, "pickup", "completed").await;
    assert_eq!(repo.can_end_marketplace_booking(t, s, b).await.unwrap(), CanEnd::Clear);
});
