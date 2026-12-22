//! Proves, against a real database, that an assignment nobody answered gives
//! its shipment back to the queue, and that one a driver is working does not.

mod support;

use sqlx::PgPool;
use uuid::Uuid;

use logisticos_dispatch::domain::repositories::DriverAssignmentRepository;
use logisticos_dispatch::infrastructure::db::{
    clean_up_unanswered, release_orphaned_assignments, DispatchQueueRepository, PgDispatchQueueRepository,
    PgDriverAssignmentRepository,
};
use support::*;

struct Job {
    tenant: Uuid,
    driver: Uuid,
    route: Uuid,
    assignment: Uuid,
    shipment: Uuid,
}

/// A quick-dispatched job `age` minutes old: dispatched queue row, route with
/// no stops, pending assignment. No tasks.
async fn job(pool: &PgPool, age: i32) -> Job {
    let j = Job {
        tenant: Uuid::new_v4(),
        driver: Uuid::new_v4(),
        route: Uuid::new_v4(),
        assignment: Uuid::new_v4(),
        shipment: Uuid::new_v4(),
    };
    queue_row(pool, j.tenant, j.shipment, "dispatched").await;
    // Collected from the merchant: the job has a pickup leg.
    sqlx::query("UPDATE dispatch.dispatch_queue SET origin_address_line1 = 'o' WHERE shipment_id = $1")
        .bind(j.shipment)
        .execute(pool)
        .await
        .expect("origin");
    sqlx::query("INSERT INTO dispatch.routes (id, tenant_id, driver_id, vehicle_id, status) VALUES ($1,$2,$3,$4,'planned')")
        .bind(j.route)
        .bind(j.tenant)
        .bind(j.driver)
        .bind(Uuid::nil())
        .execute(pool)
        .await
        .expect("route");
    sqlx::query(
        "INSERT INTO dispatch.driver_assignments (id, tenant_id, driver_id, route_id, status, assigned_at, shipment_id)
         VALUES ($1,$2,$3,$4,'pending', NOW() - INTERVAL '1 minute' * $5, $6)",
    )
    .bind(j.assignment)
    .bind(j.tenant)
    .bind(j.driver)
    .bind(j.route)
    .bind(age)
    .bind(j.shipment)
    .execute(pool)
    .await
    .expect("assignment");
    j
}

async fn legs(pool: &PgPool, j: &Job, pickup: &str, delivery: &str) {
    task(pool, j.tenant, j.driver, j.route, j.shipment, "pickup", pickup).await;
    task(pool, j.tenant, j.driver, j.route, j.shipment, "delivery", delivery).await;
}

async fn assignment_status(pool: &PgPool, j: &Job) -> String {
    sqlx::query_scalar("SELECT status FROM dispatch.driver_assignments WHERE id = $1")
        .bind(j.assignment)
        .fetch_one(pool)
        .await
        .expect("assignment")
}

macro_rules! db {
    () => {{
        let Some(url) = database_url() else { return };
        Scratch::create(&url).await
    }};
}

/// Drivers start jobs without ever answering the assignment, often hours later.
/// Unless told otherwise the cleanup only frees the driver for new work.
#[tokio::test]
async fn by_default_an_unanswered_job_stays_with_its_driver() {
    let s = db!();
    let j = job(&s.pool, 45).await;
    legs(&s.pool, &j, "pending", "pending").await;

    let released = clean_up_unanswered(&s.pool, 30, false).await.expect("cleanup");

    assert!(released.is_empty(), "nothing to announce");
    assert_eq!(assignment_status(&s.pool, &j).await, "cancelled", "the driver can be given other work");
    assert_eq!(queue_state(&s.pool, j.shipment).await, ("dispatched".into(), 0));
    assert_eq!(task_statuses(&s.pool, j.shipment).await, ["pending", "pending"]);
    s.drop_db().await;
}

#[tokio::test]
async fn an_answered_or_recent_assignment_is_not_cleaned_up() {
    let s = db!();
    let recent = job(&s.pool, 5).await;
    let answered = job(&s.pool, 45).await;
    sqlx::query("UPDATE dispatch.driver_assignments SET status = 'accepted', accepted_at = NOW() WHERE id = $1")
        .bind(answered.assignment).execute(&s.pool).await.expect("accept");
    clean_up_unanswered(&s.pool, 30, false).await.expect("cleanup");
    assert_eq!(assignment_status(&s.pool, &recent).await, "pending");
    assert_eq!(assignment_status(&s.pool, &answered).await, "accepted");
    s.drop_db().await;
}

#[tokio::test]
async fn an_unanswered_assignment_releases_queue_row_tasks_and_route() {
    let s = db!();
    let j = job(&s.pool, 45).await;
    legs(&s.pool, &j, "pending", "pending").await;

    let released = clean_up_unanswered(&s.pool, 30, true).await.expect("release");

    assert_eq!(released.len(), 1);
    assert_eq!(released[0].requeued, vec![j.shipment]);
    assert_eq!(assignment_status(&s.pool, &j).await, "cancelled");
    assert_eq!(queue_state(&s.pool, j.shipment).await, ("pending".into(), 1), "the attempt is counted");
    assert_eq!(task_statuses(&s.pool, j.shipment).await, ["cancelled", "cancelled"]);
    let route: String = sqlx::query_scalar("SELECT status FROM dispatch.routes WHERE id = $1")
        .bind(j.route).fetch_one(&s.pool).await.expect("route");
    assert_eq!(route, "cancelled");

    let repo = PgDispatchQueueRepository::new(s.pool.clone());
    assert!(repo.list_all_pending().await.expect("sweep").iter().any(|r| r.shipment_id == j.shipment));
    assert_eq!(repo.dropped_drivers(j.shipment).await.expect("drops"), vec![j.driver], "not handed straight back");
    s.drop_db().await;
}

#[tokio::test]
async fn an_assignment_whose_tasks_never_arrived_is_still_released() {
    let s = db!();
    let j = job(&s.pool, 45).await;
    let released = release_orphaned_assignments(&s.pool, 30).await.expect("release");
    assert_eq!(released[0].requeued, vec![j.shipment]);
    assert_eq!(queue_state(&s.pool, j.shipment).await.0, "pending");
    s.drop_db().await;
}

#[tokio::test]
async fn every_shipment_of_a_multi_stop_route_is_released() {
    let s = db!();
    let j = job(&s.pool, 45).await;
    let second = Uuid::new_v4();
    queue_row(&s.pool, j.tenant, second, "dispatched").await;
    legs(&s.pool, &j, "pending", "pending").await;
    task(&s.pool, j.tenant, j.driver, j.route, second, "pickup", "pending").await;
    task(&s.pool, j.tenant, j.driver, j.route, second, "delivery", "pending").await;

    let released = release_orphaned_assignments(&s.pool, 30).await.expect("release");

    let mut got = released[0].requeued.clone();
    got.sort();
    let mut want = vec![j.shipment, second];
    want.sort();
    assert_eq!(got, want);
    assert_eq!(task_statuses(&s.pool, second).await, ["cancelled", "cancelled"]);
    s.drop_db().await;
}

#[tokio::test]
async fn a_young_assignment_is_left_alone() {
    let s = db!();
    let j = job(&s.pool, 5).await;
    assert!(release_orphaned_assignments(&s.pool, 30).await.expect("release").is_empty());
    assert_eq!(assignment_status(&s.pool, &j).await, "pending");
    s.drop_db().await;
}

#[tokio::test]
async fn a_driver_already_working_the_job_keeps_it() {
    let s = db!();
    let started = job(&s.pool, 45).await;
    legs(&s.pool, &started, "in_progress", "pending").await;
    let collected = job(&s.pool, 45).await;
    legs(&s.pool, &collected, "completed", "pending").await;

    assert!(release_orphaned_assignments(&s.pool, 30).await.expect("release").is_empty());

    for j in [&started, &collected] {
        assert_eq!(assignment_status(&s.pool, j).await, "pending");
        assert_eq!(queue_state(&s.pool, j.shipment).await, ("dispatched".into(), 0));
        assert!(task_statuses(&s.pool, j.shipment).await.contains(&"pending".to_string()));
    }
    s.drop_db().await;
}

#[tokio::test]
async fn a_load_that_may_already_be_aboard_is_left_for_ops() {
    let s = db!();
    // A delivery with no pickup leg: the goods came from the hub.
    let j = job(&s.pool, 45).await;
    task(&s.pool, j.tenant, j.driver, j.route, j.shipment, "delivery", "pending").await;

    assert!(release_orphaned_assignments(&s.pool, 30).await.expect("release").is_empty());

    assert_eq!(assignment_status(&s.pool, &j).await, "pending");
    assert_eq!(queue_state(&s.pool, j.shipment).await, ("dispatched".into(), 0));
    assert_eq!(task_statuses(&s.pool, j.shipment).await, ["pending"]);
    let note: Option<String> = sqlx::query_scalar("SELECT last_dispatch_error FROM dispatch.dispatch_queue WHERE shipment_id = $1")
        .bind(j.shipment).fetch_one(&s.pool).await.expect("note");
    assert!(note.expect("ops can see why").contains("may hold the parcel"));
    s.drop_db().await;
}

#[tokio::test]
async fn a_delivery_only_job_whose_task_has_not_arrived_is_left_for_ops() {
    let s = db!();
    let j = job(&s.pool, 45).await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET origin_address_line1 = '' WHERE shipment_id = $1")
        .bind(j.shipment).execute(&s.pool).await.expect("hub load");

    assert!(release_orphaned_assignments(&s.pool, 30).await.expect("release").is_empty());

    assert_eq!(assignment_status(&s.pool, &j).await, "pending");
    assert_eq!(queue_state(&s.pool, j.shipment).await, ("dispatched".into(), 0));
    s.drop_db().await;
}

#[tokio::test]
async fn only_a_released_assignment_is_marked_as_released() {
    let s = db!();
    let released = job(&s.pool, 45).await;
    let home = job(&s.pool, 45).await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET service_type = 'home_move' WHERE shipment_id = $1")
        .bind(home.shipment).execute(&s.pool).await.expect("mark home");
    release_orphaned_assignments(&s.pool, 30).await.expect("release");

    // driver-ops reads this to refuse a task that arrives after the release.
    for (j, want) in [(&released, "orphaned: released"), (&home, "orphaned: pending > stale threshold")] {
        let reason: String = sqlx::query_scalar("SELECT rejection_reason FROM dispatch.driver_assignments WHERE id = $1")
            .bind(j.assignment).fetch_one(&s.pool).await.expect("reason");
        assert_eq!(reason, want);
    }
    s.drop_db().await;
}

#[tokio::test]
async fn finished_work_frees_the_driver_without_requeueing() {
    let s = db!();
    let j = job(&s.pool, 45).await;
    legs(&s.pool, &j, "completed", "completed").await;
    let released = release_orphaned_assignments(&s.pool, 30).await.expect("release");
    assert!(released[0].requeued.is_empty());
    assert_eq!(assignment_status(&s.pool, &j).await, "cancelled");
    assert_eq!(queue_state(&s.pool, j.shipment).await.0, "dispatched");
    s.drop_db().await;
}

#[tokio::test]
async fn truck_bookings_and_home_moves_are_not_put_in_the_ordinary_queue() {
    let s = db!();
    let truck = job(&s.pool, 45).await;
    legs(&s.pool, &truck, "pending", "pending").await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET marketplace_booking_id = gen_random_uuid(), marketplace_assignment_id = $2 WHERE shipment_id = $1")
        .bind(truck.shipment).bind(truck.assignment).execute(&s.pool).await.expect("mark truck");
    let home = job(&s.pool, 45).await;
    legs(&s.pool, &home, "pending", "pending").await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET service_type = 'home_move' WHERE shipment_id = $1")
        .bind(home.shipment).execute(&s.pool).await.expect("mark home");

    let released = release_orphaned_assignments(&s.pool, 30).await.expect("release");

    assert!(released.iter().all(|r| r.requeued.is_empty()));
    for j in [&truck, &home] {
        assert_eq!(queue_state(&s.pool, j.shipment).await, ("dispatched".into(), 0));
        assert_eq!(task_statuses(&s.pool, j.shipment).await, ["pending", "pending"]);
    }
    s.drop_db().await;
}

#[tokio::test]
async fn a_shipment_since_dispatched_again_is_not_pulled_back() {
    let s = db!();
    // The old assignment's dispatch failed half way; another driver has it now.
    let j = job(&s.pool, 45).await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET dispatched_at = NOW() - INTERVAL '10 minutes' WHERE shipment_id = $1")
        .bind(j.shipment).execute(&s.pool).await.expect("redispatched");
    let other = Uuid::new_v4();
    task(&s.pool, j.tenant, other, Uuid::new_v4(), j.shipment, "delivery", "pending").await;
    task(&s.pool, j.tenant, j.driver, j.route, j.shipment, "pickup", "pending").await;

    let released = release_orphaned_assignments(&s.pool, 30).await.expect("release");

    assert!(released[0].requeued.is_empty());
    assert_eq!(queue_state(&s.pool, j.shipment).await, ("dispatched".into(), 0));
    assert_eq!(
        task_statuses(&s.pool, j.shipment).await,
        ["cancelled", "pending"],
        "only the stale route's leg is withdrawn"
    );
    s.drop_db().await;
}

#[tokio::test]
async fn two_instances_release_a_shipment_once() {
    let s = db!();
    let mut jobs = Vec::new();
    for _ in 0..10 {
        let j = job(&s.pool, 45).await;
        legs(&s.pool, &j, "pending", "pending").await;
        jobs.push(j);
    }
    let (a, b) = tokio::join!(
        release_orphaned_assignments(&s.pool, 30),
        release_orphaned_assignments(&s.pool, 30),
    );
    assert_eq!(a.expect("a").len() + b.expect("b").len(), 10);
    for j in &jobs {
        assert_eq!(queue_state(&s.pool, j.shipment).await, ("pending".into(), 1));
    }
    s.drop_db().await;
}

#[tokio::test]
async fn a_driver_accepting_at_the_same_moment_wins() {
    let s = db!();
    let j = job(&s.pool, 45).await;
    legs(&s.pool, &j, "pending", "pending").await;
    // The accept holds the row; the cleanup must neither wait it out and
    // cancel anyway, nor block.
    let mut accept = s.pool.begin().await.expect("tx");
    sqlx::query("UPDATE dispatch.driver_assignments SET status = 'accepted', accepted_at = NOW() WHERE id = $1")
        .bind(j.assignment).execute(&mut *accept).await.expect("accept");

    let released = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        release_orphaned_assignments(&s.pool, 30),
    )
    .await;
    accept.commit().await.expect("commit");

    assert!(released.expect("did not block").expect("release").is_empty());
    assert_eq!(assignment_status(&s.pool, &j).await, "accepted");
    assert_eq!(queue_state(&s.pool, j.shipment).await.0, "dispatched");
    s.drop_db().await;
}

#[tokio::test]
async fn an_accept_that_arrives_after_the_release_is_refused() {
    let s = db!();
    let j = job(&s.pool, 45).await;
    let repo = PgDriverAssignmentRepository::new(s.pool.clone());
    let mut stale = repo.find_by_id(j.assignment).await.expect("read").expect("row");
    release_orphaned_assignments(&s.pool, 30).await.expect("release");

    stale.accept().expect("pending when read");
    assert!(repo.save(&stale).await.is_err(), "a stale accept must not revive the assignment");
    assert_eq!(assignment_status(&s.pool, &j).await, "cancelled");
    s.drop_db().await;
}
