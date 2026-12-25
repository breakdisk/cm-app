//! Shipment status for parcels a neighborhood store carries, against a real
//! database. The delivery and store events arrive on three topics, so every
//! interleaving that keeps each topic's own order must end in the same status.
//!
//! Needs Postgres with order-intake's migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::sync::{atomic::{AtomicU32, Ordering}, LazyLock};

use chrono::{Duration, Utc};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_events::{topics, Event};
use logisticos_order_intake::{
    application::services::shipment_service::ShipmentRepository,
    domain::{
        entities::shipment::{PaymentRequirement, Shipment},
        value_objects::{GeocodingRecord, ServiceType, ShipmentWeight},
    },
    infrastructure::{db::PgShipmentRepository, messaging::status_consumer::handle},
};
use logisticos_types::{
    awb::{Awb, ServiceCode, TenantCode},
    Address, CustomerId, MerchantId, ShipmentId, ShipmentStatus, TenantId,
};

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(2).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set: Postgres provisioning failed. \
                 These tests guard which tenant may move a shipment; they must not be skipped here."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

/// These tests seed well over a thousand shipments, so random numbers would now
/// and then repeat. Counts up from a random start, above the range that the
/// other test files draw from.
fn next_awb_number() -> u32 {
    static START: LazyLock<u32> = LazyLock::new(|| Uuid::new_v4().as_u128() as u32 % 999_999);
    static USED: AtomicU32 = AtomicU32::new(0);
    9_000_001 + (*START + USED.fetch_add(1, Ordering::Relaxed)) % 999_999
}

fn shipment(tenant: Uuid) -> Shipment {
    let addr = Address {
        line1: "1 Seed Street".into(),
        line2: None,
        barangay: None,
        city: "Manila".into(),
        province: "Metro Manila".into(),
        postal_code: "1000".into(),
        country_code: "PH".into(),
        coordinates: None,
    };
    let now = Utc::now();
    let tenant_code = TenantCode::new("TST").expect("tenant code");
    Shipment {
        id: ShipmentId::new(),
        tenant_id: TenantId::from_uuid(tenant),
        merchant_id: MerchantId::from_uuid(Uuid::new_v4()),
        customer_id: CustomerId::new(),
        customer_name: "Test Customer".into(),
        customer_phone: "+639171234567".into(),
        customer_email: None,
        booked_by_customer: false,
        auto_dispatch: true,
        awb: Awb::generate(&tenant_code, ServiceCode::Standard, next_awb_number()),
        piece_count: 1,
        status: ShipmentStatus::Pending,
        service_type: ServiceType::Standard,
        origin: addr.clone(),
        destination: addr,
        weight: ShipmentWeight::from_grams(1000),
        dimensions: None,
        declared_value: None,
        cod_amount: None,
        special_instructions: None,
        external_order_id: None,
        merchant_reference: None,
        source_platform: None,
        payment_intent_id: None,
        payment_status: PaymentRequirement::NotRequired,
        pending_dispatch_events: None,
        idempotency_key: None,
        created_at: now,
        updated_at: now,
        scheduled_pickup_at: None,
        sla_due_at: None,
        cancellation_policy_version: None,
        booking_amount_cents: None,
        booking_currency: None,
        dest_geocoding: GeocodingRecord::unknown(),
        dest_parts: Default::default(),
    }
}

async fn status_of(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM order_intake.shipments WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("status")
}

async fn timeline_rows(pool: &PgPool, id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM order_intake.shipment_events WHERE shipment_id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("count")
}

/// A shipment the hub holds. Returns (tenant, id).
async fn seed(pool: &PgPool) -> (Uuid, Uuid) {
    let tenant = Uuid::new_v4();
    let s = shipment(tenant);
    let id = s.id.inner();
    PgShipmentRepository { pool: pool.clone() }.save(&s).await.expect("seed shipment");
    sqlx::query("UPDATE order_intake.shipments SET status = 'at_hub' WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .expect("at hub");
    (tenant, id)
}

/// One event of the story. `at` is when it happened, in seconds.
#[derive(Debug, Clone, Copy)]
enum Ev {
    Job { at: i64, v: i64, status: &'static str, attempt: i32, reason: Option<&'static str> },
    Parcel { at: i64, v: i64, status: &'static str },
    /// driver-ops' `delivery.failed`.
    Failed { at: i64 },
    Delivered { at: i64 },
}

const fn job(at: i64, v: i64, status: &'static str, attempt: i32) -> Ev {
    Ev::Job { at, v, status, attempt, reason: None }
}
const fn parcel(at: i64, v: i64, status: &'static str) -> Ev {
    Ev::Parcel { at, v, status }
}

struct Run {
    tenant: Uuid,
    shipment: Uuid,
    job: Uuid,
    start: chrono::DateTime<Utc>,
}

impl Run {
    async fn new(pool: &PgPool) -> Self {
        let (tenant, shipment) = seed(pool).await;
        Self { tenant, shipment, job: Uuid::new_v4(), start: Utc::now() - Duration::hours(1) }
    }

    /// The message as published. The same `ev` gives the same bytes, so
    /// sending it twice is a redelivery.
    fn message(&self, ev: Ev) -> (&'static str, Vec<u8>) {
        let time = |at: i64| self.start + Duration::seconds(at);
        let (topic, at, seed, data) = match ev {
            Ev::Job { at, v, status, attempt, reason } => (topics::PARTNER_JOB_CHANGED, at, 1000 + v, serde_json::json!({
                "job_id": self.job, "tenant_id": self.tenant, "shipment_id": self.shipment, "awb": "A",
                "carrier_id": Uuid::nil(), "status": status, "attempt_no": attempt, "rate_id": Uuid::nil(),
                "delivery_fee_cents": 1, "failed_attempt_fee_cents": 0, "currency": "AED",
                "reason": reason, "version": v, "occurred_at": time(at),
            })),
            Ev::Parcel { at, v, status } => (topics::STORE_PARCEL_CHANGED, at, 2000 + v, serde_json::json!({
                "store_parcel_id": self.job, "job_id": self.job, "tenant_id": self.tenant,
                "shipment_id": self.shipment, "awb": "A", "hub_id": Uuid::nil(), "carrier_id": Uuid::nil(),
                "status": status, "device_timestamp": time(at - 1), "version": v, "occurred_at": time(at),
            })),
            Ev::Failed { at } => (topics::DELIVERY_FAILED, at, 3000 + at, serde_json::json!({ "shipment_id": self.shipment })),
            Ev::Delivered { at } => (topics::DELIVERY_COMPLETED, at, 4000 + at, serde_json::json!({ "shipment_id": self.shipment })),
        };
        let mut event = Event::new("t", "t", self.tenant, data);
        event.id = Uuid::from_u128(self.shipment.as_u128() ^ seed as u128);
        event.time = time(at);
        (topic, serde_json::to_vec(&event).expect("payload"))
    }

    async fn send(&self, pool: &PgPool, ev: Ev) {
        let (topic, payload) = self.message(ev);
        handle(pool, topic, &payload).await.expect("handled");
    }
}

/// Every merge of the streams that keeps each stream's own order.
fn interleavings(streams: &[Vec<Ev>]) -> Vec<Vec<Ev>> {
    if streams.iter().all(Vec::is_empty) {
        return vec![Vec::new()];
    }
    let mut all = Vec::new();
    for (i, stream) in streams.iter().enumerate() {
        let Some((head, _)) = stream.split_first() else { continue };
        let mut rest = streams.to_vec();
        rest[i].remove(0);
        for mut tail in interleavings(&rest) {
            tail.insert(0, *head);
            all.push(tail);
        }
    }
    all
}

async fn every_order_ends_in(pool: &PgPool, expected: &str, streams: &[Vec<Ev>]) {
    let mut wrong = Vec::new();
    let orders = interleavings(streams);
    for order in &orders {
        let run = Run::new(pool).await;
        for ev in order {
            run.send(pool, *ev).await;
        }
        let got = status_of(pool, run.shipment).await;
        if got != expected {
            wrong.push((got, order.clone()));
        }
    }
    assert!(wrong.is_empty(), "{} of {} orders wrong, e.g. {:?}", wrong.len(), orders.len(), wrong.first());
}

#[tokio::test]
async fn a_failed_attempt_with_attempts_left_is_delivery_attempted_in_every_order() {
    let Some(pool) = pool().await else { return };
    every_order_ends_in(&pool, "delivery_attempted", &[
        vec![job(5, 1, "assigned", 0), job(11, 2, "out_for_delivery", 0), job(21, 3, "failed", 1)],
        vec![parcel(2, 1, "received"), parcel(10, 2, "with_rider"), parcel(22, 3, "failed")],
        vec![Ev::Failed { at: 20 }],
    ]).await;
}

#[tokio::test]
async fn the_second_scan_out_is_out_for_delivery_again_in_every_order() {
    let Some(pool) = pool().await else { return };
    every_order_ends_in(&pool, "out_for_delivery", &[
        vec![job(21, 3, "failed", 1), job(31, 4, "at_store", 1), job(40, 5, "assigned", 1)],
        vec![parcel(10, 2, "with_rider"), parcel(22, 3, "failed"), parcel(30, 4, "received"), parcel(50, 5, "with_rider")],
        vec![Ev::Failed { at: 20 }],
    ]).await;
}

#[tokio::test]
async fn the_last_failed_attempt_is_failed_in_every_order() {
    let Some(pool) = pool().await else { return };
    every_order_ends_in(&pool, "failed", &[
        vec![job(21, 3, "failed", 1), job(31, 4, "at_store", 1), job(61, 5, "return_pending", 2)],
        vec![parcel(10, 2, "with_rider"), parcel(30, 4, "received"), parcel(50, 5, "with_rider"), parcel(62, 6, "return_pending")],
        vec![Ev::Failed { at: 20 }, Ev::Failed { at: 60 }],
    ]).await;
}

#[tokio::test]
async fn the_hub_scan_back_is_returned_in_every_order() {
    let Some(pool) = pool().await else { return };
    every_order_ends_in(&pool, "returned", &[
        vec![job(61, 5, "return_pending", 3), job(71, 6, "returned", 3)],
        vec![parcel(50, 5, "with_rider"), parcel(62, 6, "return_pending"), parcel(70, 7, "returned")],
        vec![Ev::Failed { at: 60 }],
    ]).await;
}

#[tokio::test]
async fn a_returned_shipment_given_to_another_store_goes_out_again() {
    let Some(pool) = pool().await else { return };
    let mut run = Run::new(&pool).await;
    let first = run.job;
    run.send(&pool, parcel(70, 7, "returned")).await;
    run.send(&pool, job(71, 6, "returned", 3)).await;
    assert_eq!(status_of(&pool, run.shipment).await, "returned");

    run.job = Uuid::new_v4();
    run.send(&pool, job(80, 1, "assigned", 0)).await;
    run.send(&pool, parcel(85, 1, "received")).await;
    assert_eq!(status_of(&pool, run.shipment).await, "returned", "still on a shelf");
    run.send(&pool, parcel(90, 2, "with_rider")).await;
    assert_eq!(status_of(&pool, run.shipment).await, "out_for_delivery");

    // The first job has no more say.
    let second = std::mem::replace(&mut run.job, first);
    run.send(&pool, job(72, 7, "returned", 3)).await;
    assert_eq!(status_of(&pool, run.shipment).await, "out_for_delivery");

    run.job = second;
    run.send(&pool, job(100, 2, "failed", 1)).await;
    assert_eq!(status_of(&pool, run.shipment).await, "delivery_attempted");
    run.send(&pool, parcel(110, 3, "returned")).await;
    assert_eq!(status_of(&pool, run.shipment).await, "returned");
    run.send(&pool, job(120, 3, "at_store", 1)).await;
    assert_eq!(status_of(&pool, run.shipment).await, "returned", "its own return is final");
}

#[tokio::test]
async fn the_delivery_event_still_delivers() {
    let Some(pool) = pool().await else { return };
    every_order_ends_in(&pool, "delivered", &[
        vec![job(11, 2, "out_for_delivery", 0), job(21, 3, "delivered", 0)],
        vec![parcel(10, 2, "with_rider"), parcel(22, 3, "delivered")],
        vec![Ev::Delivered { at: 20 }],
    ]).await;
}

#[tokio::test]
async fn each_status_step_is_on_the_timeline_once_with_the_scan_time() {
    let Some(pool) = pool().await else { return };
    let run = Run::new(&pool).await;
    for ev in [
        parcel(2, 1, "received"),
        parcel(10, 2, "with_rider"),
        parcel(10, 2, "with_rider"),
        Ev::Failed { at: 20 },
        job(21, 3, "failed", 1),
        job(21, 3, "failed", 1),
    ] {
        run.send(&pool, ev).await;
    }
    let rows: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT from_status, to_status, metadata->>'device_timestamp', metadata->>'location'
           FROM order_intake.shipment_events WHERE shipment_id = $1 ORDER BY created_at",
    )
    .bind(run.shipment)
    .fetch_all(&pool)
    .await
    .expect("timeline");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[0].0.as_str(), rows[0].1.as_str()), ("at_hub", "out_for_delivery"));
    assert!(rows[0].2.is_some(), "the scan's device time");
    assert_eq!(rows[0].3.as_deref(), Some("Manila"));
    assert_eq!(rows[1].1, "delivery_attempted");
    assert!(rows[1].2.is_none(), "a server-side change has no device time");
}

#[tokio::test]
async fn a_shipment_no_store_holds_fails_as_before() {
    let Some(pool) = pool().await else { return };
    let run = Run::new(&pool).await;
    run.send(&pool, Ev::Failed { at: 20 }).await;
    assert_eq!(status_of(&pool, run.shipment).await, "failed");
    assert_eq!(timeline_rows(&pool, run.shipment).await, 1);

    // A store job that ended before it left the hub no longer counts.
    let run = Run::new(&pool).await;
    run.send(&pool, job(1, 1, "reserved", 0)).await;
    run.send(&pool, job(2, 2, "cancelled", 0)).await;
    run.send(&pool, Ev::Failed { at: 20 }).await;
    assert_eq!(status_of(&pool, run.shipment).await, "failed");
}

#[tokio::test]
async fn a_return_that_was_not_a_last_attempt_does_not_fail_the_shipment() {
    let Some(pool) = pool().await else { return };
    for (reason, attempt) in [("shipment_cancelled", 1), ("missing", 1), ("damaged", 0)] {
        let run = Run::new(&pool).await;
        run.send(&pool, parcel(10, 2, "with_rider")).await;
        run.send(&pool, Ev::Job { at: 30, v: 4, status: "return_pending", attempt, reason: Some(reason) }).await;
        assert_eq!(status_of(&pool, run.shipment).await, "out_for_delivery", "{reason}");
    }
}

#[tokio::test]
async fn a_cancelled_shipment_stays_cancelled() {
    let Some(pool) = pool().await else { return };
    let run = Run::new(&pool).await;
    sqlx::query("UPDATE order_intake.shipments SET status = 'cancelled' WHERE id = $1")
        .bind(run.shipment).execute(&pool).await.expect("cancel");
    run.send(&pool, parcel(10, 2, "with_rider")).await;
    run.send(&pool, parcel(70, 7, "returned")).await;
    assert_eq!(status_of(&pool, run.shipment).await, "cancelled");
}

#[tokio::test]
async fn another_tenants_store_events_change_nothing() {
    let Some(pool) = pool().await else { return };
    let run = Run::new(&pool).await;
    let stranger = Run { tenant: Uuid::new_v4(), ..run };
    stranger.send(&pool, parcel(10, 2, "with_rider")).await;
    stranger.send(&pool, job(21, 3, "failed", 1)).await;
    assert_eq!(status_of(&pool, stranger.shipment).await, "at_hub");
    let held: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM order_intake.store_jobs WHERE shipment_id = $1")
        .bind(stranger.shipment).fetch_one(&pool).await.expect("count");
    assert_eq!(held, 0);
}

/// Two replicas can hold the cause and its consequence at the same moment.
#[tokio::test]
async fn delivery_failed_racing_the_store_events_never_leaves_it_failed() {
    let Some(pool) = PgPoolOptions::new()
        .max_connections(8)
        .connect(&std::env::var("DATABASE_URL").unwrap_or_default())
        .await
        .ok()
    else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unusable while CI is set");
        return;
    };
    for _ in 0..100 {
        let run = Run::new(&pool).await;
        tokio::join!(run.send(&pool, Ev::Failed { at: 20 }), run.send(&pool, job(21, 3, "failed", 1)));
        assert_eq!(status_of(&pool, run.shipment).await, "delivery_attempted");
    }
}

/// Before the job has reported the attempt: the shipment must not show failed
/// even for a moment.
#[tokio::test]
async fn delivery_failed_leaves_a_store_held_shipment_as_it_is() {
    let Some(pool) = pool().await else { return };
    let run = Run::new(&pool).await;
    run.send(&pool, parcel(10, 2, "with_rider")).await;
    run.send(&pool, Ev::Failed { at: 20 }).await;
    assert_eq!(status_of(&pool, run.shipment).await, "out_for_delivery");
}
