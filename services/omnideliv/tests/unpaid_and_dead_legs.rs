//! What a store sees, is chased about and may act on, against a real Postgres:
//! never an online order whose money is not held.
//!
//! Requires a running Postgres: skipped locally when DATABASE_URL is unset,
//! fatal in CI where a missing database means the harness broke.

use uuid::Uuid;

use logisticos_omnideliv::domain::entities::{
    Basket, LegStatus, Order, PaymentMethod, Vendor, VendorLeg, Vertical,
};
use logisticos_omnideliv::domain::repositories::{
    AwaitingLeg, BasketRepository, LegTransition, OrderRepository, VendorLegRepository,
    VendorRepository,
};
use logisticos_omnideliv::infrastructure::db::{
    PgBasketRepository, PgOrderRepository, PgVendorLegRepository, PgVendorRepository,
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

struct Fixture {
    pool:   sqlx::PgPool,
    orders: PgOrderRepository,
    legs:   PgVendorLegRepository,
    tenant: Uuid,
    vendor: Uuid,
}

impl Fixture {
    async fn new(url: &str) -> Self {
        let pool = connect(url).await;
        let tenant = Uuid::new_v4();
        let mut vendor = Vendor::new(
            tenant, Vertical::Restaurant, "Kuya's Lutong Bahay".into(),
            "123 Mabini St".into(), 14.5995, 120.9842,
        );
        vendor.activate();
        PgVendorRepository::new(pool.clone()).save(&vendor).await.expect("save vendor");
        Fixture {
            orders: PgOrderRepository::new(pool.clone()),
            legs: PgVendorLegRepository::new(pool.clone()),
            pool, tenant, vendor: vendor.id,
        }
    }

    /// A saved order with one leg. `payment` is `None` for cash, else the
    /// online order's `payment_status`.
    async fn order(&self, leg: LegStatus, payment: Option<&str>, dine_in: bool) -> Order {
        let basket = Basket::new(self.tenant, Uuid::new_v4());
        PgBasketRepository::new(self.pool.clone()).save(&basket).await.expect("save basket");
        let mut l = VendorLeg::settle(self.tenant, self.vendor, 34_000, 1_500);
        l.status = leg;
        let mut o = Order::place(
            self.tenant, Uuid::new_v4(), basket.id, Uuid::new_v4(),
            vec![l], 7_900, 0, 5_800, 14.5995, 120.9842,
        );
        if dine_in {
            o = o.for_dine_in();
        }
        if payment.is_some() {
            let total = o.grand_total_cents;
            o = o.with_payment(PaymentMethod::Online, total);
        }
        self.orders.save(&o).await.expect("save order");
        if let Some(status) = payment {
            self.pay(o.id, status).await;
        }
        o
    }

    async fn pay(&self, order: Uuid, status: &str) {
        sqlx::query(
            "UPDATE omnideliv.orders SET payment_status = $2,
                    payment_authorized_at = CASE WHEN $2 IN ('authorized','captured') THEN NOW() END
              WHERE id = $1",
        )
        .bind(order).bind(status)
        .execute(&self.pool).await.expect("set payment");
    }

    async fn queued(&self, order: &Order) -> bool {
        self.legs.list_open(self.tenant, self.vendor).await.expect("list_open")
            .iter().any(|r| r.order_id == order.id)
    }

    async fn swept(&self, order: &Order) -> Option<AwaitingLeg> {
        self.legs.find_awaiting_acceptance().await.expect("sweep query")
            .into_iter().find(|l| l.order_id == order.id)
    }

    async fn act(&self, order: &Order, to: LegStatus) -> LegTransition {
        self.legs
            .transition(self.tenant, self.vendor, order.legs[0].id, to, Some(10), Some("closed"))
            .await.expect("transition")
    }

    /// Ages a leg, as if its order had been placed that long ago.
    async fn age(&self, order: &Order, minutes: i32) {
        sqlx::query(
            "UPDATE omnideliv.order_vendor_legs
                SET created_at = NOW() - make_interval(mins => $2) WHERE order_id = $1",
        )
        .bind(order.id).bind(minutes)
        .execute(&self.pool).await.expect("age the leg");
    }
}

#[tokio::test]
async fn a_store_cannot_see_or_act_on_an_online_order_nobody_has_paid_for() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;

    for dine_in in [false, true] {
        for payment in ["pending", "failed", "voided"] {
            let case = format!("{payment}, dine_in={dine_in}");
            let order = f.order(LegStatus::Pending, Some(payment), dine_in).await;
            assert!(!f.queued(&order).await, "queued: {case}");
            assert!(f.swept(&order).await.is_none(), "swept: {case}");
            for to in [LegStatus::Accepted, LegStatus::Rejected] {
                assert_eq!(f.act(&order, to).await,
                    LegTransition::NoOp { current: LegStatus::Pending }, "{to:?}: {case}");
            }
            let accepted = f.order(LegStatus::Accepted, Some(payment), dine_in).await;
            assert_eq!(f.act(&accepted, LegStatus::Ready).await,
                LegTransition::NoOp { current: LegStatus::Accepted }, "ready: {case}");
        }
    }
}

#[tokio::test]
async fn cash_and_paid_online_orders_reach_the_store() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;

    for dine_in in [false, true] {
        for payment in [None, Some("authorized"), Some("captured")] {
            let case = format!("{payment:?}, dine_in={dine_in}");
            let order = f.order(LegStatus::Pending, payment, dine_in).await;
            assert!(f.queued(&order).await, "queued: {case}");
            assert!(f.swept(&order).await.is_some(), "swept: {case}");
            for to in [LegStatus::Accepted, LegStatus::Ready] {
                assert!(matches!(f.act(&order, to).await, LegTransition::Applied { .. }),
                    "{to:?}: {case}");
            }
            let refused = f.order(LegStatus::Pending, payment, dine_in).await;
            assert!(matches!(f.act(&refused, LegStatus::Rejected).await,
                LegTransition::Applied { .. }), "reject: {case}");
        }
    }
}

/// A store first hears of an online order when the hold lands, so it gets the
/// same grace then as it would for a cash order placed at that moment.
#[tokio::test]
async fn the_unanswered_clock_of_an_online_order_starts_when_the_hold_lands() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;

    let order = f.order(LegStatus::Pending, Some("pending"), false).await;
    f.age(&order, 20).await;
    f.pay(order.id, "authorized").await;
    let leg = f.swept(&order).await.expect("visible once paid");
    assert!((chrono::Utc::now() - leg.created_at).num_minutes() < 1, "{}", leg.created_at);

    let cash = f.order(LegStatus::Pending, None, false).await;
    f.age(&cash, 20).await;
    let leg = f.swept(&cash).await.expect("cash");
    assert!((chrono::Utc::now() - leg.created_at).num_minutes() >= 19);
}

/// Legs never leave `pending` when their order ends or once they are raised, so
/// they pile up. They must not take the sweep's page from a live order.
#[tokio::test]
async fn dead_legs_do_not_crowd_a_live_one_out_of_the_sweep() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;

    for dead in ["cancelled", "failed", "delivered", "escalated"] {
        let order = f.order(LegStatus::Pending, None, false).await;
        if dead == "escalated" {
            f.legs.mark_escalated(f.tenant, order.legs[0].id).await.expect("stamp");
        } else {
            sqlx::query("UPDATE omnideliv.orders SET status = $2 WHERE id = $1")
                .bind(order.id).bind(dead)
                .execute(&f.pool).await.expect("end the order");
        }
        assert!(f.swept(&order).await.is_none(), "{dead} is still swept");

        // More of them than the page holds, all older than anything live.
        sqlx::query(
            "INSERT INTO omnideliv.order_vendor_legs
                 (id, order_id, tenant_id, vendor_id, goods_subtotal_cents, commission_bps,
                  commission_cents, payout_cents, status, created_at, escalated_at)
             SELECT gen_random_uuid(), order_id, tenant_id, vendor_id, goods_subtotal_cents,
                    commission_bps, commission_cents, payout_cents, status,
                    NOW() - INTERVAL '30 days', escalated_at
               FROM omnideliv.order_vendor_legs, generate_series(1, 150)
              WHERE order_id = $1",
        )
        .bind(order.id)
        .execute(&f.pool).await.expect("pile up");
    }

    let live = f.order(LegStatus::Pending, None, false).await;
    assert!(f.swept(&live).await.is_some(), "the new order was starved");
}
