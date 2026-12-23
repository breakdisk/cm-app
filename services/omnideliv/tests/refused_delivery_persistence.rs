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

use std::sync::Arc;

use uuid::Uuid;

use logisticos_omnideliv::application::services::{AuthorizedIntent, OrderPayments};
use logisticos_omnideliv::domain::entities::{
    Basket, LegStatus, Order, OrderStatus, PaymentMethod, PaymentStatus, Vendor, VendorLeg,
    Vertical,
};
use logisticos_omnideliv::domain::repositories::{
    BasketRepository, LegTransition, OrderRepository, VendorLegRepository, VendorRepository,
};
use logisticos_omnideliv::infrastructure::db::{
    PgTelemetryRepository, PgVendorLedgerRepository, PgVendorLegRepository,
};
use logisticos_omnideliv::infrastructure::messaging::{
    CourierEvent, CourierMilestoneHandler, NoopOrderEvents,
};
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

// ── Collected against refused, on two connections ───────────────────────────

struct NoPayments;
#[async_trait::async_trait]
impl OrderPayments for NoPayments {
    async fn authorize(&self, _: Uuid, _: Uuid, _: i64, _: &str, _: &str)
        -> anyhow::Result<AuthorizedIntent> { unreachable!("cash order") }
    async fn capture(&self, _: Uuid, _: Option<i64>) -> anyhow::Result<()> { unreachable!("cash order") }
    async fn void(&self, _: Uuid) -> anyhow::Result<()> { unreachable!("cash order") }
    async fn refund(&self, _: Uuid, _: Option<i64>, _: &str) -> anyhow::Result<()> {
        unreachable!("cash order")
    }
}

impl Fixture {
    /// A claimed cash order with two stores yet to answer.
    async fn claimed(&self) -> Order {
        let mut o = self.order(&[Pending, Pending], PaymentMethod::Cod, false).await;
        o.status = OrderStatus::Collecting;
        self.repo.save(&o).await.expect("claim");
        o
    }

    async fn collect(&self, o: &Order) -> anyhow::Result<()> {
        CourierMilestoneHandler::new(
            Arc::new(PgOrderRepository::new(self.pool.clone())),
            Arc::new(PgVendorLedgerRepository::new(self.pool.clone())),
            Arc::new(PgTelemetryRepository::new(self.pool.clone())),
            Arc::new(NoopOrderEvents),
            Arc::new(NoPayments),
        )
        .handle(CourierEvent::Collected {
            tenant_id: self.tenant, product: "omnideliv".into(), external_ref: o.id,
            courier_id: Uuid::new_v4(), vendor_id: o.legs[0].vendor_id, device_timestamp: None,
        })
        .await
    }

    async fn credits(&self, leg_id: Uuid) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM omnideliv.vendor_ledger_entries WHERE leg_id = $1")
            .bind(leg_id).fetch_one(&self.pool).await.expect("count")
    }

    async fn refuse(&self, o: &Order) -> LegTransition {
        PgVendorLegRepository::new(self.pool.clone())
            .transition(self.tenant, self.vendor, o.legs[0].id, Rejected, None, Some("sold out"))
            .await
            .expect("transition")
    }

    /// Writes a leg status on another connection and leaves it uncommitted.
    async fn holding(&self, leg_id: Uuid, status: &str) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.pool.begin().await.expect("begin");
        sqlx::query("UPDATE omnideliv.order_vendor_legs SET status = $2 WHERE id = $1")
            .bind(leg_id).bind(status).execute(&mut *tx).await.expect("update");
        tx
    }

    async fn leg_status(&self, o: &Order) -> LegStatus {
        self.load(o.id).await.legs.iter().find(|l| l.id == o.legs[0].id).expect("leg").status
    }
}

fn pause() -> tokio::time::Sleep {
    tokio::time::sleep(std::time::Duration::from_millis(500))
}

#[tokio::test]
async fn a_refusal_in_flight_when_the_collection_lands_is_never_credited() {
    let Some(url) = database_url() else { return };
    let f = Arc::new(Fixture::new(&url).await);
    let o = f.claimed().await;

    let tx = f.holding(o.legs[0].id, "rejected").await;
    let (g, order) = (f.clone(), o.clone());
    let collection = tokio::spawn(async move { g.collect(&order).await });
    pause().await;
    tx.commit().await.expect("commit");
    collection.await.expect("join").expect("handled");

    assert_eq!(f.leg_status(&o).await, Rejected);
    assert_eq!(f.credits(o.legs[0].id).await, 0, "a refused store is owed nothing");
}

#[tokio::test]
async fn a_refusal_in_flight_behind_a_collection_is_refused() {
    let Some(url) = database_url() else { return };
    let f = Arc::new(Fixture::new(&url).await);
    let o = f.claimed().await;

    let tx = f.holding(o.legs[0].id, "picked_up").await;
    let (g, order) = (f.clone(), o.clone());
    let refusal = tokio::spawn(async move { g.refuse(&order).await });
    pause().await;
    tx.commit().await.expect("commit");

    assert!(!matches!(refusal.await.expect("join"), LegTransition::Applied { .. }));
    assert_eq!(f.leg_status(&o).await, LegStatus::PickedUp);
}

#[tokio::test]
async fn a_collected_leg_stays_collected_and_is_credited_once() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let o = f.claimed().await;
    let stale = f.load(o.id).await;

    let (a, b) = tokio::join!(f.collect(&o), f.collect(&o));
    a.expect("first");
    b.expect("second");
    let credited = f.credits(o.legs[0].id).await;
    assert!(credited > 0);
    f.collect(&o).await.expect("redelivery");
    assert_eq!(f.credits(o.legs[0].id).await, credited);

    // A writer that read the order before the collection.
    f.repo.save(&stale).await.expect("stale save");
    assert_eq!(f.leg_status(&o).await, LegStatus::PickedUp);
    assert!(!matches!(f.refuse(&o).await, LegTransition::Applied { .. }));
}

/// The leg and its credit commit together, so a retry after a failed order save
/// finds the leg collected and still has to move the order on.
#[tokio::test]
async fn a_redelivery_moves_on_an_order_left_behind_its_legs() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let mut o = f.order(&[Pending], PaymentMethod::Cod, false).await;
    o.status = OrderStatus::Collecting;
    f.repo.save(&o).await.expect("claim");
    f.holding(o.legs[0].id, "picked_up").await.commit().await.expect("commit");

    f.collect(&o).await.expect("handled");

    assert_eq!(f.load(o.id).await.status, OrderStatus::Delivering);
}

// ── Re-offering a paid order nobody was offered ─────────────────────────────

impl Fixture {
    /// A paid card order, `placed`, authorized `mins` ago.
    async fn unoffered(&self, mins: i64) -> Order {
        let mut o = self.order(&[Pending], PaymentMethod::Online, true).await;
        o.payment_authorized_at = Some(chrono::Utc::now() - chrono::Duration::minutes(mins));
        self.repo.save(&o).await.expect("age the hold");
        o
    }

    async fn take(&self, o: &Order) -> bool {
        self.repo.claim_reoffer(o.tenant_id, o.id, 2, 30).await.expect("claim_reoffer")
    }
}

#[tokio::test]
async fn a_reoffer_is_taken_by_one_sweep_at_a_time() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    for _ in 0..5 {
        let o = f.unoffered(3).await;
        let (a, b) = tokio::join!(f.take(&o), f.take(&o));
        assert!(a ^ b, "exactly one takes it: {a} {b}");
        assert!(!f.take(&o).await);
    }
}

#[tokio::test]
async fn a_reoffer_rechecks_the_stored_order() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;

    for mins in [1, 31] {
        let o = f.unoffered(mins).await;
        assert!(!f.take(&o).await, "{mins} minutes is outside the window");
    }

    let mut claimed = f.unoffered(3).await;
    claimed.status = OrderStatus::Collecting;
    f.repo.save(&claimed).await.expect("claim");
    assert!(!f.take(&claimed).await);

    let mut ended = f.unoffered(3).await;
    ended.cancel().expect("cancel");
    f.repo.save(&ended).await.expect("save");
    assert!(!f.take(&ended).await);

    let unpaid = f.order(&[Pending], PaymentMethod::Online, false).await;
    assert!(!f.take(&unpaid).await);

    let cash = f.order(&[Pending], PaymentMethod::Cod, false).await;
    assert!(!f.take(&cash).await);

    // The first offer is still owed: `authorization_followup` makes it.
    let owed = f.unoffered(3).await;
    f.repo.set_authorization_owed(f.tenant, owed.id).await.expect("owed");
    assert!(!f.take(&owed).await);

    let other = f.unoffered(3).await;
    assert!(!f.repo.claim_reoffer(Uuid::new_v4(), other.id, 2, 30).await.expect("foreign"));
    assert!(f.take(&other).await);
}
