//! Proves, against a real database, that cancelling a dispatch takes the job
//! off the driver as well as putting it back in the queue, and that it does not
//! once the driver has the parcel.

mod support;

use std::sync::Arc;

use rdkafka::{
    consumer::{Consumer, StreamConsumer},
    mocking::MockCluster,
    ClientConfig, Message,
};
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_dispatch::application::commands::QuickDispatchCommand;
use logisticos_dispatch::application::services::DriverAssignmentService;
use logisticos_dispatch::domain::repositories::DriverAssignmentRepository;
use logisticos_dispatch::infrastructure::db::{
    CancelOutcome, DispatchQueueRepository, PgDispatchQueueRepository, PgDriverAssignmentRepository,
    PgDriverAvailabilityRepository, PgRouteRepository, ReleaseCause, ReleasedDriver,
};
use logisticos_events::{envelope::Event, payloads::JobDropped, producer::KafkaProducer, topics};
use logisticos_types::{DriverId, TenantId};
use support::*;

struct Job {
    tenant: Uuid,
    driver: Uuid,
    route: Uuid,
    assignment: Uuid,
    shipment: Uuid,
}

impl Job {
    fn released(&self) -> CancelOutcome {
        CancelOutcome::Released(vec![ReleasedDriver { driver_id: self.driver, route_id: self.route }])
    }
}

/// A quick-dispatched job: dispatched queue row, route with no stops, accepted
/// assignment. No tasks.
async fn job(pool: &PgPool) -> Job {
    let j = Job {
        tenant: Uuid::new_v4(),
        driver: Uuid::new_v4(),
        route: Uuid::new_v4(),
        assignment: Uuid::new_v4(),
        shipment: Uuid::new_v4(),
    };
    queue_row(pool, j.tenant, j.shipment, "dispatched").await;
    sqlx::query("INSERT INTO dispatch.routes (id, tenant_id, driver_id, vehicle_id, status) VALUES ($1,$2,$3,$4,'planned')")
        .bind(j.route).bind(j.tenant).bind(j.driver).bind(Uuid::nil())
        .execute(pool).await.expect("route");
    sqlx::query(
        "INSERT INTO dispatch.driver_assignments (id, tenant_id, driver_id, route_id, status, shipment_id, expected_tasks)
         VALUES ($1,$2,$3,$4,'accepted',$5,2)",
    )
    .bind(j.assignment).bind(j.tenant).bind(j.driver).bind(j.route).bind(j.shipment)
    .execute(pool).await.expect("assignment");
    j
}

async fn legs(pool: &PgPool, j: &Job, pickup: &str, delivery: &str) {
    task(pool, j.tenant, j.driver, j.route, j.shipment, "pickup", pickup).await;
    task(pool, j.tenant, j.driver, j.route, j.shipment, "delivery", delivery).await;
}

async fn cancel(pool: &PgPool, tenant: Uuid, shipment: Uuid) -> CancelOutcome {
    PgDispatchQueueRepository::new(pool.clone())
        .cancel_dispatch(shipment, tenant, ReleaseCause::Ops)
        .await
        .expect("cancel")
}

async fn assignment_state(pool: &PgPool, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, rejection_reason FROM dispatch.driver_assignments WHERE id = $1")
        .bind(id).fetch_one(pool).await.expect("assignment")
}

async fn route_status(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM dispatch.routes WHERE id = $1")
        .bind(id).fetch_one(pool).await.expect("route")
}

async fn drops(pool: &PgPool, shipment: Uuid) -> Vec<Uuid> {
    PgDispatchQueueRepository::new(pool.clone()).dropped_drivers(shipment).await.expect("drops")
}

fn service(pool: &PgPool, brokers: &str) -> DriverAssignmentService {
    DriverAssignmentService::new(
        Arc::new(PgRouteRepository::new(pool.clone())),
        Arc::new(PgDriverAssignmentRepository::new(pool.clone())),
        Arc::new(PgDriverAvailabilityRepository::new(pool.clone())),
        Arc::new(KafkaProducer::new(brokers).expect("producer")),
        None,
        Arc::new(PgDispatchQueueRepository::new(pool.clone())),
    )
}

macro_rules! db {
    () => {{
        let Some(url) = database_url() else { return };
        Scratch::create(&url).await
    }};
}

#[tokio::test]
async fn cancelling_takes_the_job_off_the_driver() {
    let s = db!();
    let j = job(&s.pool).await;
    legs(&s.pool, &j, "pending", "pending").await;
    sqlx::query(
        "INSERT INTO dispatch.route_stops (route_id, tenant_id, shipment_id, sequence, stop_type, address_line1, address_city, address_province)
         VALUES ($1,$2,$3,1,'delivery','a','b','c')",
    )
    .bind(j.route).bind(j.tenant).bind(j.shipment).execute(&s.pool).await.expect("stop");
    sqlx::query(
        "INSERT INTO dispatch.task_offers (tenant_id, shipment_id, queue_id, expires_at)
         VALUES ($1,$2,gen_random_uuid(),NOW() + INTERVAL '1 minute')",
    )
    .bind(j.tenant).bind(j.shipment).execute(&s.pool).await.expect("offer");

    assert_eq!(cancel(&s.pool, j.tenant, j.shipment).await, j.released());

    assert_eq!(task_statuses(&s.pool, j.shipment).await, ["cancelled", "cancelled"]);
    assert_eq!(assignment_state(&s.pool, j.assignment).await, ("cancelled".into(), Some("ops: released".into())));
    assert_eq!(route_status(&s.pool, j.route).await, "cancelled");
    let (stops, open_offers): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM dispatch.route_stops),
                (SELECT COUNT(*) FROM dispatch.task_offers WHERE status = 'open')",
    )
    .fetch_one(&s.pool).await.expect("counts");
    assert_eq!((stops, open_offers), (0, 0));
    let repo = PgDispatchQueueRepository::new(s.pool.clone());
    let row = repo.find_by_shipment(j.shipment).await.expect("read").expect("row");
    assert_eq!((row.status.as_str(), row.dispatched_at), ("pending", None));
    assert_eq!(row.last_dispatch_error.as_deref(), Some("manually cancelled by ops"));
    assert_eq!(drops(&s.pool, j.shipment).await, [j.driver], "the sweep passes them over");

    assert_eq!(cancel(&s.pool, j.tenant, j.shipment).await, CancelOutcome::NotDispatched);
    s.drop_db().await;
}

#[tokio::test]
async fn other_work_on_the_route_is_untouched() {
    let s = db!();
    let j = job(&s.pool).await;
    legs(&s.pool, &j, "pending", "pending").await;
    let other = Uuid::new_v4();
    queue_row(&s.pool, j.tenant, other, "dispatched").await;
    task(&s.pool, j.tenant, j.driver, j.route, other, "pickup", "completed").await;
    task(&s.pool, j.tenant, j.driver, j.route, other, "delivery", "pending").await;

    assert_eq!(cancel(&s.pool, j.tenant, j.shipment).await, j.released());

    assert_eq!(task_statuses(&s.pool, j.shipment).await, ["cancelled", "cancelled"]);
    assert_eq!(task_statuses(&s.pool, other).await, ["completed", "pending"]);
    assert_eq!(assignment_state(&s.pool, j.assignment).await, ("accepted".into(), None));
    assert_eq!(route_status(&s.pool, j.route).await, "planned");
    assert_eq!(queue_state(&s.pool, other).await.0, "dispatched");
    s.drop_db().await;
}

#[tokio::test]
async fn a_parcel_the_driver_has_cannot_be_cancelled() {
    let s = db!();
    for (pickup, delivery, want) in [
        (Some("completed"), Some("pending"), CancelOutcome::ParcelWithDriver),
        // The delivery leg has not arrived yet.
        (Some("completed"), None, CancelOutcome::ParcelWithDriver),
        (None, Some("in_progress"), CancelOutcome::ParcelWithDriver),
        (Some("completed"), Some("completed"), CancelOutcome::AlreadyDelivered),
    ] {
        let j = job(&s.pool).await;
        for (kind, status) in [("pickup", pickup), ("delivery", delivery)] {
            if let Some(status) = status {
                task(&s.pool, j.tenant, j.driver, j.route, j.shipment, kind, status).await;
            }
        }
        let before = task_statuses(&s.pool, j.shipment).await;

        assert_eq!(cancel(&s.pool, j.tenant, j.shipment).await, want, "{pickup:?} {delivery:?}");

        assert_eq!(task_statuses(&s.pool, j.shipment).await, before);
        assert_eq!(assignment_state(&s.pool, j.assignment).await, ("accepted".into(), None));
        assert_eq!(route_status(&s.pool, j.route).await, "planned");
        assert_eq!(queue_state(&s.pool, j.shipment).await.0, "dispatched");
        assert!(drops(&s.pool, j.shipment).await.is_empty());
    }
    s.drop_db().await;
}

#[tokio::test]
async fn another_tenants_shipment_is_not_found_and_not_touched() {
    let s = db!();
    let j = job(&s.pool).await;
    legs(&s.pool, &j, "pending", "pending").await;

    assert_eq!(cancel(&s.pool, Uuid::new_v4(), j.shipment).await, CancelOutcome::NotDispatched);

    assert_eq!(task_statuses(&s.pool, j.shipment).await, ["pending", "pending"]);
    assert_eq!(assignment_state(&s.pool, j.assignment).await.0, "accepted");
    assert_eq!(queue_state(&s.pool, j.shipment).await.0, "dispatched");
    s.drop_db().await;
}

#[tokio::test]
async fn a_pending_delivery_with_no_pickup_leg_is_the_operators_call() {
    let s = db!();
    let j = job(&s.pool).await;
    task(&s.pool, j.tenant, j.driver, j.route, j.shipment, "delivery", "pending").await;
    assert_eq!(cancel(&s.pool, j.tenant, j.shipment).await, j.released());
    assert_eq!(task_statuses(&s.pool, j.shipment).await, ["cancelled"]);
    s.drop_db().await;
}

#[tokio::test]
async fn tasks_left_behind_by_a_freed_assignment_are_cancelled() {
    let s = db!();
    let j = job(&s.pool).await;
    legs(&s.pool, &j, "pending", "pending").await;
    sqlx::query("UPDATE dispatch.driver_assignments SET status = 'cancelled' WHERE id = $1")
        .bind(j.assignment).execute(&s.pool).await.expect("freed");

    assert_eq!(cancel(&s.pool, j.tenant, j.shipment).await, j.released());

    assert_eq!(task_statuses(&s.pool, j.shipment).await, ["cancelled", "cancelled"]);
    assert_eq!(route_status(&s.pool, j.route).await, "cancelled");
    assert_eq!(drops(&s.pool, j.shipment).await, [j.driver]);
    s.drop_db().await;
}

#[tokio::test]
async fn a_pickup_completed_at_the_same_moment_wins() {
    let s = db!();
    let j = job(&s.pool).await;
    legs(&s.pool, &j, "in_progress", "pending").await;
    let mut driver = s.pool.begin().await.expect("tx");
    sqlx::query("UPDATE driver_ops.tasks SET status = 'completed' WHERE shipment_id = $1 AND task_type = 'pickup'")
        .bind(j.shipment).execute(&mut *driver).await.expect("complete");

    let ops = tokio::spawn({
        let (pool, tenant, shipment) = (s.pool.clone(), j.tenant, j.shipment);
        async move { cancel(&pool, tenant, shipment).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    driver.commit().await.expect("commit");

    assert_eq!(ops.await.expect("join"), CancelOutcome::ParcelWithDriver);
    assert_eq!(task_statuses(&s.pool, j.shipment).await, ["completed", "pending"]);
    assert_eq!(assignment_state(&s.pool, j.assignment).await.0, "accepted");
    s.drop_db().await;
}

/// delivery-experience needs the event; dispatch's own consumer of it must find
/// nothing left to do.
#[tokio::test]
async fn cancelling_announces_the_driver_who_was_taken_off() {
    let s = db!();
    let j = job(&s.pool).await;
    legs(&s.pool, &j, "pending", "pending").await;
    let cluster = MockCluster::new(1).expect("mock broker");
    cluster.create_topic(topics::JOB_DROPPED, 1, 1).expect("topic");
    let brokers = cluster.bootstrap_servers();

    let outcome = service(&s.pool, &brokers)
        .cancel_dispatch(&TenantId::from_uuid(j.tenant), j.shipment)
        .await
        .expect("cancel");
    assert_eq!(outcome, j.released());

    let consumer: StreamConsumer = ClientConfig::new()
        .set("bootstrap.servers", &brokers)
        .set("group.id", "t")
        .set("auto.offset.reset", "earliest")
        .create()
        .expect("consumer");
    consumer.subscribe(&[topics::JOB_DROPPED]).expect("subscribe");
    let message = tokio::time::timeout(std::time::Duration::from_secs(20), consumer.recv())
        .await
        .expect("published")
        .expect("received");
    let event: Event<JobDropped> = serde_json::from_slice(message.payload().expect("payload")).expect("event");
    let d = event.data;
    assert_eq!((d.driver_id, d.route_id, d.shipment_ids.clone()), (j.driver, j.route, vec![j.shipment]));
    assert_eq!((d.reason_code.as_str(), d.fee_cents), ("ops_cancelled", 0));

    let repo = PgDispatchQueueRepository::new(s.pool.clone());
    assert!(repo
        .requeue_after_drop(d.tenant_id, d.driver_id, d.route_id, &d.shipment_ids, d.dropped_at)
        .await
        .expect("replay")
        .is_empty());
    s.drop_db().await;
}

/// A pending row for a driver who may be named by hand.
async fn dispatchable(pool: &PgPool) -> (Uuid, Uuid, QuickDispatchCommand) {
    let (tenant, shipment, driver) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    queue_row(pool, tenant, shipment, "pending").await;
    (tenant, driver, QuickDispatchCommand { shipment_id: shipment, preferred_driver_id: Some(driver) })
}

#[tokio::test]
async fn a_person_can_still_assign_the_same_driver_after_cancelling() {
    let s = db!();
    let cluster = MockCluster::new(1).expect("mock broker");
    let service = service(&s.pool, &cluster.bootstrap_servers());
    let (tenant, driver, cmd) = dispatchable(&s.pool).await;
    let tenant = TenantId::from_uuid(tenant);
    let shipment = cmd.shipment_id;
    service.quick_dispatch(tenant.clone(), cmd).await.expect("dispatch");
    service.cancel_dispatch(&tenant, shipment).await.expect("cancel");

    let again = QuickDispatchCommand { shipment_id: shipment, preferred_driver_id: Some(driver) };
    let assignment = service.quick_dispatch(tenant, again).await.expect("assigned again");

    assert_eq!(assignment.driver_id.inner(), driver);
    s.drop_db().await;
}

#[tokio::test]
async fn a_dispatch_that_cannot_be_published_releases_the_driver() {
    let s = db!();
    let (tenant, driver, cmd) = dispatchable(&s.pool).await;
    let shipment = cmd.shipment_id;

    // No broker: the assignment is saved, then publishing fails.
    service(&s.pool, "127.0.0.1:1")
        .quick_dispatch(TenantId::from_uuid(tenant), cmd)
        .await
        .expect_err("publish fails");

    assert_eq!(queue_state(&s.pool, shipment).await.0, "pending");
    let (status, reason): (String, Option<String>) = sqlx::query_as(
        "SELECT status, rejection_reason FROM dispatch.driver_assignments WHERE driver_id = $1",
    )
    .bind(driver).fetch_one(&s.pool).await.expect("assignment");
    assert_eq!((status.as_str(), reason.as_deref()), ("cancelled", Some("dispatch failed: released")));
    assert!(drops(&s.pool, shipment).await.is_empty(), "the driver did nothing");
    s.drop_db().await;
}

#[tokio::test]
async fn cancelling_a_drivers_assignment_stays_inside_the_tenant() {
    let s = db!();
    let j = job(&s.pool).await;
    let repo = PgDriverAssignmentRepository::new(s.pool.clone());
    let driver = DriverId::from_uuid(j.driver);

    assert!(!repo.cancel_active_for_driver(Uuid::new_v4(), &driver).await.expect("other tenant"));
    assert_eq!(assignment_state(&s.pool, j.assignment).await.0, "accepted");

    assert!(repo.cancel_active_for_driver(j.tenant, &driver).await.expect("own tenant"));
    assert_eq!(assignment_state(&s.pool, j.assignment).await.0, "cancelled");
    assert!(!repo.cancel_active_for_driver(j.tenant, &driver).await.expect("repeat"));
    s.drop_db().await;
}
