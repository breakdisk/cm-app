//! A box order paid by card: held until paid, or turned into cash. Run against
//! the real repository, whose statements decide the races.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    Arc, Mutex,
};

use axum::{extract::Path, http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool, Row};
use uuid::Uuid;

use logisticos_errors::AppError;
use logisticos_events::{
    payloads::{PaymentIntentCaptured, PaymentIntentFailed},
    topics, Event,
};
use logisticos_order_intake::{
    application::{
        commands::{AddressInput, BoxOrderJob, CancelShipmentCommand, CreateShipmentCommand, PackingJob},
        services::shipment_service::{
            AddressNormalizer, EventPublisher, PaymentCapability, ShipmentService,
        },
    },
    domain::value_objects::{
        box_offer::BookedPartner,
        box_order::refusal_of,
        cancel_authority::ActingAs,
        customer_price::PriceRow,
        AwbGenerator, AwbGeneratorError,
    },
    infrastructure::{
        db::PgShipmentRepository, http::PaymentsClient, messaging::payment_consumer::handle,
        status_relay::relay,
    },
};
use logisticos_types::awb::{Awb, ServiceCode, TenantCode};

#[derive(Default)]
struct Recorder {
    published: Mutex<Vec<(String, Value)>>,
    down: AtomicBool,
    /// One topic that cannot be written while the others can.
    broken: Mutex<Option<&'static str>>,
    /// Shipments whose sending was tried: each try begins with `awb.issued`.
    tried: AtomicUsize,
}

impl Recorder {
    /// The topics published about one shipment.
    fn topics_for(&self, id: Uuid) -> Vec<String> {
        self.published
            .lock()
            .expect("published")
            .iter()
            .filter(|(_, e)| e["data"]["shipment_id"] == json!(id))
            .map(|(t, _)| t.clone())
            .collect()
    }

    fn created(&self, id: Uuid) -> Value {
        self.published
            .lock()
            .expect("published")
            .iter()
            .find(|(t, e)| t == topics::SHIPMENT_CREATED && e["data"]["shipment_id"] == json!(id))
            .map(|(_, e)| e.clone())
            .expect("shipment.created")
    }
}

impl EventPublisher for Recorder {
    fn publish<'a>(
        &'a self,
        topic: &'a str,
        _: &'a str,
        payload: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if topic == topics::AWB_ISSUED {
                self.tried.fetch_add(1, Ordering::SeqCst);
            }
            anyhow::ensure!(!self.down.load(Ordering::SeqCst), "broker down");
            anyhow::ensure!(*self.broken.lock().expect("broken") != Some(topic), "topic down");
            let event = serde_json::from_str(payload)?;
            self.published.lock().expect("published").push((topic.to_owned(), event));
            Ok(())
        })
    }
}

struct Located;
impl AddressNormalizer for Located {
    fn normalize<'a>(
        &'a self,
        i: &'a AddressInput,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<logisticos_types::Address>> + Send + 'a>> {
        Box::pin(async move {
            Ok(logisticos_types::Address {
                line1: i.line1.clone(),
                line2: None,
                barangay: None,
                city: i.city.clone(),
                province: i.province.clone(),
                postal_code: i.postal_code.clone(),
                country_code: i.country_code.clone(),
                coordinates: Some(logisticos_types::Coordinates { lat: 25.2, lng: 55.3 }),
            })
        })
    }
}

/// AWBs are unique across runs against one database.
struct Numbered;
#[async_trait::async_trait]
impl AwbGenerator for Numbered {
    async fn next_awb(&self, tenant: &TenantCode, service: ServiceCode) -> Result<Awb, AwbGeneratorError> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let start = (Uuid::new_v4().as_u128() % 900_000) as u32;
        let _ = NEXT.compare_exchange(0, start + 1, Ordering::SeqCst, Ordering::SeqCst);
        Ok(Awb::generate(tenant, service, NEXT.fetch_add(1, Ordering::SeqCst)))
    }
}

/// Stands in for payments.
#[derive(Default)]
struct Bank {
    down: AtomicBool,
    paid: AtomicBool,
    closes: AtomicUsize,
    refunds: Mutex<Vec<Value>>,
}

async fn bank(state: Arc<Bank>) -> String {
    let (a, b, c) = (Arc::clone(&state), Arc::clone(&state), state);
    let app = Router::new()
        .route(
            "/v1/internal/payments/intents",
            post(move || async move {
                if a.down.load(Ordering::SeqCst) {
                    return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                }
                let id = Uuid::new_v4();
                (StatusCode::CREATED, Json(json!({ "intent_id": id, "checkout_url": format!("https://pay.test/{id}") })))
            }),
        )
        .route(
            "/v1/internal/payments/intents/:id/close",
            post(move |Path(_): Path<Uuid>| async move {
                if b.down.load(Ordering::SeqCst) {
                    return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                }
                b.closes.fetch_add(1, Ordering::SeqCst);
                let outcome = if b.paid.load(Ordering::SeqCst) { "paid" } else { "closed" };
                (StatusCode::OK, Json(json!({ "outcome": outcome })))
            }),
        )
        .route(
            "/v1/internal/payments/refunds",
            post(move |Json(body): Json<Value>| async move {
                if c.down.load(Ordering::SeqCst) {
                    return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                }
                c.refunds.lock().expect("refunds").push(body);
                (StatusCode::OK, Json(json!({ "refund": "owed" })))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

struct Ctx {
    pool: PgPool,
    svc: ShipmentService,
    bank: Arc<Bank>,
    events: Arc<Recorder>,
    tenant: Uuid,
}

async fn ctx() -> Option<Ctx> {
    let pool = pool().await?;
    let state = Arc::new(Bank::default());
    let url = bank(Arc::clone(&state)).await;
    let events = Arc::new(Recorder::default());
    let tenant = Uuid::new_v4();
    let svc = ShipmentService::new(
        Arc::new(PgShipmentRepository { pool: pool.clone() }),
        Arc::clone(&events) as Arc<dyn EventPublisher>,
        Arc::new(Located),
        Arc::new(Numbered),
        Some(PaymentCapability {
            client: Arc::new(PaymentsClient::new(&url)),
            quote_token_secret: "card-payment-quote".into(),
            shipment_return_url_base: "https://portal.test".into(),
        }),
        None,
        Default::default(),
        Default::default(),
    )
    .with_box_card_tenants([tenant].into());
    Some(Ctx { pool, svc, bank: state, events, tenant })
}

fn address() -> AddressInput {
    serde_json::from_value(json!({
        "line1": "1 Seed Street", "city": "Dubai", "province": "Dubai",
        "postal_code": "00000", "country_code": "AE"
    }))
    .expect("address")
}

/// A packing visit of 125.00 AED, to be paid by card.
fn packing_order(tenant: Uuid) -> CreateShipmentCommand {
    let mut cmd: CreateShipmentCommand = serde_json::from_value(json!({
        "customer_name": "Juan", "customer_phone": "+971501234567",
        "origin": address(), "destination": address(),
        "service_type": "packing_delivery", "weight_grams": 2_000, "tenant_code": "TST",
    }))
    .expect("command");
    cmd.tenant_id = tenant;
    cmd.merchant_id = Uuid::new_v4();
    cmd.booked_by_customer = true;
    cmd.tenant_currency = Some("AED".into());
    cmd.pay_by_card = true;
    let row = |label: &str, amount_cents| PriceRow { label: label.into(), note: "x 1".into(), amount_cents };
    cmd.box_job = Some(BoxOrderJob::Packing(PackingJob {
        total_cents: 12_500,
        currency: "AED".into(),
        rows: vec![row("M box", 10_000), row("Delivery of packing", 2_500)],
        partner: BookedPartner { carrier_id: Uuid::new_v4(), rate_version: 1, origin_name: "Dubai".into() },
    }));
    cmd
}

struct Order {
    id: Uuid,
    intent: Uuid,
}

async fn order(c: &Ctx) -> Order {
    let made = c.svc.create(packing_order(c.tenant)).await.expect("card order");
    Order {
        id: made.shipment.id.inner(),
        intent: made.shipment.payment_intent_id.expect("intent"),
    }
}

async fn captured(c: &Ctx, o: &Order) -> anyhow::Result<()> {
    let event = Event::new(
        "logisticos/payments",
        "payment.intent.captured",
        c.tenant,
        PaymentIntentCaptured {
            intent_id: o.intent,
            purpose: "shipping_fee".into(),
            reference_type: "shipment".into(),
            reference_id: o.id,
            amount_cents: 12_500,
            currency: "AED".into(),
        },
    );
    handle(topics::PAYMENT_INTENT_CAPTURED, serde_json::to_value(event)?, &c.svc).await
}

async fn failed(c: &Ctx, shipment: Uuid, intent: Uuid) -> anyhow::Result<()> {
    let event = Event::new(
        "logisticos/payments",
        "payment.intent.failed",
        c.tenant,
        PaymentIntentFailed {
            intent_id: intent,
            purpose: "shipping_fee".into(),
            reference_type: "shipment".into(),
            reference_id: shipment,
            reason: "gateway_declined".into(),
        },
    );
    handle(topics::PAYMENT_INTENT_FAILED, serde_json::to_value(event)?, &c.svc).await
}

struct Stored {
    status: String,
    payment: String,
    cod: Option<i64>,
    amount: Option<i64>,
    held: bool,
    page: Option<String>,
}

async fn stored(c: &Ctx, id: Uuid) -> Stored {
    let r = sqlx::query(
        "SELECT status, payment_status, cod_amount_cents, booking_amount_cents,
                pending_dispatch_events IS NOT NULL AS held, checkout_url
           FROM order_intake.shipments WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&c.pool)
    .await
    .expect("row");
    Stored {
        status: r.get("status"),
        payment: r.get("payment_status"),
        cod: r.get("cod_amount_cents"),
        amount: r.get("booking_amount_cents"),
        held: r.get("held"),
        page: r.get("checkout_url"),
    }
}

async fn rows(c: &Ctx) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM order_intake.shipments WHERE tenant_id = $1")
        .bind(c.tenant)
        .fetch_one(&c.pool)
        .await
        .expect("count")
}

const ALL_THREE: [&str; 3] = [topics::AWB_ISSUED, topics::SHIPMENT_CREATED, topics::SHIPMENT_CONFIRMED];

/// `awb.issued` names the shipment too, so all three are counted by id.
fn announced(c: &Ctx, id: Uuid) -> usize {
    c.events.topics_for(id).iter().filter(|t| ALL_THREE.contains(&t.as_str())).count()
}

async fn cancel(c: &Ctx, id: Uuid) {
    c.svc
        .cancel(CancelShipmentCommand { shipment_id: id, reason: "changed my mind".into(), acting_as: ActingAs::System })
        .await
        .expect("cancel");
}

#[tokio::test]
async fn a_card_order_is_not_announced_until_paid() {
    let Some(c) = ctx().await else { return };
    let made = c.svc.create(packing_order(c.tenant)).await.expect("card order");
    let o = Order { id: made.shipment.id.inner(), intent: made.shipment.payment_intent_id.expect("intent") };
    assert_eq!(announced(&c, o.id), 0);
    let s = stored(&c, o.id).await;
    assert_eq!((s.payment.as_str(), s.cod, s.amount, s.held), ("awaiting_payment", None, Some(12_500), true));
    assert_eq!(s.page, made.checkout_url);
    assert!(s.page.is_some());

    captured(&c, &o).await.expect("captured");
    assert_eq!(c.events.topics_for(o.id), ALL_THREE);
    assert!(c.events.created(o.id)["data"]["cod_amount_cents"].is_null());
    let s = stored(&c, o.id).await;
    assert_eq!((s.payment.as_str(), s.held), ("paid", false));
}

#[tokio::test]
async fn a_replay_returns_the_same_page_while_unpaid() {
    let Some(c) = ctx().await else { return };
    let mut first = packing_order(c.tenant);
    first.idempotency_key = Some(format!("pack:{}", Uuid::new_v4()));
    let mut again = packing_order(c.tenant);
    again.idempotency_key = first.idempotency_key.clone();
    let made = c.svc.create(first).await.expect("card order");
    let replay = c.svc.create(again).await.expect("replay");
    assert_eq!(replay.shipment.id, made.shipment.id);
    assert_eq!(replay.checkout_url, made.checkout_url);
    assert_eq!(rows(&c).await, 1);
}

#[tokio::test]
async fn a_second_notice_announces_nothing() {
    let Some(c) = ctx().await else { return };
    let o = order(&c).await;
    captured(&c, &o).await.expect("first");
    captured(&c, &o).await.expect("second");
    assert_eq!(announced(&c, o.id), 3);
}

#[tokio::test]
async fn a_notice_for_a_cancelled_order_sends_no_driver() {
    let Some(c) = ctx().await else { return };
    let o = order(&c).await;
    cancel(&c, o.id).await;
    c.bank.down.store(true, Ordering::SeqCst);
    assert!(captured(&c, &o).await.is_err(), "a refund that cannot be asked for fails the notice");
    c.bank.down.store(false, Ordering::SeqCst);
    let s = stored(&c, o.id).await;
    assert_eq!(s.payment, "awaiting_payment", "not marked before the refund is asked for");
    captured(&c, &o).await.expect("captured");
    captured(&c, &o).await.expect("again");
    assert_eq!(announced(&c, o.id), 0);
    let s = stored(&c, o.id).await;
    assert_eq!((s.status.as_str(), s.payment.as_str(), s.held), ("cancelled", "paid", false));
    let refunds = c.bank.refunds.lock().expect("refunds");
    assert_eq!(
        *refunds,
        vec![json!({ "purpose": "shipping_fee", "reference_type": "shipment", "reference_id": o.id })]
    );
}

#[tokio::test]
async fn a_failed_notice_never_cancels_a_paid_or_cash_order() {
    let Some(c) = ctx().await else { return };
    let paid = order(&c).await;
    captured(&c, &paid).await.expect("captured");
    let cash = order(&c).await;
    c.svc.switch_to_cash(c.tenant, cash.id).await.expect("cash");
    for o in [&paid, &cash] {
        failed(&c, o.id, o.intent).await.expect("failed notice");
        assert_eq!(stored(&c, o.id).await.status, "pending");
        assert!(!c.events.topics_for(o.id).contains(&topics::SHIPMENT_CANCELLED.to_string()));
    }
}

#[tokio::test]
async fn a_failed_notice_of_another_payment_is_ignored() {
    let Some(c) = ctx().await else { return };
    let o = order(&c).await;
    failed(&c, o.id, Uuid::new_v4()).await.expect("ignored");
    assert_eq!(stored(&c, o.id).await.status, "pending");
    assert!(c.events.topics_for(o.id).is_empty());
}

/// The relay sends every unannounced row in the database, so these take turns.
static RELAY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn drain(c: &Ctx) {
    while matches!(relay(&c.pool, c.events.as_ref()).await, Ok(n) if n > 0) {}
}

fn cancellations(c: &Ctx, id: Uuid) -> Vec<Value> {
    c.events
        .published
        .lock()
        .expect("published")
        .iter()
        .filter(|(t, e)| t == topics::SHIPMENT_CANCELLED && e["data"]["shipment_id"] == json!(id))
        .map(|(_, e)| e.clone())
        .collect()
}

#[tokio::test]
async fn a_cancellation_is_announced_once_however_long_the_broker_is_down() {
    let Some(c) = ctx().await else { return };
    let _relay = RELAY.lock().await;
    // A paid order cancelled on the day, which keeps a fee.
    let paid = order(&c).await;
    captured(&c, &paid).await.expect("captured");
    sqlx::query("UPDATE order_intake.shipments SET scheduled_pickup_at = NOW() WHERE id = $1")
        .bind(paid.id)
        .execute(&c.pool)
        .await
        .expect("scheduled");
    let unpaid = order(&c).await;

    c.events.down.store(true, Ordering::SeqCst);
    cancel(&c, paid.id).await;
    failed(&c, unpaid.id, unpaid.intent).await.expect("failed notice");
    drain(&c).await;
    assert!(cancellations(&c, paid.id).is_empty());
    c.events.down.store(false, Ordering::SeqCst);
    drain(&c).await;
    drain(&c).await;
    failed(&c, unpaid.id, unpaid.intent).await.expect("again");

    let sent = cancellations(&c, paid.id);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["tenant_id"], json!(c.tenant));
    assert!(sent[0]["data"]["retention_bps"].is_number(), "{sent:?}");
    assert_eq!(cancellations(&c, unpaid.id).len(), 1);
}

/// A sweep takes every company's orders, so two tests that sweep would take
/// each other's.
static SWEEPING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Last changed an hour ago. The table's trigger resets `updated_at` on every
/// change, so it is off for this one.
async fn untouched_for_an_hour(c: &Ctx, ids: &[Uuid]) {
    let mut tx = c.pool.begin().await.expect("begin");
    sqlx::query("SET LOCAL session_replication_role = replica").execute(&mut *tx).await.expect("trigger off");
    sqlx::query("UPDATE order_intake.shipments SET updated_at = NOW() - INTERVAL '1 hour' WHERE id = ANY($1)")
        .bind(ids)
        .execute(&mut *tx)
        .await
        .expect("age");
    tx.commit().await.expect("commit");
}

#[tokio::test]
async fn old_held_events_are_reported_and_not_sent() {
    let Some(c) = ctx().await else { return };
    let _alone = SWEEPING.lock().await;
    let old = order(&c).await;
    let moved_on = order(&c).await;
    // Both left paid with their events held, as a failed publish leaves them.
    for (id, age, status) in [(old.id, "2 days", "pending"), (moved_on.id, "1 hour", "delivered")] {
        sqlx::query(
            "UPDATE order_intake.shipments
                SET payment_status = 'paid', status = $3, created_at = NOW() - $2::interval
              WHERE id = $1",
        )
        .bind(id)
        .bind(age)
        .bind(status)
        .execute(&c.pool)
        .await
        .expect("seed");
    }
    untouched_for_an_hour(&c, &[old.id, moved_on.id]).await;
    c.svc.sweep_held_events(chrono::Duration::minutes(2)).await.expect("sweep");
    c.svc.release_held(moved_on.id).await.expect("release");
    assert_eq!(announced(&c, moved_on.id), 0);
    assert_eq!(announced(&c, old.id), 0);
    let (count, ids) = c.svc.repo.stale_held().await.expect("stale");
    assert!(count >= 1 && !ids.is_empty());
    assert!(stored(&c, old.id).await.held);
}

#[tokio::test]
async fn changing_to_cash_announces_the_order_with_the_cash_to_collect() {
    let Some(c) = ctx().await else { return };
    let o = order(&c).await;
    c.svc.switch_to_cash(c.tenant, o.id).await.expect("cash");
    c.svc.switch_to_cash(c.tenant, o.id).await.expect("already cash");
    assert_eq!(c.events.topics_for(o.id), ALL_THREE);
    assert_eq!(c.events.created(o.id)["data"]["cod_amount_cents"], 12_500);
    let s = stored(&c, o.id).await;
    assert_eq!(
        (s.payment.as_str(), s.cod, s.amount, s.held, s.page),
        ("not_required", Some(12_500), None, false, None)
    );
    assert_eq!(c.bank.closes.load(Ordering::SeqCst), 1);

    // A late notice changes nothing: payments owes that money back itself.
    captured(&c, &o).await.expect("late payment");
    assert_eq!(announced(&c, o.id), 3);
    assert!(c.bank.refunds.lock().expect("refunds").is_empty());
}

#[tokio::test]
async fn changing_to_cash_needs_the_payment_service_and_the_right_company() {
    let Some(c) = ctx().await else { return };
    let o = order(&c).await;
    let other = c.svc.switch_to_cash(Uuid::new_v4(), o.id).await;
    assert!(matches!(other, Err(AppError::NotFound { .. })), "{other:?}");
    c.bank.down.store(true, Ordering::SeqCst);
    let down = c.svc.switch_to_cash(c.tenant, o.id).await;
    assert!(matches!(down, Err(AppError::ServiceUnavailable(_))), "{down:?}");
    assert_eq!(stored(&c, o.id).await.payment, "awaiting_payment");
    assert!(c.events.topics_for(o.id).is_empty());
}

#[tokio::test]
async fn changing_to_cash_when_already_paid_is_refused() {
    let Some(c) = ctx().await else { return };
    let o = order(&c).await;
    c.bank.paid.store(true, Ordering::SeqCst);
    let refused = c.svc.switch_to_cash(c.tenant, o.id).await.expect_err("refused");
    assert_eq!(refusal_of(&refused).map(|r| r.0), Some("ALREADY_PAID"), "{refused:?}");
    let s = stored(&c, o.id).await;
    assert_eq!((s.payment.as_str(), s.held), ("awaiting_payment", true));
    assert!(c.events.topics_for(o.id).is_empty());
}

#[tokio::test]
async fn an_order_left_half_way_to_cash_is_announced_by_the_sweep() {
    let Some(c) = ctx().await else { return };
    let _alone = SWEEPING.lock().await;
    let waiting = order(&c).await;
    let o = order(&c).await;
    c.events.down.store(true, Ordering::SeqCst);
    c.svc.switch_to_cash(c.tenant, o.id).await.expect("cash, to be announced later");
    c.events.down.store(false, Ordering::SeqCst);
    assert!(stored(&c, o.id).await.held);

    // Not yet: whoever moved it may still be publishing.
    c.svc.sweep_held_events(chrono::Duration::minutes(2)).await.expect("sweep");
    assert_eq!(announced(&c, o.id), 0);
    untouched_for_an_hour(&c, &[o.id, waiting.id]).await;
    c.svc.sweep_held_events(chrono::Duration::minutes(2)).await.expect("sweep");
    c.svc.sweep_held_events(chrono::Duration::minutes(2)).await.expect("sweep again");
    assert_eq!(c.events.topics_for(o.id), ALL_THREE);
    assert_eq!(announced(&c, waiting.id), 0);
}

#[tokio::test]
async fn card_is_refused_for_a_company_not_on_the_list() {
    let Some(c) = ctx().await else { return };
    let other = Uuid::new_v4();
    assert!(!c.svc.card_available(other, "AED"));
    let refused = c.svc.create(packing_order(other)).await.map(|_| ()).expect_err("refused");
    assert_eq!(refusal_of(&refused).map(|r| r.0), Some("CARD_NOT_AVAILABLE"), "{refused:?}");
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM order_intake.shipments WHERE tenant_id = $1")
        .bind(other)
        .fetch_one(&c.pool)
        .await
        .expect("count");
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn card_is_refused_outside_aed() {
    let Some(c) = ctx().await else { return };
    assert!(c.svc.card_available(c.tenant, "AED"));
    assert!(!c.svc.card_available(c.tenant, "PHP"));
    let mut cmd = packing_order(c.tenant);
    cmd.tenant_currency = Some("PHP".into());
    let refused = c.svc.create(cmd).await.map(|_| ()).expect_err("refused");
    assert_eq!(refusal_of(&refused).map(|r| r.0), Some("CARD_NOT_AVAILABLE"), "{refused:?}");
    assert_eq!(rows(&c).await, 0);
}

#[tokio::test]
async fn payments_being_down_leaves_no_order() {
    let Some(c) = ctx().await else { return };
    c.bank.down.store(true, Ordering::SeqCst);
    let out = c.svc.create(packing_order(c.tenant)).await.map(|_| ());
    assert!(matches!(out, Err(AppError::ServiceUnavailable(_))), "{out:?}");
    assert_eq!(rows(&c).await, 0);
}

/// A packing visit paid in cash: an ordinary booking.
async fn cash_booking(c: &Ctx) -> Uuid {
    let mut cmd = packing_order(c.tenant);
    cmd.pay_by_card = false;
    let made = c.svc.create(cmd).await.expect("cash booking");
    let answer = serde_json::to_value(&made.shipment).expect("json");
    assert!(answer.get("pending_dispatch_events").is_none(), "held events are not for the caller");
    made.shipment.id.inner()
}

async fn sweep(c: &Ctx) -> usize {
    c.svc.sweep_held_events(chrono::Duration::minutes(1)).await.expect("sweep")
}

#[tokio::test]
async fn a_booking_made_while_the_broker_is_down_is_announced_by_the_sweep() {
    let Some(c) = ctx().await else { return };
    let _alone = SWEEPING.lock().await;
    c.events.down.store(true, Ordering::SeqCst);
    let id = cash_booking(&c).await;
    assert!(stored(&c, id).await.held);
    c.events.down.store(false, Ordering::SeqCst);
    untouched_for_an_hour(&c, &[id]).await;
    sweep(&c).await;
    sweep(&c).await;
    assert_eq!(c.events.topics_for(id), ALL_THREE);
    assert!(!stored(&c, id).await.held);
}

/// A shop is messaged, and a customer's orders counted, on each of these.
#[tokio::test]
async fn one_broken_topic_does_not_send_the_others_again() {
    let Some(c) = ctx().await else { return };
    let _alone = SWEEPING.lock().await;
    *c.events.broken.lock().expect("broken") = Some(topics::AWB_ISSUED);
    let id = cash_booking(&c).await;
    for _ in 0..2 {
        untouched_for_an_hour(&c, &[id]).await;
        sweep(&c).await;
    }
    assert_eq!(c.events.topics_for(id), [topics::SHIPMENT_CREATED, topics::SHIPMENT_CONFIRMED]);
    assert!(stored(&c, id).await.held);

    *c.events.broken.lock().expect("broken") = None;
    untouched_for_an_hour(&c, &[id]).await;
    sweep(&c).await;
    assert_eq!(c.events.topics_for(id), [topics::SHIPMENT_CREATED, topics::SHIPMENT_CONFIRMED, topics::AWB_ISSUED]);
    assert!(!stored(&c, id).await.held);
}

#[tokio::test]
async fn a_shipment_that_moved_on_unannounced_is_reported_until_it_is_finished() {
    let Some(c) = ctx().await else { return };
    let _alone = SWEEPING.lock().await;
    c.events.down.store(true, Ordering::SeqCst);
    let id = cash_booking(&c).await;
    for (status, reported) in [("at_hub", true), ("delivered", false)] {
        sqlx::query("UPDATE order_intake.shipments SET status = $2, created_at = NOW() - INTERVAL '25 hours' WHERE id = $1")
            .bind(id)
            .bind(status)
            .execute(&c.pool)
            .await
            .expect("seed");
        let (_, ids) = c.svc.repo.stale_held().await.expect("stale");
        assert_eq!(ids.contains(&id), reported, "{status}");
    }
}

#[tokio::test]
async fn a_booking_made_with_the_broker_up_is_announced_once() {
    let Some(c) = ctx().await else { return };
    let id = cash_booking(&c).await;
    assert_eq!(c.events.topics_for(id), ALL_THREE);
    assert!(!stored(&c, id).await.held);
}

#[tokio::test]
async fn a_booking_cancelled_before_it_was_announced_never_is() {
    let Some(c) = ctx().await else { return };
    let _alone = SWEEPING.lock().await;
    c.events.down.store(true, Ordering::SeqCst);
    let id = cash_booking(&c).await;
    cancel(&c, id).await;
    c.events.down.store(false, Ordering::SeqCst);
    untouched_for_an_hour(&c, &[id]).await;
    sweep(&c).await;
    assert_eq!(announced(&c, id), 0);
}

#[tokio::test]
async fn a_sweep_gives_up_while_the_broker_is_down() {
    let Some(c) = ctx().await else { return };
    let _alone = SWEEPING.lock().await;
    c.events.down.store(true, Ordering::SeqCst);
    let mut ids = Vec::new();
    for _ in 0..5 {
        ids.push(cash_booking(&c).await);
    }
    untouched_for_an_hour(&c, &ids).await;
    c.events.tried.store(0, Ordering::SeqCst);
    assert_eq!(sweep(&c).await, 0);
    assert_eq!(c.events.tried.load(Ordering::SeqCst), 3);
    // Not left for other tests' sweeps.
    for id in ids {
        c.svc.repo.clear_held(id).await.expect("clear");
    }
}
