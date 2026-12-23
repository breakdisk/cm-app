//! A card hold lands while field-ops is down: the order is finished later, once,
//! against a real Postgres.
//!
//! Requires a running Postgres: skipped locally when DATABASE_URL is unset,
//! fatal in CI where a missing database means the harness broke.

use std::sync::{Arc, Mutex};

use uuid::Uuid;

use logisticos_events::{envelope::Event, payloads::PaymentIntentAuthorized, topics};
use logisticos_omnideliv::application::services::{
    AuthorizedIntent, CourierDispatch, OrderPayments, RecoveryService,
};
use logisticos_omnideliv::domain::entities::{
    Basket, Order, OrderStatus, PaymentMethod, PaymentStatus, TelemetryEvent, Vendor, VendorLeg,
    Vertical,
};
use logisticos_omnideliv::domain::repositories::{
    BasketRepository, OrderRepository, TelemetryRepository, VendorRepository,
};
use logisticos_omnideliv::infrastructure::db::{
    PgBasketRepository, PgOrderRepository, PgVendorRepository,
};
use logisticos_omnideliv::infrastructure::messaging::{
    payment_consumer, LegRef, NoopOrderEvents, OrderEvents, VendorLegEvents,
};

fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set — Postgres provisioning failed."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

async fn connect(url: &str) -> sqlx::PgPool {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO omnideliv, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(url).await.expect("connect");

    logisticos_common::migrations::run(&pool, "omnideliv", &sqlx::migrate!("./migrations"))
        .await.expect("migrate");
    pool
}

#[derive(Default)]
struct Dispatch {
    offers:    Mutex<Vec<Uuid>>,
    withdrawn: Mutex<Vec<Uuid>>,
    /// How many of the next offers fail.
    down_for:  Mutex<u32>,
    /// Cancels the order while it is being offered.
    cancel_during_offer: Option<(sqlx::PgPool, Uuid)>,
}

#[async_trait::async_trait]
impl CourierDispatch for Dispatch {
    #[allow(clippy::too_many_arguments)]
    async fn offer(&self, _: Uuid, order_id: Uuid, _: f64, _: f64, _: f64, _: i64, _: i64, _: i64,
                   _: Option<serde_json::Value>, _: Vec<Uuid>) -> anyhow::Result<Vec<Uuid>> {
        self.offers.lock().unwrap().push(order_id);
        if let Some((pool, id)) = &self.cancel_during_offer {
            sqlx::query("UPDATE omnideliv.orders SET status = 'cancelled' WHERE id = $1")
                .bind(id).execute(pool).await?;
        }
        let mut down = self.down_for.lock().unwrap();
        if *down > 0 {
            *down -= 1;
            anyhow::bail!("field-ops unreachable");
        }
        Ok(vec![Uuid::new_v4()])
    }
    async fn withdraw(&self, _: Uuid, order_id: Uuid) -> anyhow::Result<u64> {
        self.withdrawn.lock().unwrap().push(order_id);
        Ok(1)
    }
}

impl Dispatch {
    fn offers_of(&self, order: Uuid) -> usize {
        self.offers.lock().unwrap().iter().filter(|o| **o == order).count()
    }
}

/// Which orders' stores were told.
#[derive(Default)]
struct Stores(Mutex<Vec<Uuid>>);
#[async_trait::async_trait]
impl VendorLegEvents for Stores {
    async fn leg_received(&self, l: &LegRef) -> anyhow::Result<()> {
        self.0.lock().unwrap().push(l.order_id);
        Ok(())
    }
    async fn leg_realerted(&self, _: &LegRef) -> anyhow::Result<()> { Ok(()) }
    async fn leg_accepted(&self, _: &LegRef, _: i32) -> anyhow::Result<()> { Ok(()) }
    async fn leg_rejected(&self, _: &LegRef, _: &str) -> anyhow::Result<()> { Ok(()) }
}

impl Stores {
    fn told(&self, order: Uuid) -> usize {
        self.0.lock().unwrap().iter().filter(|o| **o == order).count()
    }
}

/// The sweep is global, so it may release other tests' leftovers. Nothing here
/// may ever capture.
struct Payments;
#[async_trait::async_trait]
impl OrderPayments for Payments {
    async fn authorize(&self, _: Uuid, _: Uuid, _: i64, _: &str, _: &str)
        -> anyhow::Result<AuthorizedIntent> { anyhow::bail!("not expected") }
    async fn capture(&self, _: Uuid, _: Option<i64>) -> anyhow::Result<()> { panic!("captured") }
    async fn void(&self, _: Uuid) -> anyhow::Result<()> { Ok(()) }
    async fn refund(&self, _: Uuid, _: Option<i64>, _: &str) -> anyhow::Result<()> { Ok(()) }
}

struct Telemetry;
#[async_trait::async_trait]
impl TelemetryRepository for Telemetry {
    async fn append(&self, _: &TelemetryEvent) -> anyhow::Result<()> { Ok(()) }
    async fn timeline(&self, _: Uuid, _: Uuid) -> anyhow::Result<Vec<TelemetryEvent>> { Ok(vec![]) }
}

struct Fixture {
    pool:     sqlx::PgPool,
    orders:   Arc<dyn OrderRepository>,
    dispatch: Arc<Dispatch>,
    stores:   Arc<Stores>,
    order:    Order,
    intent:   Uuid,
}

impl Fixture {
    async fn new(url: &str, down_for: u32, cancel_during_offer: bool) -> Self {
        let pool = connect(url).await;
        let tenant = Uuid::new_v4();
        let mut vendor = Vendor::new(
            tenant, Vertical::Restaurant, "Kuya's Lutong Bahay".into(),
            "123 Mabini St".into(), 14.5995, 120.9842,
        );
        vendor.activate();
        PgVendorRepository::new(pool.clone()).save(&vendor).await.expect("save vendor");
        let basket = Basket::new(tenant, Uuid::new_v4());
        PgBasketRepository::new(pool.clone()).save(&basket).await.expect("save basket");
        let order = Order::place(
            tenant, Uuid::new_v4(), basket.id, Uuid::new_v4(),
            vec![VendorLeg::settle(tenant, vendor.id, 34_000, 1_500)],
            7_900, 0, 5_800, 14.5995, 120.9842,
        );
        let total = order.grand_total_cents;
        let order = order.with_payment(PaymentMethod::Online, total);
        let orders: Arc<dyn OrderRepository> = Arc::new(PgOrderRepository::new(pool.clone()));
        orders.save(&order).await.expect("save order");

        let dispatch = Arc::new(Dispatch {
            down_for: Mutex::new(down_for),
            cancel_during_offer: cancel_during_offer.then(|| (pool.clone(), order.id)),
            ..Dispatch::default()
        });
        Fixture {
            pool, orders, dispatch, order,
            stores: Arc::new(Stores::default()),
            intent: Uuid::new_v4(),
        }
    }

    /// `payment.intent.authorized` arrives.
    async fn hold_lands(&self) -> anyhow::Result<()> {
        let event = serde_json::to_value(Event::new(
            "logisticos/payments", "payment.intent.authorized", self.order.tenant_id,
            PaymentIntentAuthorized {
                intent_id: self.intent,
                purpose: "omnideliv_order".into(),
                reference_type: "order".into(),
                reference_id: self.order.id,
                amount_cents: self.order.grand_total_cents,
                currency: "PHP".into(),
            },
        )).expect("event");
        let telemetry: Arc<dyn TelemetryRepository> = Arc::new(Telemetry);
        let dispatch: Arc<dyn CourierDispatch> = self.dispatch.clone();
        let stores: Arc<dyn VendorLegEvents> = self.stores.clone();
        let events: Arc<dyn OrderEvents> = Arc::new(NoopOrderEvents);
        let payments: Arc<dyn OrderPayments> = Arc::new(Payments);
        payment_consumer::handle(
            topics::PAYMENT_INTENT_AUTHORIZED, event, &self.orders, &telemetry, &dispatch,
            &stores, &events, &payments,
        ).await
    }

    async fn sweep(&self) {
        RecoveryService::new(
            self.orders.clone(), Arc::new(Telemetry), self.dispatch.clone(), Arc::new(Payments), 30,
        )
        .with_vendor_events(self.stores.clone())
        .sweep().await.expect("sweep");
    }

    async fn saved(&self) -> Order {
        self.orders.find_by_id(self.order.tenant_id, self.order.id)
            .await.expect("find").expect("order")
    }
}

#[tokio::test]
async fn a_failed_offer_is_completed_by_the_sweep_exactly_once() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url, 1, false).await;
    let id = f.order.id;

    assert!(f.hold_lands().await.is_err(), "field-ops was down");
    let saved = f.saved().await;
    assert_eq!(saved.payment_status, PaymentStatus::Authorized);
    assert_eq!(saved.payment_intent_id, Some(f.intent));
    assert_eq!(saved.status, OrderStatus::Placed);

    // The consumer may still be at work on a hold this fresh.
    f.sweep().await;
    assert_eq!(f.dispatch.offers_of(id), 1);

    sqlx::query(
        "UPDATE omnideliv.orders SET payment_authorized_at = NOW() - INTERVAL '3 minutes' WHERE id = $1",
    )
    .bind(id).execute(&f.pool).await.expect("age the hold");
    f.sweep().await;
    let saved = f.saved().await;
    assert_eq!(saved.status, OrderStatus::AwaitingCourier);
    assert!(saved.courier_task_id.is_some());
    assert_eq!(saved.payment_status, PaymentStatus::Authorized, "the hold is neither taken nor released");
    assert_eq!((f.dispatch.offers_of(id), f.stores.told(id)), (2, 1));

    f.sweep().await;
    f.hold_lands().await.expect("redelivery");
    assert_eq!((f.dispatch.offers_of(id), f.stores.told(id)), (2, 1));
}

#[tokio::test]
async fn the_event_delivered_twice_offers_and_tells_once() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url, 0, false).await;

    f.hold_lands().await.expect("first");
    f.hold_lands().await.expect("second");

    assert_eq!((f.dispatch.offers_of(f.order.id), f.stores.told(f.order.id)), (1, 1));
    assert_eq!(f.saved().await.status, OrderStatus::AwaitingCourier);
}

/// A store can act, or ops cancel, while field-ops is answering. Recording the
/// offer must not write either back.
#[tokio::test]
async fn an_order_cancelled_during_the_offer_stays_cancelled() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url, 0, true).await;

    f.hold_lands().await.expect("handled");

    assert_eq!(f.saved().await.status, OrderStatus::Cancelled);
    assert_eq!(f.dispatch.withdrawn.lock().unwrap().as_slice(), &[f.order.id]);
}
