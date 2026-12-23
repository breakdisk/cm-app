//! The two queries behind "every restaurant refused a delivery order"
//! (`find_delivery_all_refused`, `cancel_refused_delivery`), against a real
//! Postgres.
//!
//! Both are runtime `sqlx::query` strings, so nothing at compile time checks
//! them against the schema. The unit tests in `refused_delivery.rs` run on an
//! in-memory double that mirrors the guards; only this file proves the SQL
//! itself does what that double claims.
//!
//! Requires a running Postgres: skipped locally when DATABASE_URL is unset,
//! fatal in CI where a missing database means the harness broke.

use uuid::Uuid;

use logisticos_omnideliv::domain::entities::{
    Basket, LegStatus, Order, OrderStatus, PaymentMethod, PaymentStatus, Vendor, VendorLeg,
    Vertical,
};
use logisticos_omnideliv::domain::repositories::{BasketRepository, OrderRepository, VendorRepository};
use logisticos_omnideliv::infrastructure::db::{PgBasketRepository, PgOrderRepository, PgVendorRepository};

/// Large enough that rows other tests leave behind cannot push ours out.
const ALL: i64 = 100_000;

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
    repo:   PgOrderRepository,
    tenant: Uuid,
    vendor: Uuid,
}

impl Fixture {
    async fn new(url: &str) -> Self {
        let pool = connect(url).await;
        let tenant = Uuid::new_v4();
        let vendors = PgVendorRepository::new(pool.clone());
        let mut vendor = Vendor::new(
            tenant, Vertical::Restaurant, "Kuya's Lutong Bahay".into(),
            "123 Mabini St".into(), 14.5995, 120.9842,
        );
        vendor.activate();
        vendors.save(&vendor).await.expect("save vendor");
        let repo = PgOrderRepository::new(pool.clone());
        Fixture { pool, repo, tenant, vendor: vendor.id }
    }

    /// A saved order whose legs carry `legs` as their statuses.
    async fn order(&self, legs: &[LegStatus], method: PaymentMethod, authorized: bool) -> Order {
        self.build(legs, method, authorized, false).await
    }

    /// A cash table order, built as dine-in before its first save.
    async fn table(&self, legs: &[LegStatus]) -> Order {
        self.build(legs, PaymentMethod::Cod, false, true).await
    }

    async fn build(
        &self, legs: &[LegStatus], method: PaymentMethod, authorized: bool, dine_in: bool,
    ) -> Order {
        let baskets = PgBasketRepository::new(self.pool.clone());
        let basket = Basket::new(self.tenant, Uuid::new_v4());
        baskets.save(&basket).await.expect("save basket");

        let legs = legs
            .iter()
            .map(|s| {
                let mut l = VendorLeg::settle(self.tenant, self.vendor, 34_000, 1_500);
                l.status = *s;
                l
            })
            .collect();
        let mut o = Order::place(
            self.tenant, Uuid::new_v4(), basket.id, Uuid::new_v4(),
            legs, 7_900, 0, 5_800, 14.5995, 120.9842,
        );
        if dine_in {
            o = o.for_dine_in();
        }
        if method == PaymentMethod::Online {
            let total = o.grand_total_cents;
            o = o.with_payment(PaymentMethod::Online, total);
            if authorized {
                o.payment_authorized(Uuid::new_v4()).expect("pending -> authorized");
            }
        }
        self.repo.save(&o).await.expect("save order");
        o
    }

    async fn refused_ids(&self) -> Vec<Uuid> {
        self.repo
            .find_delivery_all_refused(ALL)
            .await
            .expect("find_delivery_all_refused")
            .into_iter()
            .filter(|(t, _)| *t == self.tenant)
            .map(|(_, id)| id)
            .collect()
    }

    async fn load(&self, id: Uuid) -> Order {
        self.repo.find_by_id(self.tenant, id).await.expect("query").expect("exists")
    }
}

use LegStatus::{Accepted, Failed, Pending, Rejected};

#[tokio::test]
async fn the_sweep_query_finds_exactly_the_orders_the_refusal_path_acts_on() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;

    let cod = f.order(&[Rejected, Rejected], PaymentMethod::Cod, false).await;
    let online = f.order(&[Rejected], PaymentMethod::Online, true).await;
    let failed_too = f.order(&[Rejected, Failed], PaymentMethod::Cod, false).await;

    let unpaid = f.order(&[Rejected], PaymentMethod::Online, false).await;
    let mixed = f.order(&[Rejected, Accepted], PaymentMethod::Cod, false).await;
    let waiting = f.order(&[Rejected, Pending], PaymentMethod::Cod, false).await;
    let no_legs = f.order(&[], PaymentMethod::Cod, false).await;
    let mut claimed = f.order(&[Rejected], PaymentMethod::Cod, false).await;
    claimed.status = OrderStatus::Collecting;
    f.repo.save(&claimed).await.unwrap();
    let mut claimed_card = f.order(&[Rejected], PaymentMethod::Online, true).await;
    claimed_card.status = OrderStatus::Collecting;
    f.repo.save(&claimed_card).await.unwrap();
    let table = f.table(&[Rejected]).await;

    let found = f.refused_ids().await;

    for (o, why) in [(&cod, "cash, all refused"), (&online, "online authorized, all refused"),
                     (&failed_too, "rejected + failed"), (&claimed, "a courier has a cash one")] {
        assert!(found.contains(&o.id), "{why} must be found");
    }
    for (o, why) in [(&unpaid, "online still pending"), (&mixed, "one restaurant accepted"),
                     (&waiting, "one restaurant has not answered"), (&no_legs, "no legs at all"),
                     (&claimed_card, "a courier has a card one"), (&table, "dine-in")] {
        assert!(!found.contains(&o.id), "{why} must not be found");
    }
}

#[tokio::test]
async fn cancelling_a_cash_order_moves_it_once_and_leaves_payment_alone() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let o = f.order(&[Rejected], PaymentMethod::Cod, false).await;

    assert!(f.repo.cancel_refused_delivery(f.tenant, o.id, false).await.unwrap());
    let loaded = f.load(o.id).await;
    assert_eq!(loaded.status, OrderStatus::Cancelled);
    assert_eq!(loaded.payment_status, PaymentStatus::Pending);

    assert!(!f.repo.cancel_refused_delivery(f.tenant, o.id, false).await.unwrap(),
            "the second resolver loses: nothing publishes twice");
    assert!(!f.refused_ids().await.contains(&o.id), "a cancelled order leaves the sweep");
}

#[tokio::test]
async fn cancelling_an_online_order_records_the_void() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let o = f.order(&[Rejected, Rejected], PaymentMethod::Online, true).await;

    assert!(f.repo.cancel_refused_delivery(f.tenant, o.id, true).await.unwrap());
    let loaded = f.load(o.id).await;
    assert_eq!(loaded.status, OrderStatus::Cancelled);
    assert_eq!(loaded.payment_status, PaymentStatus::Voided);
}

#[tokio::test]
async fn a_void_needs_a_hold_that_is_still_authorized() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let mut o = f.order(&[Rejected], PaymentMethod::Online, true).await;
    o.payment_captured().unwrap();
    f.repo.save(&o).await.unwrap();

    assert!(!f.repo.cancel_refused_delivery(f.tenant, o.id, true).await.unwrap(),
            "a captured order is never recorded as voided");
    let loaded = f.load(o.id).await;
    assert_eq!(loaded.status, OrderStatus::Placed);
    assert_eq!(loaded.payment_status, PaymentStatus::Captured);
}

#[tokio::test]
async fn the_cancel_is_guarded_on_tenant_status_and_fulfilment() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;

    let other_tenants = f.order(&[Rejected], PaymentMethod::Cod, false).await;
    assert!(!f.repo.cancel_refused_delivery(Uuid::new_v4(), other_tenants.id, false).await.unwrap(),
            "another tenant's id moves nothing");
    assert_eq!(f.load(other_tenants.id).await.status, OrderStatus::Placed);

    let mut claimed = f.order(&[Rejected], PaymentMethod::Online, true).await;
    claimed.payment_captured().unwrap();
    claimed.status = OrderStatus::Collecting;
    f.repo.save(&claimed).await.unwrap();
    assert!(!f.repo.cancel_refused_delivery(f.tenant, claimed.id, false).await.unwrap(),
            "a charged order a courier holds is ops' business");
    assert_eq!(f.load(claimed.id).await.status, OrderStatus::Collecting);

    let table = f.table(&[Rejected]).await;
    assert!(!f.repo.cancel_refused_delivery(f.tenant, table.id, false).await.unwrap(),
            "a table is table_settlement's");
}

#[tokio::test]
async fn a_queued_offer_withdrawal_survives_a_save_and_is_listed_until_cleared() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let o = f.order(&[Pending], PaymentMethod::Cod, false).await;
    let queued = |all: Vec<(Uuid, Uuid)>| all.contains(&(f.tenant, o.id));

    f.repo.set_offer_withdrawal_pending(f.tenant, o.id, true).await.unwrap();
    f.repo.save(&f.load(o.id).await).await.unwrap();
    assert!(queued(f.repo.find_offer_withdrawals_pending().await.unwrap()));

    f.repo.set_offer_withdrawal_pending(f.tenant, o.id, false).await.unwrap();
    assert!(!queued(f.repo.find_offer_withdrawals_pending().await.unwrap()));
}

#[tokio::test]
async fn an_ended_order_still_holding_an_authorization_is_listed_for_the_sweep() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let mut ended = f.order(&[Pending], PaymentMethod::Online, true).await;
    ended.cancel().expect("cancel");
    f.repo.save(&ended).await.expect("save");
    let live = f.order(&[Pending], PaymentMethod::Online, true).await;

    let owed: Vec<Uuid> = f.repo.find_refund_outstanding().await.unwrap()
        .into_iter().filter(|o| o.tenant_id == f.tenant).map(|o| o.id).collect();

    assert_eq!(owed, vec![ended.id], "not {}", live.id);
}

#[tokio::test]
async fn a_stale_save_does_not_reopen_an_ended_order() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    for ended in [OrderStatus::Cancelled, OrderStatus::Failed, OrderStatus::Delivered] {
        let o = f.order(&[Pending], PaymentMethod::Online, true).await;
        // Read before the order ended, saved after.
        let mut stale = f.load(o.id).await;
        let mut done = f.load(o.id).await;
        done.status = ended;
        f.repo.save(&done).await.unwrap();

        stale.payment_status = PaymentStatus::Captured;
        for open in [OrderStatus::Placed, OrderStatus::AwaitingCourier, OrderStatus::Collecting, OrderStatus::Delivering] {
            stale.status = open;
            f.repo.save(&stale).await.unwrap();
        }
        let now = f.load(o.id).await;
        assert_eq!(now.status, ended);
        assert_eq!(now.payment_status, PaymentStatus::Captured, "money that moved is still recorded");
    }
}

/// Two legs of 340.00, 79.00 fee: the refused one is not owed at the door, on
/// any screen that reads a summary rather than the order.
#[tokio::test]
async fn every_order_list_asks_for_the_cash_due_after_a_refusal() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let due = 34_000 + 7_900;

    let waiting = f.order(&[Rejected, Accepted], PaymentMethod::Cod, false).await;
    f.repo.mark_escalated(f.tenant, waiting.id).await.unwrap();
    let mut held = f.order(&[Rejected, Accepted], PaymentMethod::Cod, false).await;
    held.status = OrderStatus::Collecting;
    f.repo.save(&held).await.unwrap();

    let mine = f.repo.list_summaries_for_customer(f.tenant, waiting.customer_id, 10).await.unwrap();
    assert_eq!(mine[0].cod_amount_cents, due);
    let escalated = f.repo.list_escalated(f.tenant).await.unwrap();
    assert_eq!(escalated[0].cod_amount_cents, due);
    let on_courier = f.repo.list_held(f.tenant, 0).await.unwrap();
    assert_eq!(on_courier[0].cod_amount_cents, due);
}

/// A writer that read the order before the store refused (the courier claim)
/// must not put the leg, and its cash, back.
#[tokio::test]
async fn a_stale_save_does_not_undo_a_refusal() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let stale = f.order(&[Pending, Accepted], PaymentMethod::Cod, false).await;
    let mut refused = stale.clone();
    refused.legs[0].status = Rejected;
    f.repo.save(&refused).await.unwrap();

    f.repo.save(&stale).await.unwrap();

    assert_eq!(f.load(stale.id).await.cod_amount_cents(), 34_000 + 7_900);
}

#[tokio::test]
async fn a_claimed_cash_order_cancels_and_drops_its_open_report() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let mut o = f.order(&[Rejected], PaymentMethod::Cod, false).await;
    o.status = OrderStatus::Collecting;
    o.exception_raised(Uuid::new_v4());
    f.repo.save(&o).await.unwrap();

    assert!(f.repo.cancel_refused_delivery(f.tenant, o.id, false).await.unwrap());
    let loaded = f.load(o.id).await;
    assert_eq!(loaded.status, OrderStatus::Cancelled);
    assert!(loaded.exception_open_at.is_none());
}
