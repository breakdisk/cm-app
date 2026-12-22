//! Proves, against a real database, that a rescheduled shipment goes back into
//! the queue, waits for the customer's date, and is never taken from a driver
//! who has it.

mod support;

use chrono::{Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_dispatch::infrastructure::db::dispatch_queue_repo::RescheduleOutcome;
use logisticos_dispatch::infrastructure::db::{
    ClaimOutcome, DispatchQueueRepository, OfferCandidateRow, PgDispatchQueueRepository, PgTaskOfferRepository, TaskOfferRow,
};
use logisticos_dispatch::infrastructure::messaging::shipment_rescheduled_consumer::handle_shipment_rescheduled;
use logisticos_events::retry::Permanent;
use support::*;

struct Fixture {
    repo: PgDispatchQueueRepository,
    tenant: Uuid,
    shipment: Uuid,
}

/// A shipment whose delivery failed: row still `dispatched`, pickup done,
/// delivery failed, rider still marked as assigned.
async fn failed_delivery(pool: &PgPool) -> Fixture {
    let f = Fixture {
        repo: PgDispatchQueueRepository::new(pool.clone()),
        tenant: Uuid::new_v4(),
        shipment: Uuid::new_v4(),
    };
    queue_row(pool, f.tenant, f.shipment, "dispatched").await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET auto_dispatch_attempts = 4, last_dispatch_error = 'x' WHERE shipment_id = $1")
        .bind(f.shipment).execute(pool).await.expect("attempts");
    let (driver, route) = assignment(pool, &f, "accepted").await;
    task(pool, f.tenant, driver, route, f.shipment, "pickup", "completed").await;
    task(pool, f.tenant, driver, route, f.shipment, "delivery", "failed").await;
    f
}

async fn assignment(pool: &PgPool, f: &Fixture, status: &str) -> (Uuid, Uuid) {
    let (driver, route) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO dispatch.routes (id, tenant_id, driver_id, vehicle_id) VALUES ($1,$2,$3,$4)")
        .bind(route).bind(f.tenant).bind(driver).bind(Uuid::nil())
        .execute(pool).await.expect("route");
    sqlx::query("INSERT INTO dispatch.driver_assignments (tenant_id, driver_id, route_id, status, shipment_id) VALUES ($1,$2,$3,$4,$5)")
        .bind(f.tenant).bind(driver).bind(route).bind(status).bind(f.shipment)
        .execute(pool).await.expect("assignment");
    (driver, route)
}

fn event(id: Uuid, tenant: Uuid, shipment: Uuid, date: chrono::NaiveDate) -> serde_json::Value {
    // As order-intake publishes it.
    serde_json::json!({
        "id": id,
        "source": "logisticos/order-intake",
        "event_type": "shipment.rescheduled",
        "tenant_id": tenant,
        "time": Utc::now(),
        "data": {"shipment_id": shipment, "preferred_date": date.to_string(),
                 "preferred_time_slot": "morning", "reason": "not home"}
    })
}

async fn send(f: &Fixture, days: i64) -> RescheduleOutcome {
    let date = Utc::now().date_naive() + Duration::days(days);
    handle_shipment_rescheduled(&f.repo, event(Uuid::new_v4(), f.tenant, f.shipment, date))
        .await
        .expect("handled")
}

fn offer(f: &Fixture) -> TaskOfferRow {
    TaskOfferRow {
        id: Uuid::new_v4(), tenant_id: f.tenant, shipment_id: f.shipment, queue_id: Uuid::new_v4(),
        status: "open".into(), wave: 1, expires_at: Utc::now() + Duration::seconds(30), claimed_by: None,
        merchant_name: "m".into(), delivery_category: "parcel".into(), weight_grams: 1,
        tracking_number: "t".into(), customer_name: "c".into(), pickup_address: "a".into(),
        delivery_address: "b".into(), cod_amount_cents: None,
        pickup_lat: None, pickup_lng: None, delivery_lat: None, delivery_lng: None,
    }
}

async fn swept(f: &Fixture) -> bool {
    f.repo.list_all_pending().await.expect("sweep").iter().any(|r| r.shipment_id == f.shipment)
}

macro_rules! db {
    () => {{
        let Some(url) = database_url() else { return };
        Scratch::create(&url).await
    }};
}

#[tokio::test]
async fn a_rescheduled_shipment_goes_back_to_the_queue_with_a_fresh_count() {
    let s = db!();
    let f = failed_delivery(&s.pool).await;
    assert!(matches!(send(&f, 0).await, RescheduleOutcome::Requeued { .. }));
    assert_eq!(queue_state(&s.pool, f.shipment).await, ("pending".into(), 0));
    assert!(swept(&f).await);
    assert!(f.repo.claim_for_dispatch(f.shipment).await.expect("claim"));
    s.drop_db().await;
}

#[tokio::test]
async fn nothing_dispatches_it_before_the_preferred_date() {
    let s = db!();
    let f = failed_delivery(&s.pool).await;
    send(&f, 3).await;

    assert_eq!(queue_state(&s.pool, f.shipment).await.0, "pending");
    assert!(!swept(&f).await, "sweep");
    assert!(f.repo.list_pending(f.tenant).await.expect("list").is_empty(), "driver came online");
    assert!(!f.repo.claim_for_dispatch(f.shipment).await.expect("claim"), "quick dispatch");
    assert!(
        f.repo.list_by_status(f.tenant, Some("pending")).await.expect("console")
            .iter().any(|r| r.not_before.is_some()),
        "ops still sees it"
    );

    let offer = offer(&f);
    let offers = PgTaskOfferRepository::new(s.pool.clone());
    let candidates = [OfferCandidateRow { driver_id: Uuid::new_v4(), payout_cents: None }];
    assert!(offers.create_offer(&offer, &candidates).await.is_err(), "gig offer");
    s.drop_db().await;
}

/// A gig courier who claimed seconds ago has no tasks and no route stops yet.
#[tokio::test]
async fn a_shipment_just_claimed_from_an_offer_is_left_alone() {
    let s = db!();
    let f = Fixture {
        repo: PgDispatchQueueRepository::new(s.pool.clone()),
        tenant: Uuid::new_v4(),
        shipment: Uuid::new_v4(),
    };
    queue_row(&s.pool, f.tenant, f.shipment, "pending").await;
    let driver = Uuid::new_v4();
    let offers = PgTaskOfferRepository::new(s.pool.clone());
    let offer = offer(&f);
    let candidates = [OfferCandidateRow { driver_id: driver, payout_cents: None }];
    offers.create_offer(&offer, &candidates).await.expect("offer");
    let claimed = offers.claim(offer.id, driver).await.expect("claim");
    assert!(matches!(claimed, ClaimOutcome::Won { .. }), "{claimed:?}");
    // Asked for after the claim, so the event is not simply out of date.
    sqlx::query("UPDATE dispatch.dispatch_queue SET dispatched_at = NOW() - INTERVAL '1 minute' WHERE shipment_id = $1")
        .bind(f.shipment).execute(&s.pool).await.expect("dispatched_at");

    assert_eq!(send(&f, 0).await, RescheduleOutcome::Active);
    assert_eq!(queue_state(&s.pool, f.shipment).await.0, "dispatched");
    s.drop_db().await;
}

#[tokio::test]
async fn a_shipment_a_driver_has_is_left_alone() {
    let s = db!();
    // A leg under way.
    let under_way = failed_delivery(&s.pool).await;
    let (driver, route) = assignment(&s.pool, &under_way, "accepted").await;
    task(&s.pool, under_way.tenant, driver, route, under_way.shipment, "delivery", "in_progress").await;
    assert_eq!(send(&under_way, 0).await, RescheduleOutcome::Active);
    assert_eq!(queue_state(&s.pool, under_way.shipment).await, ("dispatched".into(), 4));

    // Assigned, tasks not written yet.
    let just_assigned = failed_delivery(&s.pool).await;
    assignment(&s.pool, &just_assigned, "pending").await;
    assert_eq!(send(&just_assigned, 0).await, RescheduleOutcome::Active);
    s.drop_db().await;
}

#[tokio::test]
async fn the_leg_left_behind_by_a_failed_pickup_is_withdrawn() {
    let s = db!();
    let f = failed_delivery(&s.pool).await;
    sqlx::query(
        "UPDATE driver_ops.tasks SET status = CASE task_type WHEN 'pickup' THEN 'failed' ELSE 'pending' END
          WHERE shipment_id = $1",
    )
    .bind(f.shipment).execute(&s.pool).await.expect("failed pickup");
    assert!(matches!(send(&f, 0).await, RescheduleOutcome::Requeued { .. }));
    assert_eq!(task_statuses(&s.pool, f.shipment).await, ["failed", "cancelled"]);
    s.drop_db().await;
}

#[tokio::test]
async fn a_redelivered_event_changes_nothing() {
    let s = db!();
    let f = failed_delivery(&s.pool).await;
    let e = event(Uuid::new_v4(), f.tenant, f.shipment, Utc::now().date_naive());
    handle_shipment_rescheduled(&f.repo, e.clone()).await.expect("first");
    f.repo.record_failed_attempt(f.shipment, "no drivers").await.expect("attempt");
    assert_eq!(handle_shipment_rescheduled(&f.repo, e).await.expect("again"), RescheduleOutcome::Duplicate);
    assert_eq!(queue_state(&s.pool, f.shipment).await, ("pending".into(), 1));
    s.drop_db().await;
}

#[tokio::test]
async fn an_old_event_does_not_pull_back_what_was_dispatched_or_delivered_since() {
    let s = db!();
    let again = failed_delivery(&s.pool).await;
    let old = event(Uuid::new_v4(), again.tenant, again.shipment, Utc::now().date_naive());
    sqlx::query("UPDATE dispatch.dispatch_queue SET dispatched_at = NOW() + INTERVAL '1 minute' WHERE shipment_id = $1")
        .bind(again.shipment).execute(&s.pool).await.expect("dispatched since");
    assert_eq!(handle_shipment_rescheduled(&again.repo, old).await.expect("old"), RescheduleOutcome::Superseded);

    let delivered = failed_delivery(&s.pool).await;
    sqlx::query("UPDATE driver_ops.tasks SET status = 'completed' WHERE shipment_id = $1")
        .bind(delivered.shipment).execute(&s.pool).await.expect("delivered");
    assert_eq!(send(&delivered, 0).await, RescheduleOutcome::Delivered);

    // A date long gone is a backlog being replayed, not a request.
    let stale = failed_delivery(&s.pool).await;
    assert_eq!(send(&stale, -30).await, RescheduleOutcome::Superseded);
    assert_eq!(queue_state(&s.pool, stale.shipment).await.0, "dispatched");
    s.drop_db().await;
}

#[tokio::test]
async fn booked_cancelled_and_foreign_shipments_are_refused() {
    let s = db!();
    let booked = failed_delivery(&s.pool).await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET marketplace_booking_id = gen_random_uuid() WHERE shipment_id = $1")
        .bind(booked.shipment).execute(&s.pool).await.expect("book");
    assert_eq!(send(&booked, 0).await, RescheduleOutcome::Booked);

    let cancelled = failed_delivery(&s.pool).await;
    cancelled.repo.cancel_for_shipment(cancelled.tenant, cancelled.shipment).await.expect("cancel");
    assert_eq!(send(&cancelled, 0).await, RescheduleOutcome::Cancelled);

    let f = failed_delivery(&s.pool).await;
    let foreign = event(Uuid::new_v4(), Uuid::new_v4(), f.shipment, Utc::now().date_naive());
    assert_eq!(handle_shipment_rescheduled(&f.repo, foreign).await.expect("foreign"), RescheduleOutcome::NotQueued);
    assert_eq!(queue_state(&s.pool, f.shipment).await, ("dispatched".into(), 4));

    let unknown = event(Uuid::new_v4(), f.tenant, Uuid::new_v4(), Utc::now().date_naive());
    assert_eq!(handle_shipment_rescheduled(&f.repo, unknown).await.expect("unknown"), RescheduleOutcome::NotQueued);
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dispatch.dispatch_queue WHERE tenant_id = $1")
        .bind(f.tenant).fetch_one(&s.pool).await.expect("count");
    assert_eq!(rows, 1, "no row is invented from an event without addresses");
    s.drop_db().await;
}

#[tokio::test]
async fn an_unreadable_payload_is_dead_lettered_not_retried() {
    let s = db!();
    let repo = PgDispatchQueueRepository::new(s.pool.clone());
    let err = handle_shipment_rescheduled(&repo, serde_json::json!({"data": {"shipment_id": "nope"}}))
        .await
        .expect_err("bad payload");
    assert!(Permanent::is(&err), "{err:#}");
    s.drop_db().await;
}
