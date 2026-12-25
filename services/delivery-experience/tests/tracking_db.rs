//! Tracking against a real database: announced status changes, driver events
//! and the locking between them.
//!
//! Needs Postgres with delivery-experience's migrations applied. Skipped locally
//! when DATABASE_URL is unset; fatal in CI.

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_delivery_experience::{
    application::handlers::handle,
    domain::{
        entities::{TrackingRecord, TrackingStatus},
        repositories::TrackingRepository,
    },
    infrastructure::db::PgTrackingRepository,
};
use logisticos_events::{retry::Permanent, topics};

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set: Postgres provisioning failed. \
                 These tests guard what a customer is told; they must not be skipped here."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

struct Parcel {
    repo: PgTrackingRepository,
    pool: PgPool,
    tenant: Uuid,
    id: Uuid,
    awb: String,
    version: i64,
}

impl Parcel {
    fn new(pool: PgPool) -> Self {
        let id = Uuid::new_v4();
        Self {
            repo: PgTrackingRepository::new(pool.clone()),
            pool,
            tenant: Uuid::new_v4(),
            id,
            awb: format!("TRK-{}", id.simple()),
            version: 0,
        }
    }

    async fn send_as(&self, tenant: Uuid, topic: &str, data: Value) -> anyhow::Result<()> {
        handle(topic, &json!({ "tenant_id": tenant, "data": data }), &self.repo).await
    }

    async fn send(&self, topic: &str, data: Value) {
        self.send_as(self.tenant, topic, data).await.expect(topic);
    }

    async fn create(&self) {
        self.send(
            topics::SHIPMENT_CREATED,
            json!({
                "shipment_id": self.id,
                "merchant_id": Uuid::new_v4(),
                "origin_address": "Manila",
                "destination_address": "Cebu",
                "tracking_number": self.awb,
            }),
        )
        .await;
    }

    fn change(&self, from: &str, to: &str, version: i64) -> Value {
        json!({
            "shipment_id": self.id,
            "awb": self.awb,
            "from_status": from,
            "to_status": to,
            "version": version,
            "occurred_at": Utc::now() + Duration::seconds(version),
        })
    }

    async fn announce(&mut self, from: &str, to: &str) {
        self.version += 1;
        self.send(topics::SHIPMENT_STATUS_CHANGED, self.change(from, to, self.version)).await;
    }

    async fn driver_failed(&self, reason: &str) {
        self.send(
            topics::DELIVERY_FAILED,
            json!({ "shipment_id": self.id, "reason": reason, "failed_at": Utc::now() }),
        )
        .await;
    }

    async fn record(&self) -> TrackingRecord {
        self.repo
            .find_by_shipment_id(self.id)
            .await
            .expect("read")
            .expect("tracked")
    }

    async fn lines(&self) -> Vec<String> {
        self.record().await.status_history.into_iter().map(|e| e.description).collect()
    }

    async fn early_changes(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM tracking.early_status_changes WHERE shipment_id = $1")
            .bind(self.id)
            .fetch_one(&self.pool)
            .await
            .expect("count")
    }
}

#[tokio::test]
async fn a_box_voyage_reads_step_by_step() {
    let Some(pool) = pool().await else { return };
    let mut p = Parcel::new(pool);
    p.create().await;
    p.announce("pending", "confirmed").await;
    p.send(
        topics::DRIVER_ASSIGNED,
        json!({ "shipment_id": p.id, "driver_id": Uuid::new_v4() }),
    )
    .await;
    p.announce("confirmed", "pickup_assigned").await;
    p.announce("pickup_assigned", "picked_up").await;
    p.send(topics::PICKUP_CAPTURED, json!({ "shipment_id": p.id })).await;
    p.announce("picked_up", "at_hub").await;
    p.announce("at_hub", "in_transit").await;
    p.announce("in_transit", "customs_hold").await;
    p.announce("customs_hold", "in_transit").await;
    p.announce("in_transit", "at_hub").await;
    p.announce("at_hub", "out_for_delivery").await;
    p.announce("out_for_delivery", "delivered").await;
    p.send(
        topics::DELIVERY_COMPLETED,
        json!({
            "shipment_id": p.id,
            "driver_id": Uuid::new_v4(),
            "pod_id": Uuid::new_v4(),
            "completed_at": Utc::now(),
            "customer_name": "Ana",
        }),
    )
    .await;

    assert_eq!(
        p.lines().await,
        [
            "Order placed",
            "Shipment confirmed",
            "Driver assigned to your shipment",
            "Package picked up by driver",
            "Arrived at the hub",
            "Left the hub",
            "Held at customs",
            "Cleared customs",
            "Arrived at the hub",
            "Out for delivery",
            "Package delivered. Received by: Ana",
        ]
    );
    let record = p.record().await;
    assert_eq!(record.current_status, TrackingStatus::Delivered);
    assert!(record.pod_id.is_some() && record.delivered_at.is_some() && record.driver_id.is_some());
}

#[tokio::test]
async fn a_store_delivery_with_two_failed_attempts_and_a_return() {
    let Some(pool) = pool().await else { return };
    let mut p = Parcel::new(pool);
    p.create().await;
    p.announce("at_hub", "out_for_delivery").await;
    p.announce("out_for_delivery", "delivery_attempted").await;
    p.driver_failed("CUSTOMER_ABSENT").await;
    p.announce("delivery_attempted", "out_for_delivery").await;
    p.driver_failed("Gate was locked").await;
    p.announce("out_for_delivery", "delivery_attempted").await;
    p.announce("delivery_attempted", "returned").await;

    assert_eq!(
        p.lines().await,
        [
            "Order placed",
            "Out for delivery",
            "Delivery attempt #1 failed: customer absent",
            "Out for delivery",
            "Delivery attempt #2 failed: Gate was locked",
            "Returned to the sender",
        ]
    );
    let record = p.record().await;
    assert_eq!(record.current_status, TrackingStatus::Returned);
    assert_eq!((record.attempt_number, record.failure_reason), (2, None));
}

#[tokio::test]
async fn a_repeat_and_a_late_change_do_nothing() {
    let Some(pool) = pool().await else { return };
    let p = Parcel::new(pool);
    p.create().await;
    let late = p.change("picked_up", "at_hub", 1);
    let newer = p.change("at_hub", "out_for_delivery", 2);
    p.send(topics::SHIPMENT_STATUS_CHANGED, newer.clone()).await;
    p.send(topics::SHIPMENT_STATUS_CHANGED, newer).await;
    p.send(topics::SHIPMENT_STATUS_CHANGED, late).await;

    assert_eq!(p.lines().await, ["Order placed", "Out for delivery"]);
    assert_eq!(p.record().await.status_version, 2);
}

#[tokio::test]
async fn changes_announced_before_the_shipment_wait_for_it() {
    let Some(pool) = pool().await else { return };
    let p = Parcel::new(pool);
    // Sent newest first: they are applied in version order.
    p.send(topics::SHIPMENT_STATUS_CHANGED, p.change("picked_up", "at_hub", 3)).await;
    p.send(topics::SHIPMENT_STATUS_CHANGED, p.change("pickup_assigned", "picked_up", 2)).await;
    assert_eq!(p.early_changes().await, 2);

    p.create().await;
    let applied = ["Order placed", "Package picked up by driver", "Arrived at the hub"];
    assert_eq!(p.lines().await, applied);
    assert_eq!(p.early_changes().await, 0);

    p.create().await;
    assert_eq!(p.lines().await, applied);
    assert_eq!(p.record().await.current_status, TrackingStatus::InTransit);
}

#[tokio::test]
async fn another_tenant_changes_nothing() {
    let Some(pool) = pool().await else { return };
    let p = Parcel::new(pool);
    let other = Uuid::new_v4();
    let change = p.change("pending", "delivered", 1);

    // Kept early under the other tenant, it is not applied to this one.
    p.send_as(other, topics::SHIPMENT_STATUS_CHANGED, change.clone()).await.expect("kept");
    p.create().await;
    p.send_as(other, topics::SHIPMENT_STATUS_CHANGED, change).await.expect("ignored");
    let refused = p
        .send_as(other, topics::SHIPMENT_CONFIRMED, json!({ "shipment_id": p.id }))
        .await;

    assert!(refused.is_err_and(|e| Permanent::is(&e)));
    assert_eq!(p.lines().await, ["Order placed"]);
    assert_eq!(p.record().await.status_version, 0);
}

#[tokio::test]
async fn writes_at_the_same_time_lose_nothing() {
    let Some(pool) = pool().await else { return };
    let p = Parcel::new(pool);
    p.create().await;
    let driver = Uuid::new_v4();

    let (assigned, failed, announced) = tokio::join!(
        p.send_as(p.tenant, topics::DRIVER_ASSIGNED, json!({ "shipment_id": p.id, "driver_id": driver })),
        p.send_as(p.tenant, topics::DELIVERY_FAILED, json!({ "shipment_id": p.id, "reason": "NO_ONE_HOME" })),
        p.send_as(p.tenant, topics::SHIPMENT_STATUS_CHANGED, p.change("out_for_delivery", "delivery_attempted", 1)),
    );
    assigned.expect("assigned");
    failed.expect("failed");
    announced.expect("announced");

    let record = p.record().await;
    assert_eq!(record.driver_id, Some(driver));
    assert_eq!(record.status_version, 1);
    // Whichever ran first, the reason is on a line.
    assert!(record.status_history.iter().any(|e| e.description.ends_with("failed: no one home")));
}
