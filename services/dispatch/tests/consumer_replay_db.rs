//! Proves, against a real database, that `shipment.created` and
//! `hub.shipment.dispatch_requested` can be run again: after a failure, on a
//! redelivery, or replayed from the dead-letter topic days later.

mod support;

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::mocking::MockCluster;
use rdkafka::producer::DefaultProducerContext;
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_dispatch::application::services::{DriverAssignmentService, OfferService};
use logisticos_dispatch::infrastructure::db::{
    HomeRepo, PgDispatchQueueRepository, PgDriverAssignmentRepository,
    PgDriverAvailabilityRepository, PgRouteRepository, PgTaskOfferRepository,
};
use logisticos_dispatch::infrastructure::messaging::hub_dispatch_consumer::handle_hub_dispatch;
use logisticos_dispatch::infrastructure::messaging::shipment_consumer::handle_shipment_created;
use logisticos_events::envelope::Event;
use logisticos_events::payloads::{HubDispatchRequested, ShipmentCreated};
use logisticos_events::producer::KafkaProducer;
use logisticos_events::retry::Permanent;
use logisticos_events::topics;
use support::*;

struct Env {
    cluster: MockCluster<'static, DefaultProducerContext>,
    pool: PgPool,
    repo: Arc<PgDispatchQueueRepository>,
    dispatch: DriverAssignmentService,
    offers: OfferService,
    home: HomeRepo,
    kafka: Arc<KafkaProducer>,
    tenant: Uuid,
}

fn env(pool: &PgPool) -> Env {
    let cluster = MockCluster::new(1).expect("mock cluster");
    cluster
        .create_topic(topics::HUB_CARRIER_BOOKING_REQUESTED, 1, 1)
        .expect("topic");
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
        kafka.clone(),
        None,
    )
    .with_home(Arc::new(HomeRepo::new(pool.clone())));
    Env {
        cluster,
        pool: pool.clone(),
        repo,
        dispatch,
        offers,
        home: HomeRepo::new(pool.clone()),
        kafka,
        tenant: Uuid::new_v4(),
    }
}

impl Env {
    async fn created(&self, json: serde_json::Value) -> anyhow::Result<()> {
        handle_shipment_created(json, &self.repo, &self.dispatch, &self.offers, false, &self.home).await
    }

    async fn hub(&self, json: serde_json::Value) -> anyhow::Result<()> {
        handle_hub_dispatch(json, &self.repo, &self.dispatch, &self.kafka).await
    }

    /// Carrier booking requests that reached the broker.
    fn carrier_requests(&self) -> i64 {
        let consumer: BaseConsumer = rdkafka::ClientConfig::new()
            .set("bootstrap.servers", self.cluster.bootstrap_servers())
            .set("group.id", "count")
            .create()
            .expect("consumer");
        let (low, high) = consumer
            .fetch_watermarks(topics::HUB_CARRIER_BOOKING_REQUESTED, 0, Duration::from_secs(10))
            .expect("watermarks");
        high - low
    }

    async fn driver(&self) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO driver_ops.drivers (id, user_id, tenant_id, first_name, last_name, phone, status)
             VALUES ($1, $1, $2, 'D', '', '', 'available')",
        )
        .bind(id)
        .bind(self.tenant)
        .execute(&self.pool)
        .await
        .expect("driver");
        id
    }

    async fn count(&self, sql: &str, shipment: Uuid) -> i64 {
        sqlx::query_scalar(sql).bind(shipment).fetch_one(&self.pool).await.expect("count")
    }

    async fn assignments(&self, shipment: Uuid) -> i64 {
        self.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE shipment_id = $1", shipment).await
    }

    async fn offer_count(&self, shipment: Uuid) -> i64 {
        self.count("SELECT COUNT(*) FROM dispatch.task_offers WHERE shipment_id = $1", shipment).await
    }

    async fn rows(&self, shipment: Uuid) -> i64 {
        self.count("SELECT COUNT(*) FROM dispatch.dispatch_queue WHERE shipment_id = $1", shipment).await
    }

    /// A pending row dispatch can act on (it has coordinates).
    async fn pending_row(&self, shipment: Uuid) {
        queue_row(&self.pool, self.tenant, shipment, "pending").await;
        self.set(shipment, "origin_lat = 14.5, origin_lng = 121.0").await;
    }

    async fn set(&self, shipment: Uuid, assignments: &str) {
        sqlx::query(&format!("UPDATE dispatch.dispatch_queue SET {assignments} WHERE shipment_id = $1"))
            .bind(shipment)
            .execute(&self.pool)
            .await
            .expect("set");
    }

    async fn assignment(&self, shipment: Uuid, status: &str) {
        let (driver, route) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO dispatch.routes (id, tenant_id, driver_id, vehicle_id) VALUES ($1,$2,$3,$4)")
            .bind(route).bind(self.tenant).bind(driver).bind(Uuid::nil())
            .execute(&self.pool).await.expect("route");
        sqlx::query("INSERT INTO dispatch.driver_assignments (tenant_id, driver_id, route_id, status, shipment_id) VALUES ($1,$2,$3,$4,$5)")
            .bind(self.tenant).bind(driver).bind(route).bind(status).bind(shipment)
            .execute(&self.pool).await.expect("assignment");
    }

    fn created_event(&self, shipment: Uuid, auto_dispatch: bool) -> serde_json::Value {
        let data: ShipmentCreated = serde_json::from_value(serde_json::json!({
            "shipment_id": shipment, "merchant_id": Uuid::new_v4(), "customer_id": Uuid::new_v4(),
            "customer_name": "c", "customer_phone": "p",
            "origin_address": "o", "origin_lat": 14.5, "origin_lng": 121.0,
            "destination_address": "d", "destination_city": "m",
            "destination_lat": 14.6, "destination_lng": 121.0,
            "service_type": "standard", "cod_amount_cents": null,
            "auto_dispatch": auto_dispatch,
        }))
        .expect("payload");
        serde_json::to_value(Event::new("order-intake", "shipment.created", self.tenant, data)).expect("event")
    }

    fn hub_event(&self, shipment: Uuid) -> serde_json::Value {
        let data = HubDispatchRequested {
            shipment_id: shipment,
            tenant_id: self.tenant,
            hub_id: Uuid::new_v4(),
            destination_zone: "Z1".into(),
            auto_fallback_window_mins: 30,
            service_level: "standard".into(),
            sla_hours: 48,
            total_cost_cents: 100,
            fallback_carrier_id: Some(Uuid::new_v4()),
            requested_at: Utc::now().to_rfc3339(),
        };
        serde_json::to_value(Event::new("hub-ops", "hub.shipment.dispatch_requested", self.tenant, data)).expect("event")
    }
}

/// The first insert or update on `table` fails, as a database blip would.
async fn fail_once(pool: &PgPool, when: &str, table: &str) {
    for sql in [
        "CREATE SEQUENCE public.boom".to_string(),
        "CREATE FUNCTION public.boom() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
             IF nextval('public.boom') = 1 THEN RAISE EXCEPTION 'injected failure'; END IF;
             RETURN NEW; END $$"
            .to_string(),
        format!("CREATE TRIGGER boom BEFORE {when} ON {table} FOR EACH ROW EXECUTE FUNCTION public.boom()"),
    ] {
        sqlx::query(&sql).execute(pool).await.expect("fail_once");
    }
}

fn transient(r: anyhow::Result<()>) {
    let e = r.expect_err("must fail so it is retried");
    assert!(!Permanent::is(&e), "retryable: {e:#}");
}

macro_rules! db {
    () => {{
        let Some(url) = database_url() else { return };
        Scratch::create(&url).await
    }};
}

// ── shipment.created ────────────────────────────────────────────────────────

#[tokio::test]
async fn a_shipment_that_could_not_be_queued_is_queued_and_assigned_once() {
    let s = db!();
    let e = env(&s.pool);
    e.driver().await;
    e.driver().await;
    let shipment = Uuid::new_v4();
    let event = e.created_event(shipment, true);
    fail_once(&s.pool, "INSERT", "dispatch.dispatch_queue").await;

    transient(e.created(event.clone()).await);
    e.created(event.clone()).await.expect("retry");
    e.created(event).await.expect("replay");

    assert_eq!(e.rows(shipment).await, 1);
    assert_eq!(e.assignments(shipment).await, 1);
    s.drop_db().await;
}

#[tokio::test]
async fn a_replay_leaves_rows_that_have_moved_on() {
    let s = db!();
    let e = env(&s.pool);
    e.driver().await;
    for (name, state) in [
        ("dispatched", "status = 'dispatched', dispatched_at = NOW()"),
        ("cancelled", "status = 'cancelled'"),
        ("rescheduled", "not_before = NOW() + INTERVAL '3 days'"),
        ("rescheduled, date reached", "not_before = NOW() - INTERVAL '1 day'"),
        ("held", "status = 'held', marketplace_booking_id = gen_random_uuid()"),
        ("claimed back to pending", "auto_dispatch_attempts = 1, last_attempt_at = NOW()"),
    ] {
        let shipment = Uuid::new_v4();
        e.pending_row(shipment).await;
        e.set(shipment, state).await;
        let before: (String, i32) = queue_state(&s.pool, shipment).await;

        e.created(e.created_event(shipment, true)).await.expect(name);

        assert_eq!(queue_state(&s.pool, shipment).await, before, "{name}");
        assert_eq!(e.assignments(shipment).await, 0, "{name}");
        assert_eq!(e.offer_count(shipment).await, 0, "{name}");
    }
    s.drop_db().await;
}

#[tokio::test]
async fn a_failed_dispatch_does_not_fail_the_event() {
    let s = db!();
    let e = env(&s.pool); // no drivers
    let shipment = Uuid::new_v4();
    let event = e.created_event(shipment, true);
    e.created(event.clone()).await.expect("queued");
    e.created(event).await.expect("replay");
    assert_eq!(queue_state(&s.pool, shipment).await, ("pending".into(), 1));
    s.drop_db().await;
}

#[tokio::test]
async fn a_shipment_created_of_the_wrong_shape_is_permanent() {
    let s = db!();
    let e = env(&s.pool);
    let err = e.created(serde_json::json!({"data": {}})).await.expect_err("malformed");
    assert!(Permanent::is(&err));
    s.drop_db().await;
}

// ── hub.shipment.dispatch_requested ─────────────────────────────────────────

#[tokio::test]
async fn hub_dispatch_retried_after_a_failure_assigns_once_and_books_no_carrier() {
    let s = db!();
    let e = env(&s.pool);
    e.driver().await;
    e.driver().await;
    let shipment = Uuid::new_v4();
    e.pending_row(shipment).await;
    let event = e.hub_event(shipment);

    sqlx::query("ALTER TABLE driver_ops.drivers RENAME TO drivers_away").execute(&s.pool).await.expect("away");
    transient(e.hub(event.clone()).await);
    sqlx::query("ALTER TABLE driver_ops.drivers_away RENAME TO drivers").execute(&s.pool).await.expect("back");
    e.hub(event.clone()).await.expect("retry");
    e.hub(event.clone()).await.expect("replay");

    assert_eq!(e.assignments(shipment).await, 1);
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

#[tokio::test]
async fn an_answered_hub_request_does_nothing_even_if_the_row_is_pending_again() {
    let s = db!();
    let e = env(&s.pool);
    e.driver().await;
    let shipment = Uuid::new_v4();
    e.pending_row(shipment).await;
    let event = e.hub_event(shipment);
    e.hub(event.clone()).await.expect("assigned");
    sqlx::query("UPDATE dispatch.driver_assignments SET status = 'cancelled'").execute(&s.pool).await.expect("cancel");
    e.set(shipment, "status = 'pending', dispatched_at = NULL").await;

    e.hub(event).await.expect("replay");

    assert_eq!(e.assignments(shipment).await, 1);
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

#[tokio::test]
async fn with_no_driver_the_carrier_is_asked_once() {
    let s = db!();
    let e = env(&s.pool);
    let shipment = Uuid::new_v4();
    e.pending_row(shipment).await;
    let event = e.hub_event(shipment);

    e.hub(event.clone()).await.expect("booked");
    e.hub(event.clone()).await.expect("replay");
    // A driver turning up later must not take a parcel the carrier was asked for.
    e.driver().await;
    e.hub(event).await.expect("late replay");

    assert_eq!(e.carrier_requests(), 1);
    assert_eq!(e.assignments(shipment).await, 0);
    s.drop_db().await;
}

#[tokio::test]
async fn hub_dispatch_books_nothing_for_a_shipment_that_is_taken() {
    let s = db!();
    let e = env(&s.pool);
    for (name, state) in [
        ("dispatched", "status = 'dispatched', dispatched_at = NOW() + INTERVAL '1 minute'"),
        ("cancelled", "status = 'cancelled'"),
        ("rescheduled", "not_before = NOW() + INTERVAL '3 days'"),
        ("held", "status = 'held', marketplace_booking_id = gen_random_uuid()"),
    ] {
        let shipment = Uuid::new_v4();
        e.pending_row(shipment).await;
        e.set(shipment, state).await;
        if name == "dispatched" {
            e.assignment(shipment, "accepted").await;
        }
        e.hub(e.hub_event(shipment)).await.expect(name);
    }
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

/// The driver who collected the parcel is not the one who delivers it.
#[tokio::test]
async fn a_parcel_its_first_driver_brought_to_the_hub_gets_a_carrier_once() {
    let s = db!();
    // No driver for the last mile: one who could take it gets it instead.
    let e = env(&s.pool);
    let shipment = Uuid::new_v4();
    e.pending_row(shipment).await;
    e.assignment(shipment, "completed").await;
    e.set(shipment, "status = 'dispatched', dispatched_at = NOW() - INTERVAL '1 day'").await;
    let event = e.hub_event(shipment);

    e.hub(event.clone()).await.expect("booked");
    e.hub(event).await.expect("replay");

    assert_eq!(e.carrier_requests(), 1);
    assert_eq!(e.assignments(shipment).await, 1);
    s.drop_db().await;
}

#[tokio::test]
async fn a_half_finished_dispatch_goes_to_the_dead_letter_topic() {
    let s = db!();
    let e = env(&s.pool);
    e.driver().await;
    // Reverted to pending, but the assignment was already saved.
    let reverted = Uuid::new_v4();
    e.pending_row(reverted).await;
    e.assignment(reverted, "pending").await;
    // Claimed, and the revert failed too: nobody holds it.
    let stranded = Uuid::new_v4();
    e.pending_row(stranded).await;
    e.set(stranded, "status = 'dispatched', dispatched_at = NOW() + INTERVAL '1 minute'").await;

    for shipment in [reverted, stranded] {
        let err = e.hub(e.hub_event(shipment)).await.expect_err("needs a person");
        assert!(Permanent::is(&err), "{err:#}");
    }
    assert_eq!(e.assignments(reverted).await, 1);
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

#[tokio::test]
async fn a_hub_request_of_the_wrong_shape_or_without_a_tenant_is_permanent() {
    let s = db!();
    let mut e = env(&s.pool);
    assert!(Permanent::is(&e.hub(serde_json::json!({"data": {}})).await.expect_err("malformed")));
    e.tenant = Uuid::nil();
    assert!(Permanent::is(&e.hub(e.hub_event(Uuid::new_v4())).await.expect_err("nil tenant")));
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}
