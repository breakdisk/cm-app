//! The status relay and every path that changes a status, against a real
//! database (ADR-0023).
//!
//! Needs Postgres with order-intake's migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use std::{
    collections::HashSet,
    pin::Pin,
    sync::{Arc, LazyLock, Mutex},
};

use axum::Router;
use chrono::Utc;
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_events::{topics, Event};
use logisticos_order_intake::{
    application::{
        commands::{CancelShipmentCommand, RescheduleShipmentCommand},
        services::{
            shipment_service::{EventPublisher, NewShipmentEvent, ShipmentRepository, ShipmentService, StatusChange},
            stop_and_return::{stop_and_return, StopCommand},
        },
    },
    domain::{
        entities::shipment::{PaymentRequirement, Shipment},
        value_objects::{
            cancel_authority::{ActingAs, Actor},
            AwbGenerator, AwbGeneratorError, GeocodingRecord, ServiceType, ShipmentWeight,
        },
    },
    infrastructure::{
        db::PgShipmentRepository, external::PassthroughNormalizer,
        http::dispatch_stop_client::DispatchStopClient, messaging::status_consumer::handle,
        status_relay::relay,
    },
};
use logisticos_types::{
    awb::{Awb, ServiceCode, TenantCode},
    Address, CustomerId, MerchantId, ShipmentId, ShipmentStatus, TenantId,
};

/// The relay sends every shipment's rows, so one test relays at a time and all
/// of them share a sink, each looking only at its own shipment.
static RELAY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static SINK: LazyLock<Sink> = LazyLock::new(Sink::default);

#[derive(Default)]
struct Sink {
    sent: Mutex<Vec<(String, String, Value)>>,
    /// Keys whose publish fails after the message has left.
    failing: Mutex<HashSet<String>>,
}

impl Sink {
    /// The announcements for one shipment, in the order they were sent.
    fn of(&self, shipment: Uuid) -> Vec<Value> {
        self.sent
            .lock()
            .expect("sent")
            .iter()
            .filter(|(topic, key, _)| topic == topics::SHIPMENT_STATUS_CHANGED && *key == shipment.to_string())
            .map(|(_, _, event)| event.clone())
            .collect()
    }
}

impl EventPublisher for Sink {
    fn publish<'a>(
        &'a self,
        topic: &'a str,
        key: &'a str,
        payload: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let event = serde_json::from_str(payload)?;
            self.sent.lock().expect("sent").push((topic.into(), key.into(), event));
            if self.failing.lock().expect("failing").contains(key) {
                anyhow::bail!("no acknowledgement");
            }
            Ok(())
        })
    }
}

/// What the service itself publishes is not what these tests look at.
struct Silent;

impl EventPublisher for Silent {
    fn publish<'a>(
        &'a self,
        _topic: &'a str,
        _key: &'a str,
        _payload: &'a str,
    ) -> Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

struct NoAwb;

#[async_trait::async_trait]
impl AwbGenerator for NoAwb {
    async fn next_awb(&self, _: &TenantCode, _: ServiceCode) -> Result<Awb, AwbGeneratorError> {
        unreachable!("nothing is booked here")
    }
}

async fn pool() -> Option<PgPool> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    Some(PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect"))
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

fn repo(pool: &PgPool) -> PgShipmentRepository {
    PgShipmentRepository { pool: pool.clone() }
}

fn service(pool: &PgPool) -> ShipmentService {
    ShipmentService::new(
        Arc::new(repo(pool)),
        Arc::new(Silent),
        Arc::new(PassthroughNormalizer),
        Arc::new(NoAwb),
        None,
        None,
        Default::default(),
        Default::default(),
    )
}

/// A stored shipment already at `status`, with nothing on its timeline.
async fn seed(pool: &PgPool, status: &str) -> Shipment {
    let s = shipment(Uuid::new_v4());
    repo(pool).save(&s).await.expect("seed");
    sqlx::query("UPDATE order_intake.shipments SET status = $2 WHERE id = $1")
        .bind(s.id.inner())
        .bind(status)
        .execute(pool)
        .await
        .expect("status");
    s
}

async fn status_of(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM order_intake.shipments WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("status")
}

/// Runs the relay until it sends nothing more.
async fn drain(pool: &PgPool) {
    while relay(pool, &*SINK).await.expect("relay") > 0 {}
}

fn event(tenant: Uuid, data: Value) -> Vec<u8> {
    serde_json::to_vec(&Event::new("t", "t", tenant, data)).expect("payload")
}

/// The one announcement of a shipment, checked for its two statuses.
async fn only_announcement(pool: &PgPool, s: &Shipment, from: &str, to: &str) -> Value {
    drain(pool).await;
    drain(pool).await;
    let sent = SINK.of(s.id.inner());
    assert_eq!(sent.len(), 1, "{from} -> {to}: {sent:?}");
    let data = sent[0]["data"].clone();
    assert_eq!((data["from_status"].as_str(), data["to_status"].as_str()), (Some(from), Some(to)), "{data}");
    assert_eq!(data["awb"].as_str(), Some(s.awb.as_str()));
    assert_eq!(data["shipment_id"], json!(s.id.inner()));
    assert_eq!(sent[0]["tenant_id"], json!(s.tenant_id.inner()));
    assert!(data["version"].as_i64().is_some_and(|v| v > 0), "{data}");
    data
}

/// A stand-in dispatch that says the hub has the parcel.
async fn hub_holds() -> DispatchStopClient {
    let app = Router::new().fallback(|| async { r#"{"held_by":"hub"}"# });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    DispatchStopClient::new(Some(url))
}

#[tokio::test]
async fn a_status_event_a_hub_event_and_a_store_event_are_each_announced_once() {
    let Some(pool) = pool().await else { return };
    let _relay = RELAY.lock().await;

    let s = seed(&pool, "pending").await;
    let data = json!({ "shipment_id": s.id.inner() });
    handle(&pool, topics::DRIVER_ASSIGNED, &event(s.tenant_id.inner(), data)).await.expect("assigned");
    only_announcement(&pool, &s, "pending", "pickup_assigned").await;

    let s = seed(&pool, "pending").await;
    let data = json!({ "master_awbs": [s.awb.as_str()] });
    handle(&pool, topics::CONTAINER_DEPARTED, &event(s.tenant_id.inner(), data)).await.expect("departed");
    only_announcement(&pool, &s, "pending", "in_transit").await;

    let s = seed(&pool, "at_hub").await;
    let job = Uuid::new_v4();
    let data = json!({
        "store_parcel_id": job, "job_id": job, "tenant_id": s.tenant_id.inner(),
        "shipment_id": s.id.inner(), "awb": "A", "hub_id": Uuid::nil(), "carrier_id": Uuid::nil(),
        "status": "with_rider", "device_timestamp": Utc::now(), "version": 1, "occurred_at": Utc::now(),
    });
    handle(&pool, topics::STORE_PARCEL_CHANGED, &event(s.tenant_id.inner(), data)).await.expect("parcel");
    only_announcement(&pool, &s, "at_hub", "out_for_delivery").await;
}

#[tokio::test]
async fn cancel_reschedule_override_stop_and_expiry_are_each_announced_once() {
    let Some(pool) = pool().await else { return };
    let _relay = RELAY.lock().await;
    let svc = service(&pool);

    let s = seed(&pool, "pending").await;
    let typed = "my gate code is 4411".to_string();
    svc.cancel(CancelShipmentCommand { shipment_id: s.id.inner(), reason: typed, acting_as: ActingAs::System })
        .await
        .expect("cancel");
    let data = only_announcement(&pool, &s, "pending", "cancelled").await;
    assert!(data["reason"].is_null(), "{data}");

    let s = seed(&pool, "delivery_attempted").await;
    svc.reschedule(RescheduleShipmentCommand {
        shipment_id: s.id.inner(),
        preferred_date: Utc::now().date_naive(),
        preferred_time_slot: None,
        reason: "not home".into(),
        acting_as: ActingAs::System,
    })
    .await
    .expect("reschedule");
    only_announcement(&pool, &s, "delivery_attempted", "confirmed").await;
    let (event_type, metadata): (String, Value) = sqlx::query_as(
        "SELECT event_type, metadata FROM order_intake.shipment_events WHERE shipment_id = $1",
    )
    .bind(s.id.inner())
    .fetch_one(&pool)
    .await
    .expect("row");
    assert_eq!(event_type, "rescheduled");
    assert_eq!(metadata, json!({ "location": "Manila" }));

    let s = seed(&pool, "pending").await;
    let user = Uuid::new_v4();
    let actor = ActingAs::User(Actor { tenant_id: s.tenant_id.inner(), user_id: user, tenant_wide: true });
    svc.override_status(s.id.inner(), ShipmentStatus::AtHub, "staff", &actor, Some("typed by staff".into()))
        .await
        .expect("override");
    let data = only_announcement(&pool, &s, "pending", "at_hub").await;
    assert!(data["reason"].is_null(), "typed text stays here: {data}");
    let timeline = repo(&pool);
    assert!(timeline.reached(s.id.inner(), &["picked_up", "at_hub"]).await.expect("reached"));
    assert!(!timeline.reached(s.id.inner(), &["cancelled"]).await.expect("reached"));

    // Cancelled by hand: `shipment.cancelled` is stored with the change.
    let hand = seed(&pool, "at_hub").await;
    svc.override_status(hand.id.inner(), ShipmentStatus::Cancelled, "staff", &ActingAs::System, None).await.expect("cancel");
    let stored: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM order_intake.shipment_events WHERE shipment_id = $1 AND cancel_event IS NOT NULL",
    )
    .bind(hand.id.inner())
    .fetch_one(&pool)
    .await
    .expect("stored");
    assert_eq!(stored, 1);
    let (actor_id, actor_type, metadata): (Option<Uuid>, String, Value) = sqlx::query_as(
        "SELECT actor_id, actor_type, metadata FROM order_intake.shipment_events WHERE shipment_id = $1",
    )
    .bind(s.id.inner())
    .fetch_one(&pool)
    .await
    .expect("row");
    assert_eq!((actor_id, actor_type.as_str()), (Some(user), "user"));
    assert_eq!(metadata, json!({ "location": "Manila", "reason": "typed by staff", "override": true }));

    let s = seed(&pool, "at_hub").await;
    // A return asked for while a store had it must not hide the return itself.
    sqlx::query(
        "INSERT INTO order_intake.shipment_events
             (tenant_id, shipment_id, event_type, from_status, to_status, actor_type, metadata)
         VALUES ($1, $2, 'return_requested', 'at_hub', 'at_hub', 'user', '{\"source\": \"stop_and_return\"}')",
    )
    .bind(s.tenant_id.inner())
    .bind(s.id.inner())
    .execute(&pool)
    .await
    .expect("requested");
    let command = StopCommand {
        tenant_id: s.tenant_id.inner(),
        actor_id: Uuid::new_v4(),
        shipment_id: s.id.inner(),
        reason_code: "damaged".into(),
        note: None,
    };
    stop_and_return(&pool, &hub_holds().await, command).await.expect("stop");
    let data = only_announcement(&pool, &s, "at_hub", "returned").await;
    assert_eq!(data["reason"], "damaged");

    let s = seed(&pool, "pending").await;
    sqlx::query("UPDATE order_intake.shipments SET payment_status = 'awaiting_payment' WHERE id = $1")
        .bind(s.id.inner())
        .execute(&pool)
        .await
        .expect("awaiting");
    assert!(repo(&pool).cancel_if_awaiting_payment(s.id.inner()).await.expect("expire"));
    assert!(!repo(&pool).cancel_if_awaiting_payment(s.id.inner()).await.expect("again"));
    assert_eq!(status_of(&pool, s.id.inner()).await, "cancelled");
    let data = only_announcement(&pool, &s, "pending", "cancelled").await;
    assert_eq!(data["reason"], "payment_expired");
}

#[tokio::test]
async fn a_plain_save_never_moves_the_status() {
    let Some(pool) = pool().await else { return };
    let mut s = seed(&pool, "at_hub").await;
    s.status = ShipmentStatus::Delivered;
    s.customer_name = "Renamed".into();
    repo(&pool).save(&s).await.expect("save");
    assert_eq!(status_of(&pool, s.id.inner()).await, "at_hub");
    let back = repo(&pool).find_by_id(&s.id).await.expect("find").expect("row");
    assert_eq!(back.customer_name, "Renamed");
}

#[tokio::test]
async fn a_change_is_refused_once_the_shipment_has_moved_on() {
    let Some(pool) = pool().await else { return };
    let mut s = seed(&pool, "picked_up").await;
    s.status = ShipmentStatus::Cancelled;
    let change = StatusChange {
        event_type: "status_changed",
        actor_type: "system",
        actor_id: None,
        reason: None,
        is_override: false,
        only_from: Some(ShipmentStatus::Pending),
        cancel_event: None,
    };
    assert!(!repo(&pool).save_status(&s, change).await.expect("refused"));
    assert_eq!(status_of(&pool, s.id.inner()).await, "picked_up");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM order_intake.shipment_events WHERE shipment_id = $1")
        .bind(s.id.inner())
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn an_unacknowledged_row_is_sent_again_before_the_rows_behind_it() {
    let Some(pool) = pool().await else { return };
    let _relay = RELAY.lock().await;
    drain(&pool).await;
    let svc = service(&pool);
    let s = seed(&pool, "pending").await;
    let id = s.id.inner();
    for status in [ShipmentStatus::AtHub, ShipmentStatus::InTransit] {
        svc.override_status(id, status, "test", &ActingAs::System, None).await.expect("override");
    }

    SINK.failing.lock().expect("failing").insert(id.to_string());
    drain(&pool).await;
    let tried = SINK.of(id);
    assert!(!tried.is_empty() && tried.iter().all(|e| e["data"]["to_status"] == "at_hub"), "{tried:?}");
    let unsent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM order_intake.shipment_events WHERE shipment_id = $1 AND published_at IS NULL",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(unsent, 2);

    SINK.failing.lock().expect("failing").remove(&id.to_string());
    drain(&pool).await;
    let sent = SINK.of(id);
    let again = &sent[tried.len()..];
    assert_eq!(again.len(), 2, "{sent:?}");
    assert_eq!((&again[0]["id"], &again[0]["data"]), (&tried[0]["id"], &tried[0]["data"]));
    assert_eq!(again[1]["data"]["to_status"], "in_transit");
    assert!(again[1]["data"]["version"].as_i64() > again[0]["data"]["version"].as_i64());
}

#[tokio::test]
async fn booking_rows_and_rows_that_moved_nothing_are_not_sent() {
    let Some(pool) = pool().await else { return };
    let _relay = RELAY.lock().await;
    let s = seed(&pool, "pending").await;
    for (from, to) in [(None, "pending"), (Some("pending"), "confirmed")] {
        repo(&pool)
            .record_event(NewShipmentEvent {
                shipment_id: s.id.clone(),
                tenant_id: s.tenant_id.inner(),
                event_type: to.into(),
                from_status: from.map(str::to_string),
                to_status: to.into(),
                actor_type: "system".into(),
                location: None,
            })
            .await
            .expect("booking row");
    }
    service(&pool)
        .override_status(s.id.inner(), ShipmentStatus::Pending, "test", &ActingAs::System, None)
        .await
        .expect("same status");
    drain(&pool).await;
    assert!(SINK.of(s.id.inner()).is_empty(), "{:?}", SINK.of(s.id.inner()));
}
