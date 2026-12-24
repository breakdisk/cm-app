//! The status consumer moves a shipment only for the tenant that owns it,
//! against a real database.
//!
//! Needs Postgres with order-intake's migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI, where a missing database means the
//! harness broke and a green pass over nothing would be worse than no test.

use chrono::Utc;
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_events::{topics, Event};
use logisticos_order_intake::{
    application::services::shipment_service::ShipmentRepository,
    domain::{
        entities::shipment::{PaymentRequirement, Shipment},
        value_objects::{GeocodingRecord, ServiceType, ShipmentWeight},
    },
    infrastructure::{
        db::PgShipmentRepository,
        messaging::status_consumer::{handle, start_status_consumer},
    },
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
        awb: Awb::generate(&tenant_code, ServiceCode::Standard, Uuid::new_v4().as_u128() as u32 % 9_000_000 + 1),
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

fn driver_assigned(event_tenant: Uuid, shipment_id: Uuid) -> Vec<u8> {
    let data = serde_json::json!({ "shipment_id": shipment_id });
    serde_json::to_vec(&Event::new("dispatch", "driver.assigned", event_tenant, data)).expect("payload")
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

#[tokio::test]
async fn an_event_from_another_tenant_does_not_move_the_shipment() {
    let Some(pool) = pool().await else { return };
    let repo = PgShipmentRepository { pool: pool.clone() };
    let owner = Uuid::new_v4();
    let s = shipment(owner);
    repo.save(&s).await.expect("save");
    let id = s.id.inner();

    let result = handle(&pool, topics::DRIVER_ASSIGNED, &driver_assigned(Uuid::new_v4(), id)).await;

    assert!(result.is_ok(), "skipped, not failed: the offset must still be committed");
    assert_eq!(status_of(&pool, id).await, "pending");
    assert_eq!(timeline_rows(&pool, id).await, 0, "no timeline row for a transition that did not happen");
}

#[tokio::test]
async fn an_event_with_a_nil_tenant_does_not_move_the_shipment() {
    let Some(pool) = pool().await else { return };
    let repo = PgShipmentRepository { pool: pool.clone() };
    let s = shipment(Uuid::new_v4());
    repo.save(&s).await.expect("save");
    let id = s.id.inner();

    handle(&pool, topics::DRIVER_ASSIGNED, &driver_assigned(Uuid::nil(), id)).await.expect("ok");
    assert_eq!(status_of(&pool, id).await, "pending");
}

#[tokio::test]
async fn an_event_from_the_owning_tenant_moves_the_shipment() {
    let Some(pool) = pool().await else { return };
    let repo = PgShipmentRepository { pool: pool.clone() };
    let owner = Uuid::new_v4();
    let s = shipment(owner);
    repo.save(&s).await.expect("save");
    let id = s.id.inner();

    handle(&pool, topics::DRIVER_ASSIGNED, &driver_assigned(owner, id)).await.expect("ok");

    assert_eq!(status_of(&pool, id).await, "pickup_assigned");
    assert_eq!(timeline_rows(&pool, id).await, 1);
}

#[tokio::test]
async fn a_container_event_from_another_tenant_does_not_move_a_shipment_by_awb() {
    let Some(pool) = pool().await else { return };
    let repo = PgShipmentRepository { pool: pool.clone() };
    let owner = Uuid::new_v4();
    let s = shipment(owner);
    repo.save(&s).await.expect("save");
    let id = s.id.inner();

    let data = serde_json::json!({ "master_awbs": [s.awb.as_str()] });
    let evt = |tenant| serde_json::to_vec(&Event::new("hub", "container.departed", tenant, data.clone())).expect("payload");

    handle(&pool, topics::CONTAINER_DEPARTED, &evt(Uuid::new_v4())).await.expect("ok");
    assert_eq!(status_of(&pool, id).await, "pending");

    handle(&pool, topics::CONTAINER_DEPARTED, &evt(owner)).await.expect("ok");
    assert_eq!(status_of(&pool, id).await, "in_transit");
}

/// An event as it was published at `secs_ago` seconds before now.
fn event_at(tenant: Uuid, shipment_id: Uuid, secs_ago: i64) -> Vec<u8> {
    let mut evt = Event::new("test", "status", tenant, serde_json::json!({ "shipment_id": shipment_id }));
    evt.time = Utc::now() - chrono::Duration::seconds(secs_ago);
    serde_json::to_vec(&evt).expect("payload")
}

async fn seeded(pool: &PgPool) -> (Uuid, Uuid) {
    let tenant = Uuid::new_v4();
    let s = shipment(tenant);
    PgShipmentRepository { pool: pool.clone() }.save(&s).await.expect("save");
    (tenant, s.id.inner())
}

#[tokio::test]
async fn the_same_event_applied_twice_leaves_one_timeline_row() {
    let Some(pool) = pool().await else { return };
    let (tenant, id) = seeded(&pool).await;
    let payload = event_at(tenant, id, 0);

    handle(&pool, topics::DELIVERY_COMPLETED, &payload).await.expect("first");
    handle(&pool, topics::DELIVERY_COMPLETED, &payload).await.expect("second");

    assert_eq!(status_of(&pool, id).await, "delivered");
    assert_eq!(timeline_rows(&pool, id).await, 1);
}

#[tokio::test]
async fn an_older_event_does_not_overwrite_a_newer_status() {
    let Some(pool) = pool().await else { return };
    let (tenant, id) = seeded(&pool).await;

    handle(&pool, topics::PICKUP_COMPLETED, &event_at(tenant, id, 0)).await.expect("pickup");
    handle(&pool, topics::DRIVER_ASSIGNED, &event_at(tenant, id, 60)).await.expect("late assignment");

    assert_eq!(status_of(&pool, id).await, "picked_up");
    assert_eq!(timeline_rows(&pool, id).await, 1);
}

#[tokio::test]
async fn a_delivery_is_recorded_even_if_a_newer_event_was_applied_first() {
    let Some(pool) = pool().await else { return };
    let (tenant, id) = seeded(&pool).await;

    handle(&pool, topics::DRIVER_ASSIGNED, &event_at(tenant, id, 0)).await.expect("assignment");
    handle(&pool, topics::DELIVERY_COMPLETED, &event_at(tenant, id, 60)).await.expect("delivery");

    assert_eq!(status_of(&pool, id).await, "delivered");
}

#[tokio::test]
async fn a_failure_reported_after_the_return_leaves_it_returned() {
    let Some(pool) = pool().await else { return };
    let (tenant, id) = seeded(&pool).await;
    sqlx::query("UPDATE order_intake.shipments SET status = 'returned' WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .expect("returned");

    handle(&pool, topics::DELIVERY_FAILED, &event_at(tenant, id, 0)).await.expect("late failure");

    assert_eq!(status_of(&pool, id).await, "returned");
}

#[tokio::test]
async fn an_unreadable_event_is_marked_as_not_worth_retrying() {
    let Some(pool) = pool().await else { return };
    let payload = serde_json::to_vec(&Event::new("t", "status", Uuid::new_v4(), serde_json::json!({}))).expect("payload");
    let err = handle(&pool, topics::DRIVER_ASSIGNED, &payload).await.expect_err("no shipment_id");
    assert!(logisticos_events::retry::Permanent::is(&err), "{err:#}");
}

/// The database refuses the first write. The consumer must run the event again
/// rather than move past it.
#[tokio::test]
async fn an_event_that_fails_once_is_applied_on_retry() {
    use rdkafka::{mocking::MockCluster, producer::{FutureProducer, FutureRecord}, ClientConfig};

    let Some(pool) = pool().await else { return };
    let (tenant, id) = seeded(&pool).await;
    // A sequence is not rolled back with the failed insert, so this fires once.
    let name = format!("fail_once_{}", id.simple());
    for sql in [
        format!("CREATE SEQUENCE order_intake.{name}"),
        format!(
            "CREATE FUNCTION order_intake.{name}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             IF NEW.shipment_id = '{id}' AND nextval('order_intake.{name}') = 1 THEN \
             RAISE EXCEPTION 'connection lost'; END IF; RETURN NEW; END $$"
        ),
        format!(
            "CREATE TRIGGER {name} BEFORE INSERT ON order_intake.shipment_events \
             FOR EACH ROW EXECUTE FUNCTION order_intake.{name}()"
        ),
    ] {
        sqlx::query(&sql).execute(&pool).await.expect("trigger");
    }

    let cluster = MockCluster::new(1).expect("mock broker");
    for t in [
        topics::DRIVER_ASSIGNED, topics::PICKUP_COMPLETED, topics::PICKUP_CAPTURED,
        topics::DELIVERY_ATTEMPTED, topics::DELIVERY_COMPLETED, topics::DELIVERY_FAILED,
        topics::HUB_PIECE_SCANNED_INBOUND, topics::CONTAINER_DEPARTED,
        topics::CONTAINER_CUSTOMS_HOLD, topics::CONTAINER_CUSTOMS_CLEARED,
        topics::CONTAINER_DECONSOLIDATED, topics::HUB_DISPATCH_REQUESTED,
        topics::HUB_CARRIER_BOOKING_REQUESTED, topics::CONSOLIDATION_PLAN_LOADED,
    ] {
        cluster.create_topic(t, 1, 1).expect("topic");
    }
    let brokers = cluster.bootstrap_servers();
    let producer: FutureProducer = ClientConfig::new().set("bootstrap.servers", &brokers).create().expect("producer");
    let payload = driver_assigned(tenant, id);
    producer
        .send(FutureRecord::to(topics::DRIVER_ASSIGNED).key("k").payload(&payload), std::time::Duration::from_secs(5))
        .await
        .expect("publish");

    let consumer = tokio::spawn({
        let pool = pool.clone();
        async move { start_status_consumer(&brokers, "t", pool, None).await }
    });
    for _ in 0..200 {
        if status_of(&pool, id).await == "pickup_assigned" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    consumer.abort();
    let status = status_of(&pool, id).await;
    for sql in [
        format!("DROP TRIGGER {name} ON order_intake.shipment_events"),
        format!("DROP FUNCTION order_intake.{name}()"),
        format!("DROP SEQUENCE order_intake.{name}"),
    ] {
        sqlx::query(&sql).execute(&pool).await.expect("cleanup");
    }
    assert_eq!(status, "pickup_assigned");
}
