//! Proves, against a real database, that dispatch's other consumers apply an
//! event once when it is retried or delivered again.

mod support;

use std::sync::Arc;

use chrono::Utc;
use rdkafka::mocking::MockCluster;
use rdkafka::producer::DefaultProducerContext;
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_dispatch::application::services::{DriverAssignmentService, OfferService};
use logisticos_dispatch::infrastructure::db::{
    PgDispatchQueueRepository, PgDriverAssignmentRepository, PgDriverAvailabilityRepository,
    PgDriverProfilesRepository, PgRouteRepository, PgTaskOfferRepository,
};
use logisticos_dispatch::infrastructure::messaging::driver_available_consumer::handle_driver_available;
use logisticos_dispatch::infrastructure::messaging::job_dropped_consumer::handle_job_dropped;
use logisticos_dispatch::infrastructure::messaging::shipment_cancelled_consumer::handle_shipment_cancelled;
use logisticos_dispatch::infrastructure::messaging::task_outcome_consumer::handle_task_outcome;
use logisticos_dispatch::infrastructure::messaging::user_consumer::handle_user_created;
use logisticos_events::envelope::Event;
use logisticos_events::payloads::{DriverAvailable, JobDropped, UserCreated};
use logisticos_events::producer::KafkaProducer;
use logisticos_events::retry::Permanent;
use support::*;

struct Env {
    _cluster: MockCluster<'static, DefaultProducerContext>,
    pool: PgPool,
    repo: Arc<PgDispatchQueueRepository>,
    assignments: PgDriverAssignmentRepository,
    dispatch: DriverAssignmentService,
    offers: OfferService,
    tenant: Uuid,
}

fn env(pool: &PgPool) -> Env {
    let cluster = MockCluster::new(1).expect("mock cluster");
    let kafka = Arc::new(KafkaProducer::new(&cluster.bootstrap_servers()).expect("producer"));
    let repo = Arc::new(PgDispatchQueueRepository::new(pool.clone()));
    let avail = Arc::new(PgDriverAvailabilityRepository::new(pool.clone()));
    let dispatch = DriverAssignmentService::new(
        Arc::new(PgRouteRepository::new(pool.clone())),
        Arc::new(PgDriverAssignmentRepository::new(pool.clone())),
        avail.clone(),
        kafka.clone(),
        None,
        repo.clone(),
    );
    let offers = OfferService::new(
        Arc::new(PgTaskOfferRepository::new(pool.clone())),
        repo.clone(),
        avail,
        kafka,
        None,
    );
    Env {
        _cluster: cluster,
        pool: pool.clone(),
        repo,
        assignments: PgDriverAssignmentRepository::new(pool.clone()),
        dispatch,
        offers,
        tenant: Uuid::new_v4(),
    }
}

impl Env {
    /// A driver, a route and an accepted assignment for one shipment.
    async fn job(&self, shipment: Uuid) -> (Uuid, Uuid) {
        let (driver, route) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO dispatch.routes (id, tenant_id, driver_id, vehicle_id, status) VALUES ($1,$2,$3,$4,'in_progress')")
            .bind(route).bind(self.tenant).bind(driver).bind(Uuid::nil())
            .execute(&self.pool).await.expect("route");
        sqlx::query("INSERT INTO dispatch.driver_assignments (tenant_id, driver_id, route_id, status, shipment_id, expected_tasks) VALUES ($1,$2,$3,'accepted',$4,1)")
            .bind(self.tenant).bind(driver).bind(route).bind(shipment)
            .execute(&self.pool).await.expect("assignment");
        (driver, route)
    }

    fn event<T: serde::Serialize>(&self, event_type: &str, data: T) -> serde_json::Value {
        serde_json::to_value(Event::new("test", event_type, self.tenant, data)).expect("event")
    }

    async fn scalar(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(&self.pool).await.expect("count")
    }

    async fn run(&self, sql: &str) {
        sqlx::query(sql).execute(&self.pool).await.expect(sql);
    }

    /// The first insert or update on `table` fails, as a database blip would.
    async fn fail_once(&self, when: &str, table: &str) {
        self.run("CREATE SEQUENCE public.boom").await;
        self.run(
            "CREATE FUNCTION public.boom() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                 IF nextval('public.boom') = 1 THEN RAISE EXCEPTION 'injected failure'; END IF;
                 RETURN NEW; END $$",
        )
        .await;
        self.run(&format!("CREATE TRIGGER boom BEFORE {when} ON {table} FOR EACH ROW EXECUTE FUNCTION public.boom()"))
            .await;
    }
}

fn transient<T: std::fmt::Debug>(r: anyhow::Result<T>) {
    let e = r.expect_err("must fail so it is retried");
    assert!(!Permanent::is(&e), "retryable: {e:#}");
}

fn permanent<T: std::fmt::Debug>(r: anyhow::Result<T>) {
    let e = r.expect_err("malformed");
    assert!(Permanent::is(&e), "permanent: {e:#}");
}

macro_rules! db {
    () => {{
        let Some(url) = database_url() else { return };
        Scratch::create(&url).await
    }};
}

#[tokio::test]
async fn a_cancellation_applies_once() {
    let s = db!();
    let e = env(&s.pool);
    let shipment = Uuid::new_v4();
    queue_row(&s.pool, e.tenant, shipment, "pending").await;
    let event = e.event("shipment.cancelled", serde_json::json!({"shipment_id": shipment}));
    e.fail_once("INSERT", "dispatch.shipment_cancellations").await;

    transient(handle_shipment_cancelled(event.clone(), &e.repo, &e.offers).await);
    handle_shipment_cancelled(event.clone(), &e.repo, &e.offers).await.expect("retry");
    handle_shipment_cancelled(event, &e.repo, &e.offers).await.expect("again");

    assert_eq!(queue_state(&s.pool, shipment).await.0, "cancelled");
    assert_eq!(e.scalar("SELECT COUNT(*) FROM dispatch.shipment_cancellations").await, 1);
    permanent(handle_shipment_cancelled(serde_json::json!({"data": {}}), &e.repo, &e.offers).await);
    s.drop_db().await;
}

fn dropped(e: &Env, driver: Uuid, route: Uuid, shipment: Uuid) -> serde_json::Value {
    e.event("job.dropped", JobDropped {
        tenant_id: e.tenant,
        driver_id: driver,
        route_id: route,
        shipment_ids: vec![shipment],
        reason_code: "vehicle".into(),
        fee_cents: 0,
        dropped_at: Utc::now() - chrono::Duration::minutes(10),
    })
}

#[tokio::test]
async fn a_drop_applies_once() {
    let s = db!();
    let e = env(&s.pool);
    let shipment = Uuid::new_v4();
    queue_row(&s.pool, e.tenant, shipment, "dispatched").await;
    let (driver, route) = e.job(shipment).await;
    let event = dropped(&e, driver, route, shipment);
    e.fail_once("INSERT", "dispatch.shipment_drops").await;

    transient(handle_job_dropped(event.clone(), &e.repo, &e.offers).await);
    handle_job_dropped(event.clone(), &e.repo, &e.offers).await.expect("retry");
    assert_eq!(queue_state(&s.pool, shipment).await.0, "pending");
    // Given to another driver since.
    e.run("UPDATE dispatch.dispatch_queue SET status = 'dispatched', dispatched_at = NOW()").await;
    handle_job_dropped(event, &e.repo, &e.offers).await.expect("again");

    assert_eq!(queue_state(&s.pool, shipment).await.0, "dispatched");
    assert_eq!(e.scalar("SELECT COUNT(*) FROM dispatch.shipment_drops").await, 1);
    permanent(handle_job_dropped(serde_json::json!({"data": {}}), &e.repo, &e.offers).await);
    s.drop_db().await;
}

#[tokio::test]
async fn a_drop_replayed_after_a_new_dispatch_leaves_the_new_driver_the_job() {
    let s = db!();
    let e = env(&s.pool);
    let shipment = Uuid::new_v4();
    queue_row(&s.pool, e.tenant, shipment, "dispatched").await;
    let (driver, route) = e.job(shipment).await;
    // Never applied the first time, and dispatched again since it happened.
    e.run("UPDATE dispatch.dispatch_queue SET dispatched_at = NOW()").await;

    handle_job_dropped(dropped(&e, driver, route, shipment), &e.repo, &e.offers).await.expect("late replay");

    assert_eq!(queue_state(&s.pool, shipment).await.0, "dispatched");
    s.drop_db().await;
}

#[tokio::test]
async fn a_task_outcome_closes_the_assignment_once() {
    let s = db!();
    let e = env(&s.pool);
    let shipment = Uuid::new_v4();
    let (driver, route) = e.job(shipment).await;
    task(&s.pool, e.tenant, driver, route, shipment, "delivery", "completed").await;
    let event = e.event("delivery.completed", serde_json::json!({"shipment_id": shipment}));
    e.fail_once("UPDATE", "dispatch.driver_assignments").await;

    transient(handle_task_outcome(event.clone(), &e.assignments, true).await);
    assert!(handle_task_outcome(event.clone(), &e.assignments, true).await.expect("retry"));
    assert!(!handle_task_outcome(event, &e.assignments, true).await.expect("again"));

    permanent(handle_task_outcome(serde_json::json!({}), &e.assignments, true).await);
    assert!(!handle_task_outcome(serde_json::json!({}), &e.assignments, false).await.expect("flag off"));
    s.drop_db().await;
}

#[tokio::test]
async fn driver_available_assigns_once() {
    let s = db!();
    let e = env(&s.pool);
    let shipment = Uuid::new_v4();
    queue_row(&s.pool, e.tenant, shipment, "pending").await;
    e.run("UPDATE dispatch.dispatch_queue SET origin_lat = 14.5, origin_lng = 121.0").await;
    let driver = Uuid::new_v4();
    sqlx::query("INSERT INTO driver_ops.drivers (id, user_id, tenant_id, first_name, last_name, phone, status) VALUES ($1,$1,$2,'D','','','available')")
        .bind(driver).bind(e.tenant).execute(&s.pool).await.expect("driver");
    let event = e.event("driver.available", DriverAvailable {
        driver_id: driver, tenant_id: e.tenant, available_at: Utc::now().to_rfc3339(),
    });

    e.run("ALTER TABLE dispatch.dispatch_queue RENAME TO queue_away").await;
    transient(handle_driver_available(event.clone(), &*e.repo, &e.dispatch).await);
    e.run("ALTER TABLE dispatch.queue_away RENAME TO dispatch_queue").await;
    handle_driver_available(event.clone(), &*e.repo, &e.dispatch).await.expect("retry");
    handle_driver_available(event, &*e.repo, &e.dispatch).await.expect("again");

    assert_eq!(e.scalar("SELECT COUNT(*) FROM dispatch.driver_assignments").await, 1);
    assert_eq!(queue_state(&s.pool, shipment).await, ("dispatched".into(), 0));
    permanent(handle_driver_available(serde_json::json!({"data": {}}), &*e.repo, &e.dispatch).await);
    s.drop_db().await;
}

#[tokio::test]
async fn a_driver_profile_is_cached_once() {
    let s = db!();
    let e = env(&s.pool);
    let repo = PgDriverProfilesRepository::new(s.pool.clone());
    let event = e.event("user.created", UserCreated {
        user_id: Uuid::new_v4(), tenant_id: e.tenant, email: "d@example.test".into(), roles: vec!["driver".into()],
    });
    e.fail_once("INSERT", "dispatch.driver_profiles").await;

    transient(handle_user_created(event.clone(), &repo).await);
    handle_user_created(event.clone(), &repo).await.expect("retry");
    handle_user_created(event, &repo).await.expect("again");

    assert_eq!(e.scalar("SELECT COUNT(*) FROM dispatch.driver_profiles").await, 1);
    permanent(handle_user_created(serde_json::json!({"data": {}}), &repo).await);
    s.drop_db().await;
}
