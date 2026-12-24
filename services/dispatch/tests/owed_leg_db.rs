//! Pickup in one country, delivery in another: who is owed which leg, and what
//! happens when the hub has the parcel. Real database.

mod support;

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::mocking::MockCluster;
use rdkafka::producer::DefaultProducerContext;
use rdkafka::{Message, Offset, TopicPartitionList};
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_dispatch::application::commands::QuickDispatchCommand;
use logisticos_dispatch::application::services::{DriverAssignmentService, OfferService};
use logisticos_dispatch::domain::repositories::DriverAssignmentRepository;
use logisticos_dispatch::infrastructure::db::dispatch_queue_repo::HubArrival;
use logisticos_dispatch::infrastructure::db::{
    DispatchQueueRepository, HomeRepo, PgDispatchQueueRepository, PgDriverAssignmentRepository,
    PgDriverAvailabilityRepository, PgRouteRepository, PgTaskOfferRepository,
};
use logisticos_dispatch::infrastructure::messaging::hub_dispatch_consumer::handle_hub_dispatch;
use logisticos_dispatch::infrastructure::messaging::shipment_consumer::handle_shipment_created;
use logisticos_events::envelope::Event;
use logisticos_events::payloads::{HubDispatchRequested, ShipmentCreated, TaskAssigned};
use logisticos_events::producer::KafkaProducer;
use logisticos_events::topics;
use logisticos_types::{DriverId, TenantId};
use support::*;

const DUBAI: (f64, f64) = (25.2, 55.3);
const MANILA: (f64, f64) = (14.6, 121.0);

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
    for topic in [topics::TASK_ASSIGNED, topics::HUB_CARRIER_BOOKING_REQUESTED] {
        cluster.create_topic(topic, 1, 1).expect("topic");
    }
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
    );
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
    async fn created(&self, shipment: Uuid, countries: Option<(&str, &str)>) {
        let data: ShipmentCreated = serde_json::from_value(serde_json::json!({
            "shipment_id": shipment, "merchant_id": Uuid::new_v4(), "customer_id": Uuid::new_v4(),
            "customer_name": "c", "customer_phone": "p",
            "origin_address": "o", "origin_city": "o", "origin_lat": DUBAI.0, "origin_lng": DUBAI.1,
            "destination_address": "d", "destination_city": "m",
            "destination_lat": MANILA.0, "destination_lng": MANILA.1,
            "origin_country": countries.map(|c| c.0), "destination_country": countries.map(|c| c.1),
            "service_type": "standard", "cod_amount_cents": 500,
        }))
        .expect("payload");
        let json = serde_json::to_value(Event::new("order-intake", "shipment.created", self.tenant, data)).expect("event");
        handle_shipment_created(json, &self.repo, &self.dispatch, &self.offers, false, &self.home)
            .await
            .expect("created");
    }

    /// An available driver last seen at `at`, a gig one when `rate` is set.
    async fn driver(&self, at: (f64, f64), rate: Option<i64>) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO driver_ops.drivers (id, user_id, tenant_id, first_name, last_name, phone, status, driver_type, per_delivery_rate_cents)
             VALUES ($1, $1, $2, 'D', '', '', 'available', CASE WHEN $3::bigint IS NULL THEN 'full_time' ELSE 'part_time' END, COALESCE($3, 0))",
        )
        .bind(id).bind(self.tenant).bind(rate)
        .execute(&self.pool).await.expect("driver");
        sqlx::query(
            "INSERT INTO driver_ops.driver_locations (driver_id, tenant_id, lat, lng, recorded_at) VALUES ($1,$2,$3,$4,NOW())",
        )
        .bind(id).bind(self.tenant).bind(at.0).bind(at.1)
        .execute(&self.pool).await.expect("location");
        id
    }

    async fn dispatch(&self, shipment: Uuid) -> (Uuid, Uuid) {
        let cmd = QuickDispatchCommand { shipment_id: shipment, preferred_driver_id: None };
        let a = self.dispatch.quick_dispatch(TenantId::from_uuid(self.tenant), cmd).await.expect("dispatch");
        (a.driver_id.inner(), a.route_id.inner())
    }

    /// The `task.assigned` events for a shipment, in order.
    fn tasks(&self, shipment: Uuid) -> Vec<TaskAssigned> {
        let consumer: BaseConsumer = rdkafka::ClientConfig::new()
            .set("bootstrap.servers", self.cluster.bootstrap_servers())
            .set("group.id", Uuid::new_v4().to_string())
            .create()
            .expect("consumer");
        let (_, high) = consumer
            .fetch_watermarks(topics::TASK_ASSIGNED, 0, Duration::from_secs(10))
            .expect("watermarks");
        let mut from_start = TopicPartitionList::new();
        from_start
            .add_partition_offset(topics::TASK_ASSIGNED, 0, Offset::Beginning)
            .expect("offset");
        consumer.assign(&from_start).expect("assign");
        let mut out = Vec::new();
        let mut read = 0;
        while read < high {
            let message = consumer.poll(Duration::from_secs(20)).expect("published").expect("received");
            read += 1;
            let event: Event<TaskAssigned> =
                serde_json::from_slice(message.payload().expect("payload")).expect("event");
            if event.data.shipment_id == shipment {
                out.push(event.data);
            }
        }
        out
    }

    /// What driver-ops writes from those events, for one route.
    async fn write_tasks(&self, driver: Uuid, route: Uuid, shipment: Uuid, legs: &[(&str, &str)]) {
        for (kind, status) in legs {
            task(&self.pool, self.tenant, driver, route, shipment, kind, status).await;
        }
    }

    async fn close(&self, route: Uuid) {
        PgDriverAssignmentRepository::new(self.pool.clone())
            .close_if_finished(self.tenant, route)
            .await
            .expect("close");
    }

    fn hub_event(&self, shipment: Uuid, tenant: Uuid) -> serde_json::Value {
        let data = HubDispatchRequested {
            shipment_id: shipment,
            tenant_id: tenant,
            hub_id: Uuid::new_v4(),
            destination_zone: "Z1".into(),
            auto_fallback_window_mins: 30,
            service_level: "standard".into(),
            sla_hours: 48,
            total_cost_cents: 100,
            fallback_carrier_id: Some(Uuid::new_v4()),
            requested_at: Utc::now().to_rfc3339(),
        };
        serde_json::to_value(Event::new("hub-ops", "hub.shipment.dispatch_requested", tenant, data)).expect("event")
    }

    async fn hub(&self, json: serde_json::Value) {
        handle_hub_dispatch(json, &self.repo, &self.dispatch, &self.kafka).await.expect("hub dispatch");
    }

    async fn flags(&self, shipment: Uuid) -> (bool, bool) {
        let row = self.repo.find_by_shipment(shipment).await.expect("read").expect("row");
        (row.cross_border, row.at_hub)
    }

    /// (driver, status, expected_tasks) of every assignment, oldest first.
    async fn assignments(&self, shipment: Uuid) -> Vec<(Uuid, String, i32)> {
        sqlx::query_as(
            "SELECT driver_id, status, expected_tasks FROM dispatch.driver_assignments
              WHERE shipment_id = $1 ORDER BY assigned_at, id",
        )
        .bind(shipment)
        .fetch_all(&self.pool)
        .await
        .expect("assignments")
    }

    async fn newest_route(&self) -> Uuid {
        sqlx::query_scalar("SELECT route_id FROM dispatch.driver_assignments ORDER BY assigned_at DESC LIMIT 1")
            .fetch_one(&self.pool)
            .await
            .expect("route")
    }

    /// A job both of whose legs went to one driver, as `pickup` and `delivery` stand.
    async fn whole_job(&self, pickup: &str, delivery: &str) -> (Uuid, Uuid, Uuid) {
        let sender = self.driver(DUBAI, None).await;
        let shipment = Uuid::new_v4();
        self.created(shipment, None).await;
        let (_, route) = self.dispatch(shipment).await;
        self.write_tasks(sender, route, shipment, &[("pickup", pickup), ("delivery", delivery)]).await;
        (shipment, sender, route)
    }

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
}

fn kinds(tasks: &[TaskAssigned]) -> Vec<&str> {
    tasks.iter().map(|t| t.task_type.as_str()).collect()
}

macro_rules! db {
    () => {{
        let Some(url) = database_url() else { return };
        Scratch::create(&url).await
    }};
}

#[tokio::test]
async fn a_job_across_a_border_is_collected_only() {
    let s = db!();
    let e = env(&s.pool);
    let sender = e.driver(DUBAI, None).await;
    e.driver(MANILA, None).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, Some(("AE", "PH"))).await;
    assert_eq!(e.flags(shipment).await, (true, false));

    let (driver, _) = e.dispatch(shipment).await;

    assert_eq!(driver, sender);
    assert_eq!(kinds(&e.tasks(shipment)), ["pickup"]);
    assert_eq!(e.assignments(shipment).await[0].2, 1);
    s.drop_db().await;
}

#[tokio::test]
async fn a_job_in_one_country_or_of_unknown_countries_has_both_legs() {
    let s = db!();
    let e = env(&s.pool);
    for countries in [Some(("PH", "ph")), None, Some(("", "PH")), Some(("AE", "")), Some(("UAE", "AE"))] {
        e.driver(DUBAI, None).await;
        let shipment = Uuid::new_v4();
        e.created(shipment, countries).await;
        assert_eq!(e.flags(shipment).await, (false, false), "{countries:?}");
        e.dispatch(shipment).await;
        assert_eq!(kinds(&e.tasks(shipment)), ["pickup", "delivery"], "{countries:?}");
        assert_eq!(e.assignments(shipment).await[0].2, 2);
    }
    s.drop_db().await;
}

/// The job was dispatched whole: the hub request frees the first driver of the
/// delivery and sends one in the destination country.
#[tokio::test]
async fn at_the_hub_the_last_mile_goes_to_a_driver_there() {
    let s = db!();
    let e = env(&s.pool);
    let sender = e.driver(DUBAI, None).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, None).await;
    let (_, route) = e.dispatch(shipment).await;
    e.write_tasks(sender, route, shipment, &[("pickup", "completed"), ("delivery", "pending")]).await;
    let local = e.driver(MANILA, None).await;

    let request = e.hub_event(shipment, e.tenant);
    e.hub(request.clone()).await;

    assert_eq!(e.flags(shipment).await, (false, true));
    assert_eq!(task_statuses(&s.pool, shipment).await, ["completed", "cancelled"]);
    let got = e.assignments(shipment).await;
    assert_eq!((got[0].0, got[0].1.as_str()), (sender, "cancelled"));
    // Recorded, so the announced drop cannot take the job from the next driver.
    let dropped = e.repo.dropped_drivers(shipment).await.expect("drops");
    assert_eq!(dropped, [sender]);
    assert_eq!((got[1].0, got[1].2), (local, 1));
    let tasks = e.tasks(shipment);
    assert_eq!(kinds(&tasks), ["pickup", "delivery", "delivery"]);
    assert_eq!((tasks[2].driver_id, tasks[2].pickup_lat, tasks[2].pickup_lng), (local, None, None));

    // The same request again, another request, and a repeated shipment.created.
    e.driver(MANILA, None).await;
    e.hub(request).await;
    e.hub(e.hub_event(shipment, e.tenant)).await;
    e.created(shipment, None).await;
    assert_eq!(e.assignments(shipment).await.len(), 2);
    assert_eq!(e.flags(shipment).await, (false, true));
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

#[tokio::test]
async fn two_hub_requests_at_once_send_one_driver() {
    let s = db!();
    let e = env(&s.pool);
    e.driver(DUBAI, None).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, Some(("AE", "PH"))).await;
    let (first, route) = e.dispatch(shipment).await;
    e.write_tasks(first, route, shipment, &[("pickup", "completed")]).await;
    e.close(route).await;
    e.driver(MANILA, None).await;
    e.driver(MANILA, None).await;

    let (a, b) = (e.hub_event(shipment, e.tenant), e.hub_event(shipment, e.tenant));
    tokio::join!(e.hub(a), e.hub(b));

    let got = e.assignments(shipment).await;
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

#[tokio::test]
async fn with_no_driver_the_last_mile_waits_in_the_queue() {
    let s = db!();
    let e = env(&s.pool);
    e.driver(DUBAI, None).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, Some(("AE", "PH"))).await;
    let (first, route) = e.dispatch(shipment).await;
    e.write_tasks(first, route, shipment, &[("pickup", "completed")]).await;
    e.close(route).await;
    sqlx::query("UPDATE driver_ops.drivers SET status = 'offline'").execute(&s.pool).await.expect("offline");
    sqlx::query("UPDATE dispatch.dispatch_queue SET auto_dispatch_attempts = 3, not_before = NOW()")
        .execute(&s.pool).await.expect("old attempts");

    let mut own_drivers_only = e.hub_event(shipment, e.tenant);
    own_drivers_only["data"]["auto_fallback_window_mins"] = serde_json::json!(0);
    e.hub(own_drivers_only).await;

    assert_eq!(e.flags(shipment).await, (true, true));
    assert_eq!(queue_state(&s.pool, shipment).await, ("pending".into(), 0));
    assert_eq!(e.repo.list_all_pending().await.expect("sweep").len(), 1);
    assert_eq!(e.carrier_requests(), 0);

    e.hub(e.hub_event(shipment, e.tenant)).await;
    assert_eq!(e.carrier_requests(), 1, "Auto routing still books a carrier");
    s.drop_db().await;
}

#[tokio::test]
async fn a_hub_request_leaves_work_under_way_and_other_tenants_alone() {
    let s = db!();
    let e = env(&s.pool);
    let sender = e.driver(DUBAI, None).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, None).await;
    let (_, route) = e.dispatch(shipment).await;
    e.write_tasks(sender, route, shipment, &[("pickup", "completed"), ("delivery", "pending")]).await;
    e.driver(MANILA, None).await;

    e.hub(e.hub_event(shipment, Uuid::new_v4())).await;
    assert_eq!(e.flags(shipment).await, (false, false), "another tenant");

    sqlx::query("UPDATE driver_ops.tasks SET status = 'in_progress' WHERE task_type = 'delivery'")
        .execute(&s.pool).await.expect("under way");
    e.hub(e.hub_event(shipment, e.tenant)).await;
    assert_eq!(e.flags(shipment).await, (false, false), "a delivery under way");

    sqlx::query("UPDATE driver_ops.tasks SET status = 'pending' WHERE task_type = 'delivery'")
        .execute(&s.pool).await.expect("waiting");
    sqlx::query("UPDATE dispatch.dispatch_queue SET marketplace_booking_id = gen_random_uuid()")
        .execute(&s.pool).await.expect("truck");
    e.hub(e.hub_event(shipment, e.tenant)).await;
    assert_eq!(e.flags(shipment).await, (false, false), "a booked truck");

    assert_eq!(task_statuses(&s.pool, shipment).await, ["completed", "pending"]);
    assert_eq!(e.assignments(shipment).await.len(), 1);
    assert_eq!(queue_state(&s.pool, shipment).await.0, "dispatched");
    s.drop_db().await;
}

/// The last mile was given out by hand before the hub asked.
#[tokio::test]
async fn a_delivery_already_given_out_is_not_given_twice() {
    let s = db!();
    let e = env(&s.pool);
    let local = e.driver(DUBAI, None).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, None).await;
    let (_, route) = e.dispatch(shipment).await;
    e.write_tasks(local, route, shipment, &[("delivery", "pending")]).await;
    e.driver(MANILA, None).await;

    e.hub(e.hub_event(shipment, e.tenant)).await;

    assert_eq!(task_statuses(&s.pool, shipment).await, ["pending"]);
    assert_eq!(e.assignments(shipment).await.len(), 1);
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

/// No hub scan: ops cancels the finished collection and dispatches again.
#[tokio::test]
async fn ops_can_send_the_last_mile_after_the_collection() {
    let s = db!();
    let e = env(&s.pool);
    e.driver(DUBAI, None).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, Some(("AE", "PH"))).await;
    let (first, route) = e.dispatch(shipment).await;
    e.write_tasks(first, route, shipment, &[("pickup", "completed")]).await;
    e.close(route).await;
    let local = e.driver(MANILA, None).await;

    let tenant = TenantId::from_uuid(e.tenant);
    e.dispatch.cancel_dispatch(&tenant, shipment).await.expect("cancel");
    let (driver, _) = e.dispatch(shipment).await;

    assert_eq!(driver, local);
    let tasks = e.tasks(shipment);
    assert_eq!(kinds(&tasks), ["pickup", "delivery"]);
    assert_eq!((tasks[1].driver_id, tasks[1].pickup_lat), (local, None));
    assert_eq!(e.assignments(shipment).await[1].2, 1);
    s.drop_db().await;
}

#[tokio::test]
async fn gig_offers_follow_the_owed_leg() {
    let s = db!();
    let e = env(&s.pool);
    let sender = e.driver(DUBAI, Some(100)).await;
    let local = e.driver(MANILA, Some(100)).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, Some(("AE", "PH"))).await;
    let tenant = TenantId::from_uuid(e.tenant);

    let collect = e.offers.broadcast(tenant.clone(), shipment).await.expect("offer");
    assert_eq!((collect.pickup_lat, collect.cod_amount_cents), (Some(DUBAI.0), None));
    e.offers.claim(&DriverId::from_uuid(sender), collect.id).await.expect("claim");
    assert_eq!(kinds(&e.tasks(shipment)), ["pickup"]);
    assert_eq!(e.assignments(shipment).await[0].2, 1);

    let route: Uuid = sqlx::query_scalar("SELECT route_id FROM dispatch.driver_assignments")
        .fetch_one(&s.pool).await.expect("route");
    e.write_tasks(sender, route, shipment, &[("pickup", "completed")]).await;
    e.close(route).await;
    e.dispatch.cancel_dispatch(&tenant, shipment).await.expect("cancel");

    let deliver = e.offers.broadcast(tenant, shipment).await.expect("offer");
    assert_eq!((deliver.pickup_lat, deliver.pickup_lng, deliver.cod_amount_cents), (None, None, Some(500)));
    e.offers.claim(&DriverId::from_uuid(local), deliver.id).await.expect("claim");
    assert_eq!(kinds(&e.tasks(shipment)), ["pickup", "delivery"]);
    assert_eq!(e.assignments(shipment).await[1].2, 1);
    s.drop_db().await;
}

/// The row changes between the search and the claim: the driver found for the
/// old legs is not given the new ones.
#[tokio::test]
async fn a_driver_searched_from_the_wrong_end_is_not_assigned() {
    let s = db!();
    let e = env(&s.pool);
    e.driver(DUBAI, None).await;
    let local = e.driver(MANILA, None).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, None).await;
    for sql in [
        "CREATE FUNCTION public.at_hub_on_claim() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
             IF NEW.status = 'dispatched' THEN NEW.at_hub = TRUE; END IF;
             RETURN NEW; END $$",
        "CREATE TRIGGER at_hub_on_claim BEFORE UPDATE ON dispatch.dispatch_queue
             FOR EACH ROW EXECUTE FUNCTION public.at_hub_on_claim()",
    ] {
        sqlx::query(sql).execute(&s.pool).await.expect("trigger");
    }

    let cmd = QuickDispatchCommand { shipment_id: shipment, preferred_driver_id: None };
    e.dispatch.quick_dispatch(TenantId::from_uuid(e.tenant), cmd).await.expect_err("wrong end");

    assert!(e.assignments(shipment).await.is_empty());
    assert_eq!(queue_state(&s.pool, shipment).await.0, "pending");
    assert!(e.tasks(shipment).is_empty());

    // The flag the claim set stays, so the next try searches from Manila.
    let (driver, _) = e.dispatch(shipment).await;
    assert_eq!(driver, local);
    s.drop_db().await;
}

#[tokio::test]
async fn a_pickup_still_waiting_at_the_hub_releases_the_first_driver() {
    let s = db!();
    let e = env(&s.pool);
    let (shipment, sender, _) = e.whole_job("pending", "pending").await;
    let local = e.driver(MANILA, None).await;

    e.hub(e.hub_event(shipment, e.tenant)).await;

    assert_eq!(task_statuses(&s.pool, shipment).await, ["cancelled", "cancelled"]);
    let reason: Option<String> =
        sqlx::query_scalar("SELECT rejection_reason FROM dispatch.driver_assignments WHERE driver_id = $1")
            .bind(sender).fetch_one(&s.pool).await.expect("reason");
    assert_eq!(reason.as_deref(), Some("hub: released"));
    let live: Vec<Uuid> = e
        .assignments(shipment).await.into_iter()
        .filter(|a| a.1 == "pending" || a.1 == "accepted")
        .map(|a| a.0)
        .collect();
    assert_eq!(live, [local]);
    s.drop_db().await;
}

#[tokio::test]
async fn an_assignment_with_no_tasks_yet_blocks_the_hub_request() {
    let s = db!();
    let e = env(&s.pool);
    e.driver(DUBAI, None).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, None).await;
    e.dispatch(shipment).await;
    e.driver(MANILA, None).await;

    e.hub(e.hub_event(shipment, e.tenant)).await;

    assert_eq!(e.flags(shipment).await, (false, false));
    assert_eq!(queue_state(&s.pool, shipment).await.0, "dispatched");
    assert_eq!(e.assignments(shipment).await.len(), 1);
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

#[tokio::test]
async fn an_open_delivery_on_the_collecting_route_counts_as_a_holder() {
    let s = db!();
    let e = env(&s.pool);
    let (shipment, _, _) = e.whole_job("completed", "pending").await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET at_hub = TRUE").execute(&s.pool).await.expect("flag");
    assert!(e.repo.holders(shipment).await.expect("holders").live_assignment);

    sqlx::query("UPDATE driver_ops.tasks SET status = 'cancelled' WHERE task_type = 'delivery'")
        .execute(&s.pool).await.expect("cancel");
    assert!(!e.repo.holders(shipment).await.expect("holders").live_assignment);
    s.drop_db().await;
}

#[tokio::test]
async fn a_delivered_shipment_asked_for_again_changes_nothing() {
    let s = db!();
    let e = env(&s.pool);
    let (shipment, _, route) = e.whole_job("completed", "completed").await;
    e.close(route).await;
    e.driver(MANILA, None).await;

    e.hub(e.hub_event(shipment, e.tenant)).await;

    assert_eq!(e.flags(shipment).await, (false, false));
    assert_eq!(queue_state(&s.pool, shipment).await.0, "dispatched");
    assert_eq!(e.assignments(shipment).await.len(), 1);
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

#[tokio::test]
async fn a_failed_attempt_back_at_the_hub_gets_a_new_driver() {
    let s = db!();
    let e = env(&s.pool);
    let (shipment, _, route) = e.whole_job("completed", "failed").await;
    e.close(route).await;
    let local = e.driver(MANILA, None).await;

    e.hub(e.hub_event(shipment, e.tenant)).await;
    assert_eq!(e.assignments(shipment).await.len(), 2);

    // The last mile fails too, and the parcel comes back once more.
    let route = e.newest_route().await;
    e.write_tasks(local, route, shipment, &[("delivery", "failed")]).await;
    e.close(route).await;
    e.hub(e.hub_event(shipment, e.tenant)).await;

    assert_eq!(e.assignments(shipment).await.len(), 3);
    assert_eq!(queue_state(&s.pool, shipment).await.0, "dispatched");
    assert_eq!(e.carrier_requests(), 0);
    s.drop_db().await;
}

#[tokio::test]
async fn releasing_at_the_hub_leaves_other_shipments_on_the_route_alone() {
    let s = db!();
    let e = env(&s.pool);
    let (shipment, sender, route) = e.whole_job("pending", "pending").await;
    let other = Uuid::new_v4();
    e.write_tasks(sender, route, other, &[("pickup", "completed"), ("delivery", "pending")]).await;
    e.driver(MANILA, None).await;

    e.hub(e.hub_event(shipment, e.tenant)).await;

    assert_eq!(task_statuses(&s.pool, shipment).await, ["cancelled", "cancelled"]);
    assert_eq!(task_statuses(&s.pool, other).await, ["completed", "pending"]);
    let first = e.assignments(shipment).await[0].clone();
    assert_eq!((first.0, first.1.as_str()), (sender, "pending"), "the route still has work");
    assert_eq!(e.assignments(shipment).await.len(), 2);
    s.drop_db().await;
}

#[tokio::test]
async fn a_driver_known_only_by_profile_cannot_be_named_by_another_tenant() {
    let s = db!();
    let e = env(&s.pool);
    let shipment = Uuid::new_v4();
    e.created(shipment, None).await;
    let theirs = Uuid::new_v4();
    sqlx::query("INSERT INTO dispatch.driver_profiles (id, tenant_id, email) VALUES ($1, $2, 'd@test.invalid')")
        .bind(theirs).bind(Uuid::new_v4()).execute(&s.pool).await.expect("profile");

    let cmd = QuickDispatchCommand { shipment_id: shipment, preferred_driver_id: Some(theirs) };
    let refused = e.dispatch.quick_dispatch(TenantId::from_uuid(e.tenant), cmd).await;

    assert!(matches!(refused, Err(logisticos_errors::AppError::NotFound { resource: "Driver", .. })), "{refused:?}");
    assert!(e.assignments(shipment).await.is_empty());
    s.drop_db().await;
}

#[tokio::test]
async fn an_offer_made_before_the_hub_has_the_parcel_is_withdrawn() {
    let s = db!();
    let e = env(&s.pool);
    let sender = e.driver(DUBAI, Some(100)).await;
    let shipment = Uuid::new_v4();
    e.created(shipment, Some(("AE", "PH"))).await;
    let offer = e.offers.broadcast(TenantId::from_uuid(e.tenant), shipment).await.expect("offer");

    let arrived = e.repo.arrive_at_hub(e.tenant, shipment, Utc::now()).await.expect("arrive");

    assert!(matches!(arrived, HubArrival::Arrived { reopened: true, .. }), "{arrived:?}");
    e.offers.claim(&DriverId::from_uuid(sender), offer.id).await.expect_err("withdrawn");
    assert!(e.assignments(shipment).await.is_empty());
    s.drop_db().await;
}
