//! The first driver's hub drop, against a real database.
//!
//! Needs Postgres with driver-ops' migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::sync::Arc;

use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_driver_ops::application::commands::CompleteTaskCommand;
use logisticos_driver_ops::application::services::TaskService;
use logisticos_driver_ops::domain::repositories::{JobDropRepository, TaskRepository};
use logisticos_driver_ops::domain::value_objects::leave_policy::PenaltyPolicy;
use logisticos_driver_ops::infrastructure::db::{
    PgDriverRepository, PgHubDropStore, PgJobDropRepository, PgLocationRepository, PgTaskRepository,
};
use logisticos_driver_ops::infrastructure::messaging::hub_drop_consumer::{handle_hub_scan, handle_store_updated};
use logisticos_events::{producer::KafkaProducer, Event};
use logisticos_types::{DriverId, TenantId};

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(12).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set: Postgres provisioning failed."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

struct Job {
    driver: Uuid,
    shipment: Uuid,
    pickup: Uuid,
    delivery: Uuid,
}

async fn driver(pool: &PgPool, tenant: Uuid, driver_type: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO driver_ops.drivers (id, tenant_id, user_id, first_name, last_name, phone, driver_type)
         VALUES ($1, $2, $1, 'T', 'D', '+630000000', $3)",
    )
    .bind(id).bind(tenant).bind(driver_type)
    .execute(pool).await.expect("seed driver");
    id
}

async fn task(pool: &PgPool, driver: Uuid, route: Uuid, shipment: Uuid, kind: &str, status: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO driver_ops.tasks
            (driver_id, route_id, shipment_id, task_type, sequence, status, address_line1, city,
             customer_name, customer_phone, payout_cents, created_at)
         VALUES ($1, $2, $3, $4, 1, $5, 'a', 'b', 'c', 'p', 5000, NOW() - INTERVAL '1 hour')
         RETURNING id",
    )
    .bind(driver).bind(route).bind(shipment).bind(kind).bind(status)
    .fetch_one(pool).await.expect("seed task")
}

/// A booking with both legs on one driver, the pickup in the given state.
async fn job_for(pool: &PgPool, tenant: Uuid, driver_type: &str, pickup_status: &str) -> Job {
    let driver = driver(pool, tenant, driver_type).await;
    let (route, shipment) = (Uuid::new_v4(), Uuid::new_v4());
    let pickup = task(pool, driver, route, shipment, "pickup", pickup_status).await;
    let delivery = task(pool, driver, route, shipment, "delivery", "pending").await;
    Job { driver, shipment, pickup, delivery }
}

async fn job(pool: &PgPool, tenant: Uuid) -> Job {
    job_for(pool, tenant, "full_time", "completed").await
}

fn store_event(tenant: Uuid, carrier: Uuid, status: &str, version: i64) -> serde_json::Value {
    let data = serde_json::json!({
        "carrier_id": carrier, "tenant_id": tenant, "name": "Corner", "status": status,
        "lat": 25.0, "lng": 55.0, "daily_capacity": 10, "max_weight_g": 5000,
        "version": version, "updated_at": "2026-12-23T00:00:00Z",
    });
    serde_json::to_value(Event::new("carrier", "partner.store.updated", tenant, data)).expect("event")
}

fn scan_event(tenant: Uuid, shipment: Uuid) -> serde_json::Value {
    let data = serde_json::json!({
        "piece_awb": "x", "master_awb": "x", "shipment_id": shipment, "tenant_id": tenant,
        "hub_id": Uuid::new_v4(), "scanned_by": Uuid::new_v4(),
        "server_timestamp": "2026-12-23T01:00:05Z",
    });
    serde_json::to_value(Event::new("hub-ops", "hub.piece.scanned_inbound", tenant, data)).expect("event")
}

async fn tenant_with_store(pool: &PgPool) -> (Uuid, PgHubDropStore) {
    let tenant = Uuid::new_v4();
    let store = PgHubDropStore::new(pool.clone());
    handle_store_updated(store_event(tenant, Uuid::new_v4(), "active", 1), &store).await.expect("store");
    (tenant, store)
}

async fn set_fee(store: &PgHubDropStore, tenant: Uuid, cents: i64) {
    store.add_fee(tenant, cents, "AED", None, Uuid::new_v4()).await.expect("fee");
}

async fn scan(store: &PgHubDropStore, tenant: Uuid, shipment: Uuid) {
    handle_hub_scan(scan_event(tenant, shipment), store, None).await.expect("scan");
}

async fn status(pool: &PgPool, task: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM driver_ops.tasks WHERE id = $1")
        .bind(task).fetch_one(pool).await.expect("status")
}

/// (amount, currency) of every fee paid for a shipment.
async fn fees(pool: &PgPool, shipment: Uuid) -> Vec<(i64, String)> {
    sqlx::query_as(
        "SELECT hub_drop_fee_cents, hub_drop_fee_currency FROM driver_ops.tasks
          WHERE shipment_id = $1 AND hub_drop_fee_cents IS NOT NULL",
    )
    .bind(shipment).fetch_all(pool).await.expect("fees")
}

/// What the earnings screen shows: (total over the days, deliveries, hub drop lines).
async fn earnings(pool: &PgPool, driver: Uuid) -> (i64, i64, Vec<(i64, Option<String>)>) {
    let from = chrono::Utc::now() - chrono::Duration::days(1);
    let to = chrono::Utc::now() + chrono::Duration::days(1);
    let days = PgTaskRepository::new(pool.clone()).daily_earnings(driver, from, to).await.expect("daily");
    let lines = PgJobDropRepository::new(pool.clone()).list_adjustments(driver, from, to).await.expect("lines");
    (
        days.iter().map(|d| d.total_cents).sum(),
        days.iter().map(|d| d.deliveries).sum(),
        lines.into_iter().filter(|l| l.kind == "hub_drop_fee").map(|l| (l.amount_cents, l.currency)).collect(),
    )
}

#[tokio::test]
async fn the_hub_scan_hands_the_delivery_over_and_pays_the_pickup_fee() {
    let Some(pool) = pool().await else { return };
    for driver_type in ["full_time", "part_time"] {
        let (tenant, store) = tenant_with_store(&pool).await;
        set_fee(&store, tenant, 700).await;
        let j = job_for(&pool, tenant, driver_type, "completed").await;

        scan(&store, tenant, j.shipment).await;

        assert_eq!(status(&pool, j.delivery).await, "handed_to_hub");
        assert_eq!(status(&pool, j.pickup).await, "completed");
        assert_eq!(fees(&pool, j.shipment).await, vec![(700, "AED".to_owned())]);
        assert_eq!(earnings(&pool, j.driver).await, (700, 0, vec![(700, Some("AED".into()))]), "{driver_type}");
    }
}

#[tokio::test]
async fn a_tenant_without_an_active_store_sees_no_change() {
    let Some(pool) = pool().await else { return };
    let store = PgHubDropStore::new(pool.clone());
    let tenant = Uuid::new_v4();
    // A store that applied, one that was paused, and another tenant's active one.
    handle_store_updated(store_event(tenant, Uuid::new_v4(), "applied", 1), &store).await.expect("applied");
    let paused = Uuid::new_v4();
    handle_store_updated(store_event(tenant, paused, "active", 1), &store).await.expect("active");
    handle_store_updated(store_event(tenant, paused, "paused", 2), &store).await.expect("paused");
    let _other = tenant_with_store(&pool).await;
    set_fee(&store, tenant, 700).await;
    let j = job(&pool, tenant).await;

    scan(&store, tenant, j.shipment).await;

    assert_eq!(status(&pool, j.delivery).await, "pending");
    assert!(fees(&pool, j.shipment).await.is_empty());
    assert_eq!(earnings(&pool, j.driver).await, (0, 0, vec![]));
    let recorded: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM driver_ops.hub_inbound_scans WHERE shipment_id = $1")
        .bind(j.shipment).fetch_one(&pool).await.expect("count");
    assert_eq!(recorded, 0);
}

#[tokio::test]
async fn an_older_store_update_changes_nothing() {
    let Some(pool) = pool().await else { return };
    let store = PgHubDropStore::new(pool.clone());
    let (tenant, carrier) = (Uuid::new_v4(), Uuid::new_v4());
    for (state, version, expected) in
        [("active", 2, true), ("paused", 1, true), ("suspended", 3, false), ("active", 2, false)]
    {
        handle_store_updated(store_event(tenant, carrier, state, version), &store).await.expect("apply");
        assert_eq!(store.has_active_store(tenant).await.expect("read"), expected, "{state} v{version}");
    }
}

#[tokio::test]
async fn repeated_and_concurrent_scans_pay_once() {
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    set_fee(&store, tenant, 700).await;
    let j = job(&pool, tenant).await;

    let mut runs = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (store, shipment) = (store.clone(), j.shipment);
        runs.spawn(async move { handle_hub_scan(scan_event(tenant, shipment), &store, None).await });
    }
    while let Some(r) = runs.join_next().await {
        r.expect("join").expect("scan");
    }
    scan(&store, tenant, j.shipment).await;

    assert_eq!(fees(&pool, j.shipment).await.len(), 1);
    assert_eq!(earnings(&pool, j.driver).await.0, 700);
}

#[tokio::test]
async fn a_later_leg_of_the_same_shipment_earns_no_second_fee() {
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    set_fee(&store, tenant, 700).await;
    let j = job(&pool, tenant).await;
    scan(&store, tenant, j.shipment).await;

    let second = driver(&pool, tenant, "full_time").await;
    let route = Uuid::new_v4();
    task(&pool, second, route, j.shipment, "pickup", "completed").await;
    let delivery = task(&pool, second, route, j.shipment, "delivery", "pending").await;
    scan(&store, tenant, j.shipment).await;

    assert_eq!(status(&pool, delivery).await, "handed_to_hub");
    assert_eq!(fees(&pool, j.shipment).await.len(), 1);
    assert_eq!(earnings(&pool, second).await.0, 0);
}

#[tokio::test]
async fn only_a_delivery_whose_own_pickup_is_done_is_handed_over() {
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    set_fee(&store, tenant, 700).await;

    // Pickup not done yet.
    let waiting = job_for(&pool, tenant, "full_time", "in_progress").await;
    // Sent out from a hub: a delivery with no pickup leg.
    let rider = driver(&pool, tenant, "full_time").await;
    let shipment = Uuid::new_v4();
    let from_hub = task(&pool, rider, Uuid::new_v4(), shipment, "delivery", "in_progress").await;
    // Another tenant's scan naming this tenant's shipment.
    let theirs = job(&pool, tenant).await;
    let (other, _) = tenant_with_store(&pool).await;

    scan(&store, tenant, waiting.shipment).await;
    scan(&store, tenant, shipment).await;
    scan(&store, other, theirs.shipment).await;

    assert_eq!(status(&pool, waiting.delivery).await, "pending");
    assert_eq!(status(&pool, from_hub).await, "in_progress");
    assert_eq!(status(&pool, theirs.delivery).await, "pending");
}

#[tokio::test]
async fn without_a_fee_row_the_leg_still_closes_and_nothing_is_paid() {
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    // One that is not yet in force.
    store.add_fee(tenant, 700, "AED", Some(chrono::Utc::now() + chrono::Duration::days(1)), Uuid::new_v4())
        .await.expect("fee");
    let j = job(&pool, tenant).await;

    scan(&store, tenant, j.shipment).await;

    assert_eq!(status(&pool, j.delivery).await, "handed_to_hub");
    assert!(fees(&pool, j.shipment).await.is_empty());
    assert_eq!(earnings(&pool, j.driver).await, (0, 0, vec![]));
}

#[tokio::test]
async fn the_fee_history_is_append_only_and_the_latest_in_force_applies() {
    let Some(pool) = pool().await else { return };
    let store = PgHubDropStore::new(pool.clone());
    let tenant = Uuid::new_v4();
    assert!(store.current_fee(tenant).await.expect("read").is_none());
    set_fee(&store, tenant, 500).await;
    set_fee(&store, tenant, 700).await;
    store.add_fee(tenant, 900, "AED", Some(chrono::Utc::now() + chrono::Duration::days(1)), Uuid::new_v4())
        .await.expect("later");
    assert_eq!(store.current_fee(tenant).await.expect("read").map(|f| f.amount_cents), Some(700));

    for sql in [
        "UPDATE driver_ops.hub_drop_fees SET amount_cents = 1 WHERE tenant_id = $1",
        "DELETE FROM driver_ops.hub_drop_fees WHERE tenant_id = $1",
    ] {
        sqlx::query(sql).bind(tenant).execute(&pool).await.expect_err(sql);
    }
}

#[tokio::test]
async fn a_handed_leg_is_neither_open_completed_nor_failed() {
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    let j = job(&pool, tenant).await;
    let repo = PgTaskRepository::new(pool.clone());
    let mut stale = repo.find_by_id(j.delivery).await.expect("read").expect("task");
    scan(&store, tenant, j.shipment).await;

    let now = repo.find_by_id(j.delivery).await.expect("read").expect("task");
    assert!(!now.is_open());
    assert_eq!(now.status.as_str(), "handed_to_hub");
    stale.fail("late".into());
    repo.save(&stale).await.expect_err("an ended task stays ended");
    assert_eq!(repo.cancel_all_for_driver(&TenantId::from_uuid(tenant), &DriverId::from_uuid(j.driver)).await.expect("cancel"), 0);
    assert!(repo.driver_phone_on_shipment(j.shipment).await.expect("phone").is_none());

    // Manifest and tenant summary count the pickup only.
    let tid = TenantId::from_uuid(tenant);
    let today = chrono::Utc::now().date_naive();
    let summary = repo.tenant_summary(&tid, today).await.expect("summary");
    assert_eq!((summary.total_completed, summary.total_failed), (0, 0));
    assert_eq!(summary.total_assigned, 0);
    let manifest = repo.list_manifest(&tid, None, today).await.expect("manifest");
    assert!(manifest.iter().all(|e| e.task_type != "delivery"), "{manifest:?}");
}

/// The scan can be read before the driver's app has synced the pickup.
#[tokio::test]
async fn a_pickup_completed_after_the_scan_hands_the_delivery_over() {
    use rdkafka::mocking::MockCluster;
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    set_fee(&store, tenant, 700).await;
    let j = job_for(&pool, tenant, "part_time", "in_progress").await;
    scan(&store, tenant, j.shipment).await;
    assert_eq!(status(&pool, j.delivery).await, "pending");

    let cluster = MockCluster::new(1).expect("mock broker");
    let tasks = TaskService::new(
        Arc::new(PgTaskRepository::new(pool.clone())),
        Arc::new(PgDriverRepository::new(pool.clone())),
        Arc::new(PgJobDropRepository::new(pool.clone())),
        Arc::new(PgLocationRepository::new(pool.clone())),
        Arc::new(KafkaProducer::new(&cluster.bootstrap_servers()).expect("producer")),
        PenaltyPolicy {
            grace_minutes: 10,
            drop_fee_pct: 0,
            waiting_fee_cents_per_hour: 0,
            drop_counts_as_declines: 1,
        },
    )
    .with_hub_drops(store.clone());

    tasks
        .complete_task(
            &DriverId::from_uuid(j.driver),
            &TenantId::from_uuid(tenant),
            CompleteTaskCommand { task_id: j.pickup, pod_id: None, pop_id: Some(Uuid::new_v4()), cod_collected_cents: None },
        )
        .await
        .expect("complete");

    assert_eq!(status(&pool, j.delivery).await, "handed_to_hub");
    assert_eq!(fees(&pool, j.shipment).await.len(), 1);
}

fn ago(minutes: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() - chrono::Duration::minutes(minutes)
}

/// A scan published at `published`, with the scanner's own time if given.
async fn scan_at(
    store: &PgHubDropStore,
    tenant: Uuid,
    shipment: Uuid,
    published: chrono::DateTime<chrono::Utc>,
    device: Option<chrono::DateTime<chrono::Utc>>,
) {
    let mut event = scan_event(tenant, shipment);
    event["time"] = serde_json::json!(published);
    if let Some(d) = device {
        event["data"]["device_timestamp"] = serde_json::json!(d.to_rfc3339());
    }
    handle_hub_scan(event, store, None).await.expect("scan");
}

/// A leg created `minutes` ago: (pickup, delivery).
async fn leg(pool: &PgPool, driver: Uuid, shipment: Uuid, pickup: &str, minutes: i64) -> (Uuid, Uuid) {
    let route = Uuid::new_v4();
    let p = task(pool, driver, route, shipment, "pickup", pickup).await;
    let d = task(pool, driver, route, shipment, "delivery", "pending").await;
    sqlx::query("UPDATE driver_ops.tasks SET created_at = $2 WHERE route_id = $1")
        .bind(route).bind(ago(minutes)).execute(pool).await.expect("backdate");
    (p, d)
}

async fn complete(pool: &PgPool, store: &PgHubDropStore, tenant: Uuid, shipment: Uuid, pickup: Uuid) {
    sqlx::query("UPDATE driver_ops.tasks SET status = 'completed', completed_at = NOW() WHERE id = $1")
        .bind(pickup).execute(pool).await.expect("complete");
    store.close(tenant, shipment).await.expect("close");
}

#[tokio::test]
async fn a_later_leg_out_of_the_hub_is_left_alone() {
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    set_fee(&store, tenant, 700).await;
    let j = job(&pool, tenant).await;
    let first_scan = ago(45);
    scan_at(&store, tenant, j.shipment, first_scan, None).await;
    assert_eq!(status(&pool, j.delivery).await, "handed_to_hub");

    // The same driver takes it out again: collect at the hub, deliver.
    let (pickup, delivery) = leg(&pool, j.driver, j.shipment, "pending", 30).await;
    scan_at(&store, tenant, j.shipment, first_scan, None).await;
    assert_eq!(status(&pool, delivery).await, "pending", "before its pickup");
    complete(&pool, &store, tenant, j.shipment, pickup).await;
    assert_eq!(status(&pool, delivery).await, "pending", "after its pickup");
    scan_at(&store, tenant, j.shipment, ago(50), None).await;
    assert_eq!(status(&pool, delivery).await, "pending", "a late older scan");
    assert_eq!(fees(&pool, j.shipment).await.len(), 1);
}

#[tokio::test]
async fn a_scan_read_late_counts_from_when_it_happened() {
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    let cases = [
        // (published, scanner's time): the leg below was created 30 minutes ago.
        (ago(60), None),
        (ago(0), Some(ago(60))),
        // A scanner clock running ahead is not believed.
        (ago(60), Some(ago(-24 * 60))),
    ];
    for (published, device) in cases {
        let rider = driver(&pool, tenant, "full_time").await;
        let shipment = Uuid::new_v4();
        let (_, delivery) = leg(&pool, rider, shipment, "completed", 30).await;
        scan_at(&store, tenant, shipment, published, device).await;
        assert_eq!(status(&pool, delivery).await, "pending", "{published} {device:?}");
    }
}

#[tokio::test]
async fn a_second_scan_after_a_return_ends_the_second_leg() {
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    set_fee(&store, tenant, 700).await;
    let j = job(&pool, tenant).await;
    scan_at(&store, tenant, j.shipment, ago(45), None).await;
    let (_, delivery) = leg(&pool, j.driver, j.shipment, "completed", 30).await;

    scan_at(&store, tenant, j.shipment, ago(1), None).await;

    assert_eq!(status(&pool, delivery).await, "handed_to_hub");
    assert_eq!(fees(&pool, j.shipment).await.len(), 1);
    assert_eq!(earnings(&pool, j.driver).await.0, 700);
}

#[tokio::test]
async fn an_older_scan_does_not_move_the_scan_time_back() {
    let Some(pool) = pool().await else { return };
    let (tenant, store) = tenant_with_store(&pool).await;
    let rider = driver(&pool, tenant, "full_time").await;
    let shipment = Uuid::new_v4();
    let (pickup, delivery) = leg(&pool, rider, shipment, "in_progress", 30).await;

    scan_at(&store, tenant, shipment, ago(10), None).await;
    scan_at(&store, tenant, shipment, ago(60), None).await;
    complete(&pool, &store, tenant, shipment, pickup).await;

    assert_eq!(status(&pool, delivery).await, "handed_to_hub");
}

#[tokio::test]
async fn cancelling_a_drivers_tasks_stays_inside_the_tenant() {
    let Some(pool) = pool().await else { return };
    let (tenant, _) = tenant_with_store(&pool).await;
    let j = job(&pool, tenant).await;
    let repo = PgTaskRepository::new(pool.clone());
    let driver = DriverId::from_uuid(j.driver);

    let other = TenantId::from_uuid(Uuid::new_v4());
    assert_eq!(repo.cancel_all_for_driver(&other, &driver).await.expect("other tenant"), 0);
    assert_eq!(status(&pool, j.delivery).await, "pending");

    let own = TenantId::from_uuid(tenant);
    assert_eq!(repo.cancel_all_for_driver(&own, &driver).await.expect("own tenant"), 1);
    assert_eq!(status(&pool, j.delivery).await, "cancelled");
    assert_eq!(status(&pool, j.pickup).await, "completed");
    assert_eq!(repo.cancel_all_for_driver(&own, &driver).await.expect("repeat"), 0);
}
