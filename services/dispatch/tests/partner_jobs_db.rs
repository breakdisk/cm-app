//! Store delivery jobs against a real database: reserving, batching, custody
//! scans, delivery outcomes, cancellation and the event outbox.

mod support;

use std::sync::Arc;

use axum::{body::Body, http::Request, Router};
use chrono::Utc;
use sqlx::{PgPool, Row};
use tower::ServiceExt;
use uuid::Uuid;

use logisticos_auth::{claims::Claims, internal::InternalGuard, jwt::JwtService, rbac::permissions};
use logisticos_dispatch::api::http::{partner_internal_router, router, AppState};
use logisticos_dispatch::application::commands::QuickDispatchCommand;
use logisticos_dispatch::application::services::{DriverAssignmentService, OfferService, PartnerDelivery};
use logisticos_dispatch::application::services::NearestNeighbour;
use logisticos_dispatch::domain::entities::partner_job::JobStatus;
use logisticos_dispatch::domain::repositories::DriverAssignmentRepository;
use logisticos_dispatch::infrastructure::db::cancel_repo::{CancelOutcome, ReleaseCause};
use logisticos_dispatch::infrastructure::db::{
    BatchOutcome, BatchRefusal, ClaimOutcome, DispatchQueueRepository, PgDispatchQueueRepository,
    PgDriverAssignmentRepository, PgDriverAvailabilityRepository, PgDriverProfilesRepository,
    PgRouteRepository, PgTaskOfferRepository, StoreReserveOutcome as Reserve,
    StoreReserveRefusal as Refusal, StoreReserveRequest, UnassignOutcome, RescheduleOutcome,
};
use logisticos_dispatch::infrastructure::messaging::hub_dispatch_consumer::{handle_carrier_asked, handle_hub_dispatch};
use logisticos_dispatch::infrastructure::messaging::partner_consumers::{
    handle_delivery_outcome, handle_parcel_changed, handle_store_updated,
};
use logisticos_events::producer::KafkaProducer;
use logisticos_events::topics::{DELIVERY_COMPLETED, DELIVERY_FAILED};
use logisticos_types::TenantId;
use support::*;

const SECRET: &str = "test-secret-test-secret-test-secret";

struct Env {
    s: Scratch,
    pool: PgPool,
    delivery: Arc<PartnerDelivery>,
    kafka: Arc<KafkaProducer>,
    _cluster: rdkafka::mocking::MockCluster<'static, rdkafka::producer::DefaultProducerContext>,
    tenant: Uuid,
    store: Uuid,
}

impl Env {
    async fn new(capacity: i32) -> Option<Self> {
        let url = database_url()?;
        let s = Scratch::create(&url).await;
        let cluster = rdkafka::mocking::MockCluster::new(1).expect("mock");
        let kafka = Arc::new(KafkaProducer::new(&cluster.bootstrap_servers()).expect("producer"));
        let delivery = Arc::new(PartnerDelivery::new(s.pool.clone(), kafka.clone()));
        let env = Self {
            pool: s.pool.clone(),
            s,
            delivery,
            kafka,
            _cluster: cluster,
            tenant: Uuid::new_v4(),
            store: Uuid::new_v4(),
        };
        env.publish_store(env.store, "active", capacity, 1).await;
        Some(env)
    }

    async fn publish_store(&self, carrier: Uuid, status: &str, capacity: i32, version: i64) {
        let data = serde_json::json!({
            "carrier_id": carrier, "tenant_id": self.tenant, "name": "Corner Store", "status": status,
            "lat": 14.0, "lng": 121.0, "daily_capacity": capacity, "max_weight_g": 20000,
            "rate": { "rate_id": Uuid::new_v4(), "delivery_fee_cents": 3000,
                      "failed_attempt_fee_cents": 1000, "currency": "PHP" },
            "version": version, "updated_at": Utc::now(),
        });
        handle_store_updated(envelope(self.tenant, data), &self.delivery.jobs).await.expect("store");
    }

    /// A shipment waiting in the queue, `north` thousandths of a degree from the store.
    async fn shipment(&self, north: i32) -> Uuid {
        let id = Uuid::new_v4();
        queue_row(&self.pool, self.tenant, id, "pending").await;
        sqlx::query(
            "UPDATE dispatch.dispatch_queue
                SET dest_lat = $2, dest_lng = 121.0, merchant_name = 'Merchant Co',
                    special_instructions = 'secret note', tracking_number = 'AWB1', customer_name = 'Ana'
              WHERE shipment_id = $1",
        )
        .bind(id)
        .bind(14.0 + f64::from(north) / 1000.0)
        .execute(&self.pool)
        .await
        .expect("dest");
        id
    }

    async fn reserve_for(&self, carrier: Uuid, shipment: Uuid) -> Reserve {
        self.delivery
            .jobs
            .reserve(&StoreReserveRequest {
                tenant_id: self.tenant,
                shipment_id: shipment,
                awb: "AWB1".into(),
                carrier_id: carrier,
                hub_id: Uuid::new_v4(),
            })
            .await
            .expect("reserve")
    }

    async fn reserve(&self, shipment: Uuid) -> Reserve {
        self.reserve_for(self.store, shipment).await
    }

    async fn job_of(&self, shipment: Uuid) -> Uuid {
        match self.reserve(shipment).await {
            Reserve::Reserved { job_id, .. } => job_id,
            r => panic!("not reserved: {r:?}"),
        }
    }

    async fn job(&self, job: Uuid) -> (String, i32, i64) {
        sqlx::query_as("SELECT status, attempt_no, version FROM dispatch.partner_delivery_jobs WHERE id = $1")
            .bind(job)
            .fetch_one(&self.pool)
            .await
            .expect("job")
    }

    async fn scan(&self, job: Uuid, shipment: Uuid, status: &str, rider: Option<Uuid>, version: i64) {
        let data = serde_json::json!({
            "store_parcel_id": Uuid::new_v4(), "job_id": job, "tenant_id": self.tenant,
            "shipment_id": shipment, "awb": "AWB1", "hub_id": Uuid::new_v4(), "carrier_id": self.store,
            "status": status, "rider_user_id": rider, "actor_id": null, "device_timestamp": null,
            "version": version, "occurred_at": Utc::now(),
        });
        handle_parcel_changed(envelope(self.tenant, data), &self.delivery.jobs).await.expect("scan");
    }

    async fn rider(&self, carrier: Uuid) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO driver_ops.drivers (id, user_id, tenant_id, first_name, last_name, phone, status, carrier_id, is_active)
             VALUES ($1, $1, $2, 'R', '', '', 'available', $3, true)",
        )
        .bind(id)
        .bind(self.tenant)
        .bind(carrier)
        .execute(&self.pool)
        .await
        .expect("rider");
        id
    }

    /// `(shipment, job)` already received at the store.
    async fn shelved(&self, north: i32) -> (Uuid, Uuid) {
        let shipment = self.shipment(north).await;
        let job = self.job_of(shipment).await;
        self.scan(job, shipment, "received", None, 1).await;
        (shipment, job)
    }

    async fn batch(&self, rider: Uuid, jobs: &[Uuid]) -> BatchOutcome {
        self.delivery
            .jobs
            .create_batch(self.tenant, self.store, rider, jobs, &NearestNeighbour)
            .await
            .expect("batch")
    }

    async fn task_of(&self, job: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT task_id FROM dispatch.partner_delivery_jobs WHERE id = $1")
            .bind(job)
            .fetch_one(&self.pool)
            .await
            .expect("task id")
    }

    async fn outcome(&self, topic: &str, task: Uuid, driver: Uuid, extra: serde_json::Value) {
        let mut data = serde_json::json!({ "task_id": task, "driver_id": driver });
        for (k, v) in extra.as_object().into_iter().flatten() {
            data[k] = v.clone();
        }
        handle_delivery_outcome(topic, envelope(self.tenant, data), &self.delivery.jobs)
            .await
            .expect("outcome");
    }

    /// `(status, evidence_ok)` of every event recorded for the job, oldest first.
    async fn announced(&self, job: Uuid) -> Vec<(String, bool)> {
        sqlx::query(
            "SELECT payload->'data'->>'status' AS s, (payload->'data'->>'evidence_ok')::bool AS e
               FROM dispatch.outbox WHERE payload->'data'->>'job_id' = $1 ORDER BY seq",
        )
        .bind(job.to_string())
        .fetch_all(&self.pool)
        .await
        .expect("outbox")
        .iter()
        .map(|r| (r.get("s"), r.get("e")))
        .collect()
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(&self.pool).await.expect("count")
    }

    /// What driver-ops does with TASK_ASSIGNED: the insert loses to a row
    /// already there.
    async fn consume(&self, task: Uuid, rider: Uuid, shipment: Uuid) {
        sqlx::query(
            "INSERT INTO driver_ops.tasks
                (id, driver_id, route_id, shipment_id, task_type, sequence, status, address_line1, city,
                 customer_name, customer_phone)
             VALUES ($1, $2, gen_random_uuid(), $3, 'delivery', 1, 'pending', 'a', 'b', 'Ana', 'p')
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(task)
        .bind(rider)
        .bind(shipment)
        .execute(&self.pool)
        .await
        .expect("consume");
    }

    async fn task_row(&self, task: Uuid) -> (String, String) {
        sqlx::query_as("SELECT status, customer_name FROM driver_ops.tasks WHERE id = $1")
            .bind(task)
            .fetch_one(&self.pool)
            .await
            .expect("task row")
    }

    async fn last_reason(&self, job: Uuid) -> Option<String> {
        sqlx::query_scalar(
            "SELECT payload->'data'->>'reason' FROM dispatch.outbox
              WHERE payload->'data'->>'job_id' = $1 ORDER BY seq DESC LIMIT 1",
        )
        .bind(job.to_string())
        .fetch_one(&self.pool)
        .await
        .expect("reason")
    }

    fn state(&self) -> Arc<AppState> {
        let queue: Arc<dyn DispatchQueueRepository> =
            Arc::new(PgDispatchQueueRepository::new(self.pool.clone()));
        let drivers = Arc::new(PgDriverAvailabilityRepository::new(self.pool.clone()));
        let dispatch = Arc::new(DriverAssignmentService::new(
            Arc::new(PgRouteRepository::new(self.pool.clone())),
            Arc::new(PgDriverAssignmentRepository::new(self.pool.clone())),
            drivers.clone(),
            self.kafka.clone(),
            None,
            queue.clone(),
        ));
        let offers = Arc::new(OfferService::new(
            Arc::new(PgTaskOfferRepository::new(self.pool.clone())),
            queue.clone(),
            drivers,
            self.kafka.clone(),
            None,
        ));
        Arc::new(AppState {
            dispatch_service: dispatch,
            offer_service: offers,
            jwt: Arc::new(JwtService::new(SECRET, 3600, 86400)),
            queue_repo: queue,
            drivers_repo: Arc::new(PgDriverProfilesRepository::new(self.pool.clone())),
            home: None,
            partner: Some(self.delivery.clone()),
        })
    }

    /// The reservation route behind a known secret.
    fn internal_app(&self) -> Router {
        partner_internal_router(InternalGuard::new("k".to_string(), false)).with_state(self.state())
    }

    async fn done(self) {
        self.s.drop_db().await;
    }
}

fn envelope(tenant: Uuid, data: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": Uuid::new_v4(), "source": "t", "event_type": "t",
        "time": Utc::now(), "tenant_id": tenant, "data": data,
    })
}

#[tokio::test]
async fn a_reservation_takes_the_shipment_once() {
    let Some(e) = Env::new(10).await else { return };
    let shipment = e.shipment(1).await;
    let first = e.reserve(shipment).await;
    assert!(matches!(first, Reserve::Reserved { status: JobStatus::Reserved, max_attempts: 2, .. }), "{first:?}");
    assert_eq!(e.reserve(shipment).await, first, "a retry gets the same job");
    assert_eq!(queue_state(&e.pool, shipment).await.0, "partner_fulfilment");

    let other = Uuid::new_v4();
    e.publish_store(other, "active", 10, 1).await;
    assert_eq!(e.reserve_for(other, shipment).await, Reserve::Refused(Refusal::ShipmentBusy));

    let Reserve::Reserved { job_id, .. } = first else { unreachable!() };
    assert_eq!(e.announced(job_id).await, vec![("reserved".to_string(), false)]);
    e.delivery.flush().await;
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.outbox WHERE published_at IS NULL").await, 0);
    e.done().await;
}

#[tokio::test]
async fn refusals_leave_the_queue_row_alone() {
    let Some(e) = Env::new(10).await else { return };
    let refused = |r| Reserve::Refused(r);

    let cod = e.shipment(1).await;
    sqlx::query("UPDATE dispatch.dispatch_queue SET cod_amount_cents = 100 WHERE shipment_id = $1")
        .bind(cod).execute(&e.pool).await.expect("cod");
    assert_eq!(e.reserve(cod).await, refused(Refusal::CodNotSupported));
    assert_eq!(queue_state(&e.pool, cod).await.0, "pending");

    let unknown = e.reserve(Uuid::new_v4()).await;
    assert!(matches!(unknown, Reserve::Refused(Refusal::ShipmentNotEligible(_))), "{unknown:?}");

    // Another tenant's shipment is as unknown as a missing one.
    let foreign = Uuid::new_v4();
    queue_row(&e.pool, Uuid::new_v4(), foreign, "pending").await;
    assert!(matches!(e.reserve(foreign).await, Reserve::Refused(Refusal::ShipmentNotEligible(_))));

    let tasked = e.shipment(1).await;
    task(&e.pool, e.tenant, Uuid::new_v4(), Uuid::new_v4(), tasked, "delivery", "pending").await;
    assert_eq!(e.reserve(tasked).await, refused(Refusal::ShipmentBusy));

    // Claimed by quick dispatch a moment ago, assignment not written yet.
    let claimed = e.shipment(1).await;
    let queue = PgDispatchQueueRepository::new(e.pool.clone());
    assert!(queue.claim_for_dispatch(claimed).await.expect("claim"));
    assert_eq!(e.reserve(claimed).await, refused(Refusal::ShipmentBusy));

    let offered = e.shipment(1).await;
    sqlx::query(
        "INSERT INTO dispatch.task_offers (id, tenant_id, shipment_id, queue_id, status, expires_at)
         VALUES (gen_random_uuid(), $1, $2, gen_random_uuid(), 'open', NOW() + INTERVAL '1 minute')",
    )
    .bind(e.tenant).bind(offered).execute(&e.pool).await.expect("offer");
    assert_eq!(e.reserve(offered).await, refused(Refusal::ShipmentBusy));

    let ok = e.shipment(1).await;
    e.publish_store(e.store, "suspended", 10, 2).await;
    assert_eq!(e.reserve(ok).await, refused(Refusal::StoreNotActive));
    // An older update does not revive it.
    e.publish_store(e.store, "active", 10, 1).await;
    assert_eq!(e.reserve(ok).await, refused(Refusal::StoreNotActive));
    e.publish_store(e.store, "active", 10, 3).await;
    sqlx::query("UPDATE dispatch.store_projection SET rate_id = NULL")
        .execute(&e.pool).await.expect("no rate");
    assert_eq!(e.reserve(ok).await, refused(Refusal::NoRate));
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.partner_delivery_jobs").await, 0);
    e.done().await;
}

#[tokio::test]
async fn racing_reservations_win_once_and_respect_the_last_slot() {
    let Some(e) = Env::new(1).await else { return };
    let other = Uuid::new_v4();
    e.publish_store(other, "active", 1, 1).await;

    let shipment = e.shipment(1).await;
    let (a, b) = tokio::join!(e.reserve(shipment), e.reserve_for(other, shipment));
    let won = [&a, &b].iter().filter(|r| matches!(r, Reserve::Reserved { .. })).count();
    assert_eq!(won, 1, "{a:?} {b:?}");

    let third = Uuid::new_v4();
    e.publish_store(third, "active", 1, 1).await;
    let (x, y) = (e.shipment(1).await, e.shipment(2).await);
    let (a, b) = tokio::join!(e.reserve_for(third, x), e.reserve_for(third, y));
    let refused = [&a, &b]
        .iter()
        .filter(|r| ***r == Reserve::Refused(Refusal::StoreAtCapacity))
        .count();
    assert_eq!(refused, 1, "{a:?} {b:?}");

    // A reservation against quick dispatch's claim: exactly one side gets it.
    let fourth = Uuid::new_v4();
    e.publish_store(fourth, "active", 1, 1).await;
    let contested = e.shipment(1).await;
    let queue = PgDispatchQueueRepository::new(e.pool.clone());
    let (reserved, claimed) = tokio::join!(e.reserve_for(fourth, contested), queue.claim_for_dispatch(contested));
    assert_ne!(matches!(reserved, Reserve::Reserved { .. }), claimed.expect("claim"), "{reserved:?}");
    e.done().await;
}

#[tokio::test]
async fn a_batch_is_one_route_of_delivery_tasks_in_nearest_order_without_the_merchant() {
    let Some(e) = Env::new(10).await else { return };
    let (_, far) = e.shelved(9).await;
    let (_, near) = e.shelved(1).await;
    let (_, mid) = e.shelved(4).await;
    let rider = e.rider(e.store).await;

    let out = e.batch(rider, &[far, near, mid]).await;
    let BatchOutcome::Assigned { route_id, stops, .. } = out else { panic!("{out:?}") };
    assert_eq!(stops, vec![near, mid, far]);
    assert_eq!(e.job(near).await.0, "assigned");

    let tasks: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload->'data' FROM dispatch.outbox WHERE task_id IS NOT NULL ORDER BY seq",
    )
    .fetch_all(&e.pool).await.expect("tasks");
    assert_eq!(tasks.len(), 3);
    for (i, t) in tasks.iter().enumerate() {
        assert_eq!(t["task_type"], "delivery");
        assert_eq!(t["sequence"], i + 1);
        assert_eq!(t["payout_cents"], 0);
        assert_eq!(t["merchant_name"], "Corner Store");
        assert_eq!(t["special_instructions"], serde_json::Value::Null);
        assert_eq!(t["route_id"], serde_json::json!(route_id));
        assert!(!t.to_string().contains("Merchant Co"), "{t}");
    }
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.route_stops WHERE stop_type = 'delivery'").await, 3);
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE status = 'accepted'").await, 1);
    e.done().await;
}

#[tokio::test]
async fn a_batch_is_all_or_nothing_and_only_for_the_stores_own_rider() {
    let Some(e) = Env::new(10).await else { return };
    let (_, shelved) = e.shelved(1).await;
    let waiting = e.job_of(e.shipment(2).await).await;
    let rider = e.rider(e.store).await;
    let outsider = e.rider(Uuid::new_v4()).await;
    let refused = |r| BatchOutcome::Refused(r);

    assert_eq!(e.batch(outsider, &[shelved]).await, refused(BatchRefusal::RiderNotInStore));
    assert_eq!(
        e.batch(rider, &[shelved, waiting]).await,
        refused(BatchRefusal::JobNotAssignable(waiting))
    );
    assert_eq!(e.batch(rider, &[shelved, Uuid::new_v4()]).await, refused(BatchRefusal::JobNotFound));
    let neighbour = Uuid::new_v4();
    e.publish_store(neighbour, "active", 10, 1).await;
    let elsewhere = e
        .delivery.jobs
        .create_batch(e.tenant, neighbour, rider, &[shelved], &NearestNeighbour)
        .await
        .expect("batch");
    assert_eq!(elsewhere, refused(BatchRefusal::JobNotFound), "another store's job");
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.routes").await, 0);
    assert_eq!(e.job(shelved).await.0, "at_store");

    assert!(matches!(e.batch(rider, &[shelved]).await, BatchOutcome::Assigned { .. }));
    let (_, second) = e.shelved(3).await;
    assert_eq!(e.batch(rider, &[second]).await, refused(BatchRefusal::RiderBusy));
    assert_eq!(e.job(second).await.0, "at_store");
    e.done().await;
}

#[tokio::test]
async fn unassign_frees_the_parcel_and_the_rider() {
    let Some(e) = Env::new(10).await else { return };
    let (_, job) = e.shelved(1).await;
    let rider = e.rider(e.store).await;
    e.batch(rider, &[job]).await;

    let other_store = e.delivery.jobs.unassign(e.tenant, Uuid::new_v4(), job).await.expect("other");
    assert_eq!(other_store, UnassignOutcome::NotFound);
    assert_eq!(e.delivery.jobs.unassign(e.tenant, e.store, job).await.expect("un"), UnassignOutcome::Unassigned);
    assert_eq!(e.job(job).await.0, "at_store");
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.outbox WHERE task_id IS NOT NULL").await, 0);
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.route_stops").await, 0);
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE status = 'completed'").await, 1);
    assert_eq!(e.delivery.jobs.unassign(e.tenant, e.store, job).await.expect("again"), UnassignOutcome::NotAssigned);
    assert!(matches!(e.batch(rider, &[job]).await, BatchOutcome::Assigned { .. }));
    e.done().await;
}

#[tokio::test]
async fn delivery_failed_twice_goes_back_to_the_hub_and_is_not_redispatched() {
    let Some(e) = Env::new(10).await else { return };
    let (shipment, job) = e.shelved(1).await;
    let rider = e.rider(e.store).await;

    e.batch(rider, &[job]).await;
    let task = e.task_of(job).await;
    e.scan(job, shipment, "with_rider", Some(Uuid::new_v4()), 2).await;
    assert_eq!(e.job(job).await.0, "assigned", "not this rider");
    e.scan(job, shipment, "with_rider", Some(rider), 3).await;
    assert_eq!(e.job(job).await.0, "out_for_delivery");

    // At the address, with a reason.
    let at_door = serde_json::json!({ "reason": "nobody home", "lat": 14.001, "lng": 121.0 });
    e.outcome(DELIVERY_FAILED, task, rider, at_door.clone()).await;
    e.outcome(DELIVERY_FAILED, task, rider, at_door).await;
    assert_eq!(e.job(job).await.0, "failed");
    assert_eq!(e.job(job).await.1, 1, "a repeat is not a second attempt");
    assert_eq!(e.announced(job).await.last(), Some(&("failed".to_string(), true)));
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE status = 'accepted'").await, 0);

    e.scan(job, shipment, "received", None, 4).await;
    e.scan(job, shipment, "with_rider", Some(rider), 3).await;
    assert_eq!(e.job(job).await.0, "at_store", "an older scan is ignored");

    e.batch(rider, &[job]).await;
    let task = e.task_of(job).await;
    e.scan(job, shipment, "with_rider", Some(rider), 5).await;
    // No GPS: recorded, but not evidenced.
    e.outcome(DELIVERY_FAILED, task, rider, serde_json::json!({ "reason": "refused" })).await;
    assert_eq!(e.job(job).await.0, "return_pending");
    assert_eq!(e.announced(job).await.last(), Some(&("return_pending".to_string(), false)));

    e.scan(job, shipment, "returned", None, 6).await;
    assert_eq!(e.job(job).await.0, "returned");
    assert_eq!(queue_state(&e.pool, shipment).await.0, "dispatched", "held for ops");
    // Ops put it back in the queue by hand. The store's rider is long off it.
    let out = PgDispatchQueueRepository::new(e.pool.clone())
        .cancel_dispatch(shipment, e.tenant, ReleaseCause::Ops)
        .await
        .expect("cancel dispatch");
    assert_eq!(out, CancelOutcome::Released(vec![]));
    assert_eq!(queue_state(&e.pool, shipment).await.0, "pending");
    assert_eq!(e.job(job).await.0, "returned");
    e.done().await;
}

#[tokio::test]
async fn a_parcel_scanned_back_without_a_report_counts_no_attempt_and_a_late_report_still_lands() {
    let Some(e) = Env::new(10).await else { return };
    let (shipment, job) = e.shelved(1).await;
    let (other, late) = e.shelved(2).await;
    let rider = e.rider(e.store).await;
    e.batch(rider, &[job, late]).await;
    let task = e.task_of(late).await;
    e.scan(job, shipment, "with_rider", Some(rider), 2).await;
    e.scan(late, other, "with_rider", Some(rider), 2).await;

    e.scan(job, shipment, "received", None, 3).await;
    e.scan(late, other, "received", None, 3).await;
    assert_eq!((e.job(job).await.0, e.job(job).await.1), ("at_store".to_string(), 0));
    assert_eq!(e.announced(job).await.last(), Some(&("at_store".to_string(), false)));
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE status = 'accepted'").await, 0);

    // The rider's report turns up afterwards: recorded, and counted then.
    let at_door = serde_json::json!({ "reason": "nobody home", "lat": 14.002, "lng": 121.0 });
    e.outcome(DELIVERY_FAILED, task, rider, at_door).await;
    assert_eq!((e.job(late).await.0, e.job(late).await.1), ("at_store".to_string(), 1));
    let announced = e.announced(late).await;
    assert_eq!(announced[announced.len() - 2], ("failed".to_string(), true));

    e.batch(rider, &[job]).await;
    e.scan(job, shipment, "with_rider", Some(rider), 4).await;
    assert_eq!(e.job(job).await.1, 1, "the first attempt that reached the road again");
    e.done().await;
}

#[tokio::test]
async fn a_failure_reported_before_the_scan_out_leaves_the_parcel_on_the_shelf() {
    let Some(e) = Env::new(10).await else { return };
    let (shipment, job) = e.shelved(1).await;
    let rider = e.rider(e.store).await;
    e.batch(rider, &[job]).await;
    let task = e.task_of(job).await;

    e.outcome(DELIVERY_FAILED, task, rider, serde_json::json!({ "reason": "refused" })).await;
    assert_eq!((e.job(job).await.0, e.job(job).await.1), ("at_store".to_string(), 1));
    assert_eq!(e.announced(job).await.iter().filter(|a| a.0 == "failed").count(), 1);
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE status = 'accepted'").await, 0);

    // The scan-out it beat arrives late, then the store scans the parcel back in.
    e.scan(job, shipment, "with_rider", Some(rider), 2).await;
    e.scan(job, shipment, "received", None, 3).await;
    assert_eq!((e.job(job).await.0, e.job(job).await.1), ("at_store".to_string(), 1));

    // It can go out again, and the second failure is the last one.
    e.batch(rider, &[job]).await;
    let task = e.task_of(job).await;
    e.outcome(DELIVERY_FAILED, task, rider, serde_json::json!({ "reason": "refused" })).await;
    assert_eq!((e.job(job).await.0, e.job(job).await.1), ("return_pending".to_string(), 2));
    e.done().await;
}

#[tokio::test]
async fn delivered_closes_the_route() {
    let Some(e) = Env::new(10).await else { return };
    let (shipment, job) = e.shelved(1).await;
    let rider = e.rider(e.store).await;
    e.batch(rider, &[job]).await;
    let task = e.task_of(job).await;
    e.scan(job, shipment, "with_rider", Some(rider), 2).await;
    e.outcome(DELIVERY_COMPLETED, task, Uuid::new_v4(), serde_json::json!({})).await;
    assert_eq!(e.job(job).await.0, "out_for_delivery", "someone else's report");
    e.outcome(DELIVERY_COMPLETED, task, rider, serde_json::json!({})).await;
    assert_eq!(e.job(job).await, ("delivered".to_string(), 1, 5));
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.routes WHERE status = 'completed'").await, 1);
    e.done().await;
}

#[tokio::test]
async fn a_missing_or_damaged_parcel_goes_to_no_rider_and_closes_on_the_hubs_return() {
    let Some(e) = Env::new(10).await else { return };
    let rider = e.rider(e.store).await;

    // On the shelf: stays there, cannot be batched.
    let (shelf, on_shelf) = e.shelved(1).await;
    e.scan(on_shelf, shelf, "missing", None, 5).await;
    assert_eq!(e.job(on_shelf).await.0, "at_store");
    assert_eq!(
        e.batch(rider, &[on_shelf]).await,
        BatchOutcome::Refused(BatchRefusal::JobNotAssignable(on_shelf))
    );
    // A late earlier scan does not clear the report.
    e.scan(on_shelf, shelf, "received", None, 4).await;
    assert!(matches!(e.batch(rider, &[on_shelf]).await, BatchOutcome::Refused(_)));
    e.scan(on_shelf, shelf, "returned", None, 6).await;
    assert_eq!(e.job(on_shelf).await.0, "returned");

    // Assigned but not scanned out: the rider is released.
    let (held, assigned) = e.shelved(2).await;
    e.batch(rider, &[assigned]).await;
    e.scan(assigned, held, "damaged", None, 5).await;
    assert_eq!(e.job(assigned).await.0, "at_store");
    assert_eq!(e.announced(assigned).await.last(), Some(&("at_store".to_string(), false)));
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.outbox WHERE task_id IS NOT NULL").await, 0);
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE status = 'accepted'").await, 0);

    // Out for delivery: left to the rider's own report.
    let (out, going) = e.shelved(3).await;
    e.batch(rider, &[going]).await;
    let task = e.task_of(going).await;
    e.scan(going, out, "with_rider", Some(rider), 2).await;
    e.scan(going, out, "damaged", None, 3).await;
    assert_eq!(e.job(going).await.0, "out_for_delivery");
    e.outcome(DELIVERY_COMPLETED, task, rider, serde_json::json!({})).await;
    assert_eq!(e.job(going).await.0, "delivered");
    e.scan(going, out, "returned", None, 4).await;
    assert_eq!(e.job(going).await.0, "delivered", "a closed job stays closed");

    // The return closes an assigned job too, and frees the rider.
    let (back, returned) = e.shelved(4).await;
    e.batch(rider, &[returned]).await;
    e.scan(returned, back, "returned", None, 5).await;
    assert_eq!(e.job(returned).await.0, "returned");
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE status = 'accepted'").await, 0);
    assert_eq!(queue_state(&e.pool, back).await.0, "dispatched");

    // A cancelled shipment whose parcel is lost is not quietly closed.
    let lost = e.shipment(5).await;
    let job = e.job_of(lost).await;
    e.scan(job, lost, "missing", None, 1).await;
    PgDispatchQueueRepository::new(e.pool.clone())
        .cancel_for_shipment(e.tenant, lost)
        .await
        .expect("cancel");
    assert_eq!(e.job(job).await.0, "return_pending");
    e.done().await;
}

#[tokio::test]
async fn a_cancellation_ends_an_unmoved_parcel_and_returns_a_moving_one() {
    let Some(e) = Env::new(10).await else { return };
    let queue = PgDispatchQueueRepository::new(e.pool.clone());

    let waiting = e.shipment(1).await;
    let job = e.job_of(waiting).await;
    queue.cancel_for_shipment(e.tenant, waiting).await.expect("cancel");
    queue.cancel_for_shipment(e.tenant, waiting).await.expect("again");
    assert_eq!(e.job(job).await.0, "cancelled");
    assert_eq!(e.announced(job).await.len(), 2);

    let (held, job) = e.shelved(2).await;
    let rider = e.rider(e.store).await;
    e.batch(rider, &[job]).await;
    queue.cancel_for_shipment(e.tenant, held).await.expect("cancel");
    assert_eq!(e.job(job).await.0, "return_pending");
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE status = 'accepted'").await, 0);
    e.done().await;
}

#[tokio::test]
async fn a_cancellation_never_claims_evidence_even_with_the_parcel_out() {
    let Some(e) = Env::new(10).await else { return };
    let (shipment, job) = e.shelved(1).await;
    let rider = e.rider(e.store).await;
    e.batch(rider, &[job]).await;
    let task = e.task_of(job).await;
    e.scan(job, shipment, "with_rider", Some(rider), 2).await;

    PgDispatchQueueRepository::new(e.pool.clone())
        .cancel_for_shipment(e.tenant, shipment)
        .await
        .expect("cancel");
    // The rider's report arrives afterwards, with everything a fee would need.
    let at_door = serde_json::json!({ "reason": "nobody home", "lat": 14.001, "lng": 121.0 });
    e.outcome(DELIVERY_FAILED, task, rider, at_door).await;

    assert_eq!(e.job(job).await.0, "return_pending");
    let announced = e.announced(job).await;
    assert_eq!(announced.last(), Some(&("return_pending".to_string(), false)));
    assert!(announced.iter().all(|(_, evidence)| !evidence), "{announced:?}");
    e.done().await;
}

#[tokio::test]
async fn a_dropped_route_puts_the_parcels_back_on_the_shelf() {
    let Some(e) = Env::new(10).await else { return };
    let (shipment, job) = e.shelved(1).await;
    let rider = e.rider(e.store).await;
    let BatchOutcome::Assigned { route_id, .. } = e.batch(rider, &[job]).await else { panic!() };
    let queue = PgDispatchQueueRepository::new(e.pool.clone());
    let requeued = queue
        .requeue_after_drop(e.tenant, rider, route_id, &[shipment], Utc::now())
        .await
        .expect("drop");
    assert!(requeued.is_empty());
    assert_eq!(e.job(job).await.0, "at_store");
    assert_eq!(queue_state(&e.pool, shipment).await.0, "partner_fulfilment");
    e.done().await;
}

#[tokio::test]
async fn the_routes_scope_to_the_tokens_store_and_the_reservation_needs_the_secret() {
    let Some(e) = Env::new(10).await else { return };
    let (shipment, job) = e.shelved(1).await;
    let (app, internal) = (router(e.state()), e.internal_app());
    let token = |pid: Option<Uuid>, perms: &[&str]| {
        let claims = Claims::new(
            Uuid::new_v4(), e.tenant, "t".into(), "business".into(), "a@b.c".into(),
            vec!["store_clerk".into()], perms.iter().map(|p| (*p).to_string()).collect(), 3600,
        )
        .with_partner(pid);
        JwtService::new(SECRET, 3600, 86400).issue_access_token(claims).expect("jwt")
    };
    let call = |method: &str, uri: &str, header: (&str, String), body: serde_json::Value| {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header.0, header.1)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request");
        let app = if uri.starts_with("/v1/internal/") { internal.clone() } else { app.clone() };
        async move {
            let res = app.oneshot(req).await.expect("response");
            let status = res.status().as_u16();
            let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("body");
            (status, serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default())
        }
    };
    let auth = |t: String| ("authorization", format!("Bearer {t}"));
    let none = serde_json::json!({});
    let jobs = "/v1/partner-delivery/jobs";

    let clerk = token(Some(e.store), &[permissions::TOTES_READ]);
    let (status, body) = call("GET", jobs, auth(clerk.clone()), none.clone()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"][0]["awb"], "AWB1");
    assert!(body["data"][0].get("recipient_name").is_none(), "{body}");

    let manager = token(Some(e.store), &[permissions::TOTES_READ, permissions::STORE_BATCHES_ASSIGN]);
    let (_, body) = call("GET", jobs, auth(manager), none.clone()).await;
    assert_eq!(body["data"][0]["recipient_name"], "Ana");
    assert!(!body.to_string().contains("Merchant Co"));

    let (_, body) = call("GET", jobs, auth(token(Some(Uuid::new_v4()), &[permissions::TOTES_READ])), none.clone()).await;
    assert_eq!(body["total"], 0);
    let (status, _) = call("GET", jobs, auth(token(None, &[permissions::TOTES_READ])), none.clone()).await;
    assert_eq!(status, 403);
    let (status, _) = call(
        "POST", "/v1/partner-delivery/batches", auth(clerk),
        serde_json::json!({ "rider_user_id": Uuid::new_v4(), "job_ids": [job] }),
    )
    .await;
    assert_eq!(status, 403);

    let body = serde_json::json!({
        "tenant_id": e.tenant, "shipment_id": shipment, "awb": "AWB1",
        "carrier_id": e.store, "hub_id": Uuid::new_v4(),
    });
    let reserve = "/v1/internal/partner-jobs/reserve";
    let (status, _) = call("POST", reserve, ("x-internal-secret", "wrong".into()), body.clone()).await;
    assert_eq!(status, 401);
    let (status, answer) = call("POST", reserve, ("x-internal-secret", "k".into()), body).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["job_id"], serde_json::json!(job));
    e.done().await;
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Delivery {
    Unpublished,
    Published,
    Consumed,
}

#[tokio::test]
async fn a_task_taken_back_never_comes_alive_wherever_its_message_is() {
    let Some(e) = Env::new(50).await else { return };
    let queue = PgDispatchQueueRepository::new(e.pool.clone());
    let mut north = 0;
    for cancel in [false, true] {
        for stage in [Delivery::Unpublished, Delivery::Published, Delivery::Consumed] {
            north += 1;
            let (shipment, job) = e.shelved(north).await;
            let rider = e.rider(e.store).await;
            e.batch(rider, &[job]).await;
            let task = e.task_of(job).await;
            if stage != Delivery::Unpublished {
                e.delivery.flush().await;
            }
            if stage == Delivery::Consumed {
                e.consume(task, rider, shipment).await;
            }
            if cancel {
                queue.cancel_for_shipment(e.tenant, shipment).await.expect("cancel");
            } else {
                let out = e.delivery.jobs.unassign(e.tenant, e.store, job).await.expect("unassign");
                assert_eq!(out, UnassignOutcome::Unassigned);
            }
            // The message arrives, or arrives again, afterwards.
            e.consume(task, rider, shipment).await;
            let (status, name) = e.task_row(task).await;
            assert_eq!(status, "cancelled", "cancel={cancel} {stage:?}");
            if stage != Delivery::Consumed {
                assert_eq!(name, "", "a tombstone carries no contact");
            }
        }
    }
    e.done().await;
}

#[tokio::test]
async fn taking_a_task_back_does_not_wait_for_a_publish_in_progress() {
    let Some(e) = Env::new(10).await else { return };
    let (shipment, job) = e.shelved(1).await;
    let rider = e.rider(e.store).await;
    e.batch(rider, &[job]).await;
    let task = e.task_of(job).await;

    // As the relay holds it while a slow broker answers.
    let mut relay = e.pool.begin().await.expect("tx");
    sqlx::query("SELECT seq FROM dispatch.outbox WHERE task_id = $1 FOR UPDATE")
        .bind(task)
        .execute(&mut *relay)
        .await
        .expect("lock");
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        e.delivery.jobs.unassign(e.tenant, e.store, job),
    )
    .await
    .expect("did not wait")
    .expect("unassign");
    assert_eq!(out, UnassignOutcome::Unassigned);
    relay.rollback().await.expect("rollback");
    e.consume(task, rider, shipment).await;
    assert_eq!(e.task_row(task).await.0, "cancelled");
    e.done().await;
}

#[tokio::test]
async fn only_an_active_or_paused_store_sends_riders_out() {
    let Some(e) = Env::new(10).await else { return };
    let mut version = 1;
    for (north, (status, may)) in
        [("active", true), ("paused", true), ("suspended", false), ("offboarded", false)].into_iter().enumerate()
    {
        version += 2;
        e.publish_store(e.store, "active", 10, version).await;
        let (_, job) = e.shelved(i32::try_from(north).expect("small") + 1).await;
        e.publish_store(e.store, status, 10, version + 1).await;
        let out = e.batch(e.rider(e.store).await, &[job]).await;
        if may {
            assert!(matches!(out, BatchOutcome::Assigned { .. }), "{status}: {out:?}");
        } else {
            assert_eq!(out, BatchOutcome::Refused(BatchRefusal::StoreNotActive), "{status}");
        }
    }
    e.done().await;
}

#[tokio::test]
async fn a_suspension_in_progress_is_seen_by_the_batch() {
    let Some(e) = Env::new(10).await else { return };
    let (_, job) = e.shelved(1).await;
    let rider = e.rider(e.store).await;

    let mut suspension = e.pool.begin().await.expect("tx");
    sqlx::query("UPDATE dispatch.store_projection SET status = 'suspended' WHERE carrier_id = $1")
        .bind(e.store)
        .execute(&mut *suspension)
        .await
        .expect("suspend");
    let jobs = [job];
    let (out, ()) = tokio::join!(e.batch(rider, &jobs), async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        suspension.commit().await.expect("commit");
    });
    assert_eq!(out, BatchOutcome::Refused(BatchRefusal::StoreNotActive));
    assert_eq!(e.job(job).await.0, "at_store");
    e.done().await;
}

#[tokio::test]
async fn a_leg_handed_to_the_hub_does_not_keep_the_parcel_from_a_store() {
    let Some(e) = Env::new(10).await else { return };
    let shipment = e.shipment(1).await;
    let (driver, route) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("UPDATE dispatch.dispatch_queue SET status = 'dispatched', dispatched_at = NOW()
                  WHERE shipment_id = $1")
        .bind(shipment).execute(&e.pool).await.expect("dispatched");
    task(&e.pool, e.tenant, driver, route, shipment, "pickup", "completed").await;
    task(&e.pool, e.tenant, driver, route, shipment, "delivery", "handed_to_hub").await;
    sqlx::query("UPDATE driver_ops.tasks SET completed_at = NOW() WHERE shipment_id = $1")
        .bind(shipment).execute(&e.pool).await.expect("ended");
    // The assignment the sweep has not closed yet.
    sqlx::query(
        "INSERT INTO dispatch.routes (id, tenant_id, driver_id, vehicle_id, status, total_distance_km,
            estimated_duration_minutes, created_at) VALUES ($1, $2, $3, $3, 'in_progress', 0, 0, NOW())",
    )
    .bind(route).bind(e.tenant).bind(driver).execute(&e.pool).await.expect("route");
    sqlx::query(
        "INSERT INTO dispatch.driver_assignments (id, tenant_id, driver_id, route_id, status, assigned_at, shipment_id)
         VALUES (gen_random_uuid(), $1, $2, $3, 'pending', NOW(), $4)",
    )
    .bind(e.tenant).bind(driver).bind(route).bind(shipment).execute(&e.pool).await.expect("assignment");

    let out = e.reserve(shipment).await;
    assert!(matches!(out, Reserve::Reserved { .. }), "{out:?}");
    e.done().await;
}

#[tokio::test]
async fn the_sweep_closes_an_unaccepted_assignment_only_once_all_its_tasks_exist_and_ended() {
    let Some(e) = Env::new(10).await else { return };
    let repo = PgDriverAssignmentRepository::new(e.pool.clone());
    let assignment = |expected: i32| {
        let (pool, tenant) = (e.pool.clone(), e.tenant);
        async move {
            let (id, driver, route) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            sqlx::query(
                "INSERT INTO dispatch.routes (id, tenant_id, driver_id, vehicle_id, status, total_distance_km,
                    estimated_duration_minutes, created_at) VALUES ($1, $2, $3, $3, 'in_progress', 0, 0, NOW())",
            )
            .bind(route).bind(tenant).bind(driver).execute(&pool).await.expect("route");
            sqlx::query(
                "INSERT INTO dispatch.driver_assignments (id, tenant_id, driver_id, route_id, status, assigned_at, expected_tasks)
                 VALUES ($1, $2, $3, $4, 'pending', NOW(), $5)",
            )
            .bind(id).bind(tenant).bind(driver).bind(route).bind(expected)
            .execute(&pool).await.expect("assignment");
            (id, driver, route)
        }
    };
    let ended = assignment(2).await;
    let half = assignment(2).await;
    let none = assignment(2).await;
    let open = assignment(2).await;
    let s = Uuid::new_v4();
    task(&e.pool, e.tenant, ended.1, ended.2, s, "pickup", "completed").await;
    task(&e.pool, e.tenant, ended.1, ended.2, s, "delivery", "handed_to_hub").await;
    task(&e.pool, e.tenant, half.1, half.2, s, "pickup", "completed").await;
    task(&e.pool, e.tenant, open.1, open.2, s, "pickup", "completed").await;
    task(&e.pool, e.tenant, open.1, open.2, s, "delivery", "pending").await;

    assert_eq!(repo.close_finished_assignments(100).await.expect("sweep"), 1);
    for (a, want) in [(ended.0, "completed"), (half.0, "pending"), (none.0, "pending"), (open.0, "pending")] {
        let got: String = sqlx::query_scalar("SELECT status FROM dispatch.driver_assignments WHERE id = $1")
            .bind(a).fetch_one(&e.pool).await.expect("status");
        assert_eq!(got, want);
    }
    e.done().await;
}

#[tokio::test]
async fn a_return_that_was_not_a_last_attempt_names_one_of_three_reasons() {
    let Some(e) = Env::new(10).await else { return };
    let queue = PgDispatchQueueRepository::new(e.pool.clone());
    let rider = e.rider(e.store).await;

    let (shipment, job) = e.shelved(1).await;
    queue.cancel_for_shipment(e.tenant, shipment).await.expect("cancel");
    assert_eq!(e.last_reason(job).await.as_deref(), Some("shipment_cancelled"));

    // Lost on the shelf, then cancelled: the cancellation is why it returns.
    for (north, kind) in [(2, "missing"), (3, "damaged")] {
        let (shipment, job) = e.shelved(north).await;
        e.scan(job, shipment, kind, None, 5).await;
        queue.cancel_for_shipment(e.tenant, shipment).await.expect("cancel");
        assert_eq!(e.last_reason(job).await.as_deref(), Some("shipment_cancelled"));
    }

    // Cancelled while out: the same word, and the rider's report adds nothing.
    let (shipment, job) = e.shelved(4).await;
    e.batch(rider, &[job]).await;
    e.scan(job, shipment, "with_rider", Some(rider), 2).await;
    queue.cancel_for_shipment(e.tenant, shipment).await.expect("cancel");
    assert_eq!(e.last_reason(job).await.as_deref(), Some("shipment_cancelled"));

    // Cancelled before it moved, then scanned out of the hub after all.
    let shipment = e.shipment(6).await;
    let job = e.job_of(shipment).await;
    queue.cancel_for_shipment(e.tenant, shipment).await.expect("cancel");
    e.scan(job, shipment, "in_transit", None, 1).await;
    assert_eq!(e.job(job).await.0, "return_pending");
    assert_eq!(e.last_reason(job).await.as_deref(), Some("shipment_cancelled"));
    e.done().await;
}

/// The hub consumer's Auto fallback for one shipment: nobody is free, so a
/// carrier is booked.
async fn hub_asks(e: &Env, shipment: Uuid) {
    hub_asked_at(e, shipment, Utc::now()).await;
}

async fn hub_asked_at(e: &Env, shipment: Uuid, asked: chrono::DateTime<Utc>) {
    let queue = Arc::new(PgDispatchQueueRepository::new(e.pool.clone()));
    let dispatch = DriverAssignmentService::new(
        Arc::new(PgRouteRepository::new(e.pool.clone())),
        Arc::new(PgDriverAssignmentRepository::new(e.pool.clone())),
        Arc::new(PgDriverAvailabilityRepository::new(e.pool.clone())),
        e.kafka.clone(),
        None,
        queue.clone(),
    );
    let data = serde_json::json!({
        "shipment_id": shipment, "tenant_id": e.tenant, "hub_id": Uuid::new_v4(),
        "destination_zone": "Z", "auto_fallback_window_mins": 30, "service_level": "standard",
        "sla_hours": 24, "total_cost_cents": 0, "fallback_carrier_id": Uuid::new_v4(),
        "requested_at": Utc::now().to_rfc3339(),
    });
    let mut event = envelope(e.tenant, data);
    event["time"] = serde_json::json!(asked);
    handle_hub_dispatch(event, &queue, &dispatch, &e.kafka).await.expect("hub dispatch");
}

/// An open gig offer for the shipment, as a broadcast makes it, and its candidate.
async fn gig_offer(e: &Env, shipment: Uuid) -> (Uuid, Uuid) {
    let (offer, driver) = (Uuid::new_v4(), Uuid::new_v4());
    for sql in [
        "INSERT INTO dispatch.task_offers (id, tenant_id, shipment_id, queue_id, expires_at)
         SELECT $1, tenant_id, shipment_id, id, NOW() + INTERVAL '5 minutes'
           FROM dispatch.dispatch_queue WHERE shipment_id = $2 AND $3::uuid IS NOT NULL",
        "INSERT INTO dispatch.task_offer_candidates (offer_id, driver_id)
         SELECT $1, $3 WHERE $2::uuid IS NOT NULL",
        "UPDATE dispatch.dispatch_queue SET status = 'dispatched', dispatched_at = NOW()
          WHERE shipment_id = $2 AND $1::uuid IS NOT NULL AND $3::uuid IS NOT NULL",
    ] {
        sqlx::query(sql).bind(offer).bind(shipment).bind(driver).execute(&e.pool).await.expect("gig offer");
    }
    (offer, driver)
}

async fn carrier_bookings(e: &Env, shipment: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM dispatch.handled_hub_dispatches WHERE shipment_id = $1 AND answer = 'carrier'",
    )
    .bind(shipment)
    .fetch_one(&e.pool)
    .await
    .expect("bookings")
}

#[tokio::test]
async fn a_store_and_a_carrier_never_both_get_a_shipment() {
    let Some(e) = Env::new(50).await else { return };

    let booked = e.shipment(1).await;
    hub_asks(&e, booked).await;
    assert_eq!(carrier_bookings(&e, booked).await, 1);
    assert_eq!(e.reserve(booked).await, Reserve::Refused(Refusal::ShipmentBusy));
    let waiting = e.shipment(7).await;
    let queue = PgDispatchQueueRepository::new(e.pool.clone());
    let swept: Vec<Uuid> = queue
        .list_all_pending().await.expect("sweep")
        .into_iter()
        .filter(|r| r.tenant_id == e.tenant)
        .map(|r| r.shipment_id)
        .collect();
    assert_eq!(swept, [waiting], "no driver of ours for a shipment a carrier was asked to take");
    let offered = queue.list_pending(e.tenant).await.expect("driver available");
    assert_eq!(offered.iter().map(|r| r.shipment_id).collect::<Vec<_>>(), [waiting]);
    assert!(!queue.claim_automatically(booked).await.expect("claim"));

    // Listed before the carrier was asked, claimed while the booking is made.
    let booking = queue.lock_for_carrier_booking(e.tenant, waiting).await.expect("lock").expect("free");
    let claiming = tokio::spawn({
        let queue = PgDispatchQueueRepository::new(e.pool.clone());
        async move { queue.claim_automatically(waiting).await.expect("claim") }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!claiming.is_finished(), "the claim waits for the booking");
    booking.commit().await.expect("commit");
    assert!(!claiming.await.expect("task"));
    // A booking that fell through leaves the shipment to the drivers.
    let freed = e.shipment(9).await;
    drop(queue.lock_for_carrier_booking(e.tenant, freed).await.expect("lock").expect("free"));
    assert!(queue.claim_automatically(freed).await.expect("claim"));
    // A person may still choose one of our drivers.
    assert!(queue.claim_for_dispatch(booked).await.expect("claim"));

    // Offered to gig drivers before the hub asked: the booking ends the offer,
    // and a claim made since the hub asked keeps the carrier away.
    let offers = PgTaskOfferRepository::new(e.pool.clone());
    let open = e.shipment(10).await;
    let (offer, driver) = gig_offer(&e, open).await;
    hub_asks(&e, open).await;
    assert_eq!(carrier_bookings(&e, open).await, 1);
    let late = offers.claim(offer, driver).await.expect("claim");
    assert!(matches!(late, ClaimOutcome::Expired), "{late:?}");
    let grabbed = e.shipment(11).await;
    let asked = Utc::now();
    let (offer, driver) = gig_offer(&e, grabbed).await;
    let won = offers.claim(offer, driver).await.expect("claim");
    assert!(matches!(won, ClaimOutcome::Won { .. }), "{won:?}");
    hub_asked_at(&e, grabbed, asked).await;
    assert_eq!(carrier_bookings(&e, grabbed).await, 0);

    let reserved = e.shipment(2).await;
    e.job_of(reserved).await;
    hub_asks(&e, reserved).await;
    assert_eq!(carrier_bookings(&e, reserved).await, 0);

    // At the same moment, several times over: exactly one of them.
    for north in 3..9 {
        let shipment = e.shipment(north).await;
        let (out, ()) = tokio::join!(e.reserve(shipment), hub_asks(&e, shipment));
        let store = i64::from(matches!(out, Reserve::Reserved { .. }));
        assert_eq!(store + carrier_bookings(&e, shipment).await, 1, "{out:?}");
    }
    e.done().await;
}

#[tokio::test]
async fn a_shipment_the_hub_sent_straight_to_a_carrier_goes_to_no_driver() {
    let Some(e) = Env::new(1).await else { return };
    let queue = PgDispatchQueueRepository::new(e.pool.clone());
    let asked = |tenant: Uuid, shipment: Uuid| {
        envelope(tenant, serde_json::json!({
            "shipment_id": shipment, "tenant_id": tenant, "hub_id": Uuid::new_v4(),
            "destination_zone": "Z", "carrier_id": Uuid::new_v4(), "service_level": "standard",
            "sla_hours": 24, "total_cost_cents": 0, "requested_at": Utc::now().to_rfc3339(),
        }))
    };
    let shipment = e.shipment(1).await;
    handle_carrier_asked(asked(Uuid::new_v4(), shipment), &queue).await.expect("another tenant");
    assert_eq!(queue.list_pending(e.tenant).await.expect("pending").len(), 1);
    for _ in 0..2 {
        handle_carrier_asked(asked(e.tenant, shipment), &queue).await.expect("asked");
        assert!(queue.list_pending(e.tenant).await.expect("pending").is_empty());
        assert!(!queue.claim_automatically(shipment).await.expect("claim"));
    }

    let offered = e.shipment(2).await;
    let (offer, driver) = gig_offer(&e, offered).await;
    handle_carrier_asked(asked(e.tenant, offered), &queue).await.expect("asked");
    let late = PgTaskOfferRepository::new(e.pool.clone()).claim(offer, driver).await.expect("claim");
    assert!(matches!(late, ClaimOutcome::Expired), "{late:?}");
    e.done().await;
}

#[tokio::test]
async fn releasing_a_reservation_frees_the_shipment_as_it_was() {
    let Some(e) = Env::new(1).await else { return };
    let (app, tenant) = (e.internal_app(), e.tenant);
    let release = |job: Uuid, tenant: Uuid, secret: &'static str| {
        let req = Request::builder()
            .method("POST")
            .uri(format!("/v1/internal/partner-jobs/{job}/release"))
            .header("x-internal-secret", secret)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::json!({ "tenant_id": tenant }).to_string()))
            .expect("request");
        let app = app.clone();
        async move { app.oneshot(req).await.expect("response").status().as_u16() }
    };

    let shipment = e.shipment(1).await;
    let job = e.job_of(shipment).await;
    assert_eq!(release(job, tenant, "wrong").await, 401);
    assert_eq!(release(job, Uuid::new_v4(), "k").await, 404);
    assert_eq!(release(job, tenant, "k").await, 200);
    assert_eq!(release(job, tenant, "k").await, 200, "repeating is harmless");
    assert_eq!(e.job(job).await.0, "cancelled");
    assert_eq!(queue_state(&e.pool, shipment).await.0, "pending");
    assert_eq!(e.announced(job).await.len(), 2);

    // The slot and the shipment are free again, and a dispatched row stays so.
    sqlx::query("UPDATE dispatch.dispatch_queue SET status = 'dispatched', dispatched_at = NOW() - INTERVAL '1 hour'
                  WHERE shipment_id = $1")
        .bind(shipment).execute(&e.pool).await.expect("dispatched");
    task(&e.pool, tenant, Uuid::new_v4(), Uuid::new_v4(), shipment, "pickup", "completed").await;
    let again = e.job_of(shipment).await;
    assert_ne!(again, job);
    assert_eq!(release(again, tenant, "k").await, 200);
    assert_eq!(queue_state(&e.pool, shipment).await.0, "dispatched");

    let (_, shelved) = e.shelved(2).await;
    assert_eq!(release(shelved, tenant, "k").await, 409);
    assert_eq!(e.job(shelved).await.0, "at_store");
    e.done().await;
}

#[tokio::test]
async fn the_job_list_names_the_rider_without_their_full_name_or_phone() {
    let Some(e) = Env::new(10).await else { return };
    let (_, job) = e.shelved(1).await;
    let (_, shelf) = e.shelved(2).await;
    let rider = e.rider(e.store).await;
    sqlx::query("UPDATE driver_ops.drivers SET first_name = 'Ana', last_name = 'Reyes', phone = '+639170000001' WHERE user_id = $1")
        .bind(rider).execute(&e.pool).await.expect("name");
    assert!(matches!(e.batch(rider, &[job]).await, BatchOutcome::Assigned { .. }));

    let claims = Claims::new(
        Uuid::new_v4(), e.tenant, "t".into(), "business".into(), "a@b.c".into(),
        vec!["store_clerk".into()], vec![permissions::TOTES_READ.into()], 3600,
    )
    .with_partner(Some(e.store));
    let token = JwtService::new(SECRET, 3600, 86400).issue_access_token(claims).expect("jwt");
    let app = router(e.state());
    let list = || async {
        let req = Request::builder()
            .uri("/v1/partner-delivery/jobs")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .expect("request");
        let res = app.clone().oneshot(req).await.expect("response");
        assert_eq!(res.status().as_u16(), 200);
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("body");
        serde_json::from_slice::<serde_json::Value>(&bytes).expect("json")
    };
    let row = |body: &serde_json::Value, id: Uuid| {
        body["data"].as_array().expect("data").iter()
            .find(|r| r["job_id"] == serde_json::json!(id)).expect("row").clone()
    };

    let body = list().await;
    assert_eq!(row(&body, job)["rider_name"], "Ana R.", "{body}");
    assert!(row(&body, shelf).get("rider_name").is_none(), "{body}");
    assert!(!body.to_string().contains("Reyes") && !body.to_string().contains("+639170000001"), "{body}");

    sqlx::query("UPDATE driver_ops.drivers SET last_name = '' WHERE user_id = $1")
        .bind(rider).execute(&e.pool).await.expect("name");
    assert_eq!(row(&list().await, job)["rider_name"], "Ana");

    // A driver row of another tenant never names this tenant's rider.
    sqlx::query("UPDATE driver_ops.drivers SET tenant_id = $2 WHERE user_id = $1")
        .bind(rider).bind(Uuid::new_v4()).execute(&e.pool).await.expect("move");
    assert!(row(&list().await, job).get("rider_name").is_none());
    e.done().await;
}

#[tokio::test]
async fn a_failed_attempt_is_dated_by_the_server_never_by_the_phone() {
    let Some(e) = Env::new(10).await else { return };
    let phone = "2020-01-01T00:00:00Z";
    for (north, failed_at) in [(1, Some("2026-03-04T05:06:07Z")), (2, None)] {
        let (shipment, job) = e.shelved(north).await;
        let rider = e.rider(e.store).await;
        e.batch(rider, &[job]).await;
        let task = e.task_of(job).await;
        e.scan(job, shipment, "with_rider", Some(rider), 2).await;
        let before = Utc::now();
        e.outcome(
            DELIVERY_FAILED,
            task,
            rider,
            serde_json::json!({ "reason": "not home", "device_timestamp": phone, "failed_at": failed_at }),
        )
        .await;
        let at: chrono::DateTime<Utc> = sqlx::query_scalar(
            "SELECT (payload->'data'->>'occurred_at')::timestamptz FROM dispatch.outbox
              WHERE payload->'data'->>'job_id' = $1 AND payload->'data'->>'status' = 'failed'",
        )
        .bind(job.to_string())
        .fetch_one(&e.pool)
        .await
        .expect("failed event");
        match failed_at {
            Some(t) => assert_eq!(at, t.parse::<chrono::DateTime<Utc>>().expect("time")),
            // The envelope time, set as the event is built.
            None => assert!(at >= before - chrono::Duration::seconds(1) && at <= Utc::now(), "{at}"),
        }
    }
    e.done().await;
}

// ── Stop and return ──────────────────────────────────────────────────────────

async fn stop_call(app: Router, shipment: Uuid, secret: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
    let req = Request::builder()
        .method("POST")
        .uri(format!("/v1/internal/shipments/{shipment}/stop"))
        .header("x-internal-secret", secret)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request");
    let res = app.oneshot(req).await.expect("response");
    let status = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("body");
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn stop_body(tenant: Uuid, at_hub: bool) -> serde_json::Value {
    serde_json::json!({
        "tenant_id": tenant, "actor_id": Uuid::new_v4(),
        "reason_code": "damaged", "note": "torn box", "at_hub": at_hub,
    })
}

async fn stop(e: &Env, shipment: Uuid, at_hub: bool) -> (u16, String) {
    let (status, body) = stop_call(e.internal_app(), shipment, "k", stop_body(e.tenant, at_hub)).await;
    let what = body["held_by"].as_str().or_else(|| body["error"]["code"].as_str()).unwrap_or("");
    (status, what.to_string())
}

fn held(by: &str) -> (u16, String) {
    (200, by.to_string())
}

fn refused(code: &str) -> (u16, String) {
    (409, code.to_string())
}

async fn stops_of(e: &Env, shipment: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM dispatch.shipment_stops WHERE shipment_id = $1")
        .bind(shipment)
        .fetch_one(&e.pool)
        .await
        .expect("stops")
}

async fn run(e: &Env, sql: &str, id: Uuid) {
    sqlx::query(sql).bind(id).execute(&e.pool).await.expect("sql");
}

/// A refusal writes nothing at all.
async fn assert_untouched(e: &Env, shipment: Uuid, queue: &str) {
    assert_eq!(stops_of(e, shipment).await, 0);
    assert_eq!(queue_state(&e.pool, shipment).await.0, queue);
    let cancelled: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dispatch.shipment_cancellations WHERE shipment_id = $1")
        .bind(shipment)
        .fetch_one(&e.pool)
        .await
        .expect("cancellations");
    assert_eq!(cancelled, 0);
}

/// A 1:1 assignment whose task driver-ops has not written yet.
async fn assignment_in_flight(e: &Env, shipment: Uuid) {
    let (route, driver) = (Uuid::new_v4(), e.rider(e.store).await);
    sqlx::query(
        "INSERT INTO dispatch.routes
            (id, tenant_id, driver_id, vehicle_id, status, total_distance_km, estimated_duration_minutes, created_at)
         VALUES ($1, $2, $3, $1, 'planned', 0, 0, NOW())",
    )
    .bind(route)
    .bind(e.tenant)
    .bind(driver)
    .execute(&e.pool)
    .await
    .expect("route");
    sqlx::query(
        "INSERT INTO dispatch.driver_assignments (id, tenant_id, driver_id, route_id, status, assigned_at, shipment_id)
         VALUES (gen_random_uuid(), $1, $2, $3, 'pending', NOW(), $4)",
    )
    .bind(e.tenant)
    .bind(driver)
    .bind(route)
    .bind(shipment)
    .execute(&e.pool)
    .await
    .expect("assignment");
}

#[tokio::test]
async fn a_parcel_nobody_holds_is_stopped_at_the_hub_and_audited() {
    let Some(e) = Env::new(10).await else { return };
    let shipment = e.shipment(1).await;
    let actor = Uuid::new_v4();
    let mut body = stop_body(e.tenant, true);
    body["actor_id"] = serde_json::json!(actor);

    assert_eq!(stop_call(e.internal_app(), shipment, "wrong", body.clone()).await.0, 401);
    assert_untouched(&e, shipment, "pending").await;

    let first = stop_call(e.internal_app(), shipment, "k", body).await;
    assert_eq!(first, (200, serde_json::json!({ "held_by": "hub" })));
    assert_eq!(queue_state(&e.pool, shipment).await.0, "cancelled");
    let row: (Uuid, Uuid, String, Option<String>, String) = sqlx::query_as(
        "SELECT tenant_id, actor_id, reason_code, note, held_by FROM dispatch.shipment_stops WHERE shipment_id = $1",
    )
    .bind(shipment)
    .fetch_one(&e.pool)
    .await
    .expect("audit");
    assert_eq!(row, (e.tenant, actor, "damaged".into(), Some("torn box".into()), "hub".into()));

    // Asking again, even as if it had moved on, gives the first answer.
    assert_eq!(stop(&e, shipment, false).await, held("hub"));
    assert_eq!(stops_of(&e, shipment).await, 1);

    for sql in [
        "UPDATE dispatch.shipment_stops SET note = 'x'",
        "DELETE FROM dispatch.shipment_stops",
        "TRUNCATE dispatch.shipment_stops",
    ] {
        assert!(sqlx::query(sql).execute(&e.pool).await.is_err(), "{sql}");
    }
    e.done().await;
}

#[tokio::test]
async fn a_bad_reason_or_note_is_not_accepted() {
    let Some(e) = Env::new(10).await else { return };
    let shipment = e.shipment(1).await;
    let long = "x".repeat(501);
    for (reason, note) in [("lost", Some("n")), ("other", None), ("other", Some("  ")), ("damaged", Some(long.as_str()))] {
        let mut body = stop_body(e.tenant, true);
        body["reason_code"] = serde_json::json!(reason);
        body["note"] = serde_json::json!(note);
        assert_eq!(stop_call(e.internal_app(), shipment, "k", body).await.0, 422, "{reason} {note:?}");
    }
    assert_untouched(&e, shipment, "pending").await;
    e.done().await;
}

#[tokio::test]
async fn without_a_store_job_a_stop_needs_the_hub_and_nobody_else_on_it() {
    let Some(e) = Env::new(20).await else { return };

    let elsewhere = e.shipment(1).await;
    assert_eq!(stop(&e, elsewhere, false).await, refused("not_at_hub"));
    assert_untouched(&e, elsewhere, "pending").await;

    let tasked = e.shipment(2).await;
    task(&e.pool, e.tenant, Uuid::new_v4(), Uuid::new_v4(), tasked, "delivery", "pending").await;
    assert_eq!(stop(&e, tasked, true).await, refused("with_driver"));
    assert_eq!(stop(&e, tasked, false).await, refused("with_driver"));
    assert_untouched(&e, tasked, "pending").await;

    let in_flight = e.shipment(3).await;
    assignment_in_flight(&e, in_flight).await;
    assert_eq!(stop(&e, in_flight, true).await, refused("with_driver"));
    assert_untouched(&e, in_flight, "pending").await;

    // Claimed for a dispatch that has nothing to show yet.
    let claimed = e.shipment(4).await;
    run(&e, "UPDATE dispatch.dispatch_queue SET status = 'dispatched', dispatched_at = NOW() WHERE shipment_id = $1", claimed).await;
    assert_eq!(stop(&e, claimed, true).await, refused("with_driver"));
    assert_untouched(&e, claimed, "dispatched").await;

    let booked = e.shipment(5).await;
    hub_asks(&e, booked).await;
    assert_eq!(stop(&e, booked, true).await, refused("with_carrier"));
    assert_eq!(stops_of(&e, booked).await, 0);

    // The hub asked a carrier itself: only the queue row says so.
    let asked = e.shipment(6).await;
    run(&e, "UPDATE dispatch.dispatch_queue SET carrier_asked_at = NOW() WHERE shipment_id = $1", asked).await;
    assert_eq!(stop(&e, asked, true).await, refused("with_carrier"));
    assert_untouched(&e, asked, "pending").await;

    // The first driver handed it to the hub: nobody has it now.
    let handed = e.shipment(7).await;
    run(&e, "UPDATE dispatch.dispatch_queue SET status = 'dispatched', dispatched_at = NOW() - INTERVAL '1 hour' WHERE shipment_id = $1", handed).await;
    task(&e.pool, e.tenant, Uuid::new_v4(), Uuid::new_v4(), handed, "delivery", "handed_to_hub").await;
    run(&e, "UPDATE driver_ops.tasks SET completed_at = NOW() WHERE shipment_id = $1", handed).await;
    assert_eq!(stop(&e, handed, true).await, held("hub"));

    // An open gig offer does not block: the stop closes it.
    let offered = e.shipment(8).await;
    let (offer, driver) = gig_offer(&e, offered).await;
    assert_eq!(stop(&e, offered, true).await, held("hub"));
    let status: String = sqlx::query_scalar("SELECT status FROM dispatch.task_offers WHERE id = $1")
        .bind(offer)
        .fetch_one(&e.pool)
        .await
        .expect("offer");
    assert_eq!(status, "cancelled");
    let late = PgTaskOfferRepository::new(e.pool.clone()).claim(offer, driver).await.expect("claim");
    assert!(!matches!(late, ClaimOutcome::Won { .. }), "{late:?}");
    e.done().await;
}

#[tokio::test]
async fn whole_home_marketplace_cancelled_and_delivered_shipments_are_not_stopped() {
    let Some(e) = Env::new(10).await else { return };

    let home = e.shipment(1).await;
    run(&e, "UPDATE dispatch.dispatch_queue SET service_type = 'home_move' WHERE shipment_id = $1", home).await;
    assert_eq!(stop(&e, home, true).await, refused("not_eligible"));
    assert_untouched(&e, home, "pending").await;

    let truck = e.shipment(2).await;
    run(&e, "UPDATE dispatch.dispatch_queue SET status = 'held', marketplace_booking_id = gen_random_uuid() WHERE shipment_id = $1", truck).await;
    assert_eq!(stop(&e, truck, true).await, refused("not_eligible"));
    assert_untouched(&e, truck, "held").await;

    let cancelled = e.shipment(3).await;
    PgDispatchQueueRepository::new(e.pool.clone())
        .cancel_for_shipment(e.tenant, cancelled)
        .await
        .expect("cancel");
    assert_eq!(stop(&e, cancelled, true).await, refused("shipment_finished"));
    assert_eq!(stops_of(&e, cancelled).await, 0);

    let delivered = e.shipment(4).await;
    task(&e.pool, e.tenant, Uuid::new_v4(), Uuid::new_v4(), delivered, "delivery", "completed").await;
    assert_eq!(stop(&e, delivered, true).await, refused("shipment_finished"));
    assert_untouched(&e, delivered, "pending").await;
    e.done().await;
}

#[tokio::test]
async fn a_store_job_is_stopped_according_to_where_the_parcel_is() {
    let Some(e) = Env::new(20).await else { return };

    let reserved = e.shipment(1).await;
    let job = e.job_of(reserved).await;
    assert_eq!(stop(&e, reserved, true).await, held("hub"));
    assert_eq!(e.job(job).await.0, "cancelled");
    assert_eq!(e.last_reason(job).await.as_deref(), Some("shipment_cancelled"));
    assert_eq!(queue_state(&e.pool, reserved).await.0, "cancelled");
    // Scanned out to the store after all: it has to come back.
    e.scan(job, reserved, "in_transit", None, 1).await;
    assert_eq!(e.job(job).await.0, "return_pending");
    assert_eq!(stop(&e, reserved, true).await, held("hub"), "the first answer stands");

    let moving = e.shipment(2).await;
    let job = e.job_of(moving).await;
    e.scan(job, moving, "in_transit", None, 1).await;
    assert_eq!(stop(&e, moving, false).await, held("store"));
    assert_eq!(e.job(job).await.0, "return_pending");

    let (shelf, on_shelf) = e.shelved(3).await;
    assert_eq!(stop(&e, shelf, true).await, held("store"));
    assert_eq!(e.job(on_shelf).await.0, "return_pending");

    let (held_back, assigned) = e.shelved(4).await;
    let rider = e.rider(e.store).await;
    e.batch(rider, &[assigned]).await;
    let task_id = e.task_of(assigned).await;
    assert_eq!(stop(&e, held_back, false).await, held("store"));
    assert_eq!(e.job(assigned).await.0, "return_pending");
    assert_eq!(e.task_row(task_id).await.0, "cancelled", "the rider loses the task");
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments WHERE status = 'accepted'").await, 0);

    let (tried, failed) = e.shelved(5).await;
    e.batch(rider, &[failed]).await;
    let task_id = e.task_of(failed).await;
    e.scan(failed, tried, "with_rider", Some(rider), 2).await;
    e.outcome(DELIVERY_FAILED, task_id, rider, serde_json::json!({ "reason": "nobody home" })).await;
    assert_eq!(e.job(failed).await.0, "failed");
    assert_eq!(stop(&e, tried, false).await, held("store"));
    assert_eq!(e.job(failed).await.0, "return_pending");
    assert_eq!(stop(&e, tried, false).await, held("store"), "replay");
    assert_eq!(stops_of(&e, tried).await, 1);
    e.done().await;
}

#[tokio::test]
async fn a_parcel_with_a_rider_or_already_returning_is_refused() {
    let Some(e) = Env::new(20).await else { return };
    let rider = e.rider(e.store).await;

    let (out, going) = e.shelved(1).await;
    e.batch(rider, &[going]).await;
    e.scan(going, out, "with_rider", Some(rider), 2).await;
    assert_eq!(stop(&e, out, false).await, refused("with_rider"));
    assert_eq!(e.job(going).await.0, "out_for_delivery");
    assert_untouched(&e, out, "partner_fulfilment").await;

    // Scanned out to someone the job was not assigned to.
    let (odd, job) = e.shelved(2).await;
    e.scan(job, odd, "with_rider", Some(Uuid::new_v4()), 2).await;
    assert_eq!(e.job(job).await.0, "at_store");
    assert_eq!(stop(&e, odd, true).await, refused("with_rider"));
    assert_untouched(&e, odd, "partner_fulfilment").await;

    let returning = e.shipment(3).await;
    let job = e.job_of(returning).await;
    e.scan(job, returning, "in_transit", None, 1).await;
    PgDispatchQueueRepository::new(e.pool.clone())
        .cancel_for_shipment(e.tenant, returning)
        .await
        .expect("cancel");
    // Cancelled the ordinary way says so first.
    assert_eq!(stop(&e, returning, false).await, refused("shipment_finished"));

    let (spent, job) = e.shelved(4).await;
    run(&e, "UPDATE dispatch.partner_delivery_jobs SET status = 'return_pending' WHERE shipment_id = $1", spent).await;
    assert_eq!(stop(&e, spent, false).await, refused("already_returning"));
    assert_eq!(e.job(job).await.0, "return_pending");
    assert_untouched(&e, spent, "partner_fulfilment").await;
    e.done().await;
}

#[tokio::test]
async fn another_tenant_stops_nothing() {
    let Some(e) = Env::new(10).await else { return };
    let waiting = e.shipment(1).await;
    let (shelf, job) = e.shelved(2).await;
    for shipment in [waiting, shelf] {
        let (status, body) =
            stop_call(e.internal_app(), shipment, "k", stop_body(Uuid::new_v4(), true)).await;
        assert_eq!((status, body["error"]["code"].as_str()), (404, Some("not_found")));
    }
    assert_untouched(&e, waiting, "pending").await;
    assert_eq!(e.job(job).await.0, "at_store");
    // Nor does it read another tenant's stored answer.
    assert_eq!(stop(&e, shelf, true).await, held("store"));
    let (status, _) = stop_call(e.internal_app(), shelf, "k", stop_body(Uuid::new_v4(), true)).await;
    assert_eq!(status, 404);
    e.done().await;
}

#[tokio::test]
async fn nothing_dispatches_a_parcel_stopped_at_the_hub() {
    let Some(e) = Env::new(10).await else { return };
    let shipment = e.shipment(1).await;
    assert_eq!(stop(&e, shipment, true).await, held("hub"));
    let queue = PgDispatchQueueRepository::new(e.pool.clone());
    let state = e.state();
    let tenant = TenantId::from_uuid(e.tenant);

    assert!(matches!(e.reserve(shipment).await, Reserve::Refused(Refusal::ShipmentNotEligible(_))));
    hub_asks(&e, shipment).await;
    assert_eq!(carrier_bookings(&e, shipment).await, 0);
    assert!(state.offer_service.broadcast(tenant.clone(), shipment).await.is_err());
    let rider = e.rider(e.store).await;
    let cmd = QuickDispatchCommand { shipment_id: shipment, preferred_driver_id: Some(rider) };
    assert!(state.dispatch_service.quick_dispatch(tenant, cmd).await.is_err());
    assert!(!queue.claim_for_dispatch(shipment).await.expect("claim"));
    let outcome = queue
        .requeue_rescheduled(e.tenant, Uuid::new_v4(), Utc::now(), shipment, Utc::now() + chrono::Duration::days(1))
        .await
        .expect("reschedule");
    assert_eq!(outcome, RescheduleOutcome::Cancelled);
    assert_eq!(queue_state(&e.pool, shipment).await.0, "cancelled");
    assert_eq!(e.count("SELECT COUNT(*) FROM dispatch.driver_assignments").await, 0);
    e.done().await;
}

#[tokio::test]
async fn simultaneous_stops_record_one() {
    let Some(e) = Env::new(20).await else { return };
    for north in 1..5 {
        let shipment = e.shipment(north).await;
        if north % 2 == 0 {
            e.job_of(shipment).await;
        }
        let (a, b) = tokio::join!(stop(&e, shipment, true), stop(&e, shipment, true));
        assert_eq!((a, b), (held("hub"), held("hub")));
        assert_eq!(stops_of(&e, shipment).await, 1);
    }
    e.done().await;
}

#[tokio::test]
async fn a_stop_and_a_scan_out_to_a_rider_never_both_win() {
    let Some(e) = Env::new(20).await else { return };
    for north in 1..9 {
        let (shipment, job) = e.shelved(north).await;
        let rider = e.rider(e.store).await;
        e.batch(rider, &[job]).await;
        let (stopped, ()) = tokio::join!(
            stop(&e, shipment, false),
            e.scan(job, shipment, "with_rider", Some(rider), 2),
        );
        let status = e.job(job).await.0;
        if stopped == held("store") {
            assert_eq!(status, "return_pending");
        } else {
            assert_eq!(stopped, refused("with_rider"));
            assert_eq!(status, "out_for_delivery");
        }
    }
    e.done().await;
}
