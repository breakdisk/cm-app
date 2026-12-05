//! `PgVendorLedgerRepository::save` against a real Postgres.
//!
//! Every money rule in `save` lives in SQL: the row lock, the per-leg dedupe,
//! the balance recomputed from the entries, the refusal of a closed ledger. The
//! unit tests use a fake ledger and reach none of it, and both the dine-in and
//! the courier credit paths go through it.
//!
//! Also covers migration 0034: the widened `kind` CHECK, and the unique index
//! that backs the dedupe across periods.
//!
//! Requires a running Postgres: skipped locally when DATABASE_URL is unset,
//! fatal in CI where a missing database means the harness broke.

use std::sync::Arc;

use sqlx::Row;
use uuid::Uuid;

use logisticos_omnideliv::domain::entities::{Vendor, VendorLedger, Vertical};
use logisticos_omnideliv::domain::repositories::{VendorLedgerRepository, VendorRepository};
use logisticos_omnideliv::infrastructure::db::{PgVendorLedgerRepository, PgVendorRepository};

const PERIOD: &str = "2026-W49";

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
        .max_connections(12)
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
    repo:   Arc<PgVendorLedgerRepository>,
    tenant: Uuid,
    vendor: Uuid,
}

impl Fixture {
    async fn new() -> Option<Self> {
        let url = database_url()?;
        let pool = connect(&url).await;
        let tenant = Uuid::new_v4();
        let mut vendor = Vendor::new(
            tenant, Vertical::Restaurant, "Stall".into(),
            "123 Mabini St".into(), 14.5995, 120.9842,
        );
        vendor.activate();
        PgVendorRepository::new(pool.clone()).save(&vendor).await.expect("save vendor");
        Some(Self {
            repo: Arc::new(PgVendorLedgerRepository::new(pool.clone())),
            pool,
            tenant,
            vendor: vendor.id,
        })
    }

    /// An open ledger row with nothing in it, as the first credit leaves one.
    async fn open(&self, period: &str) -> VendorLedger {
        let l = VendorLedger::open(self.tenant, self.vendor, period.into());
        self.repo.save(&l).await.expect("create ledger");
        self.load(period).await
    }

    async fn load(&self, period: &str) -> VendorLedger {
        self.repo.find_open(self.tenant, self.vendor, period).await
            .expect("find_open").expect("ledger is open")
    }

    async fn entry_count(&self) -> i64 {
        sqlx::query(
            "SELECT COUNT(*) AS n
               FROM omnideliv.vendor_ledger_entries e
               JOIN omnideliv.vendor_ledgers l ON l.id = e.ledger_id
              WHERE l.tenant_id = $1",
        )
        .bind(self.tenant).fetch_one(&self.pool).await.expect("count").get("n")
    }

    async fn set_status(&self, ledger: Uuid, status: &str) {
        sqlx::query("UPDATE omnideliv.vendor_ledgers SET status = $2 WHERE id = $1")
            .bind(ledger).bind(status).execute(&self.pool).await.expect("set status");
    }
}

/// The cash-table shape survives the round trip, which also proves migration
/// 0034 really widened the `kind` CHECK: `cash_held` is refused without it.
#[tokio::test]
async fn a_cash_table_leaves_the_store_owing_the_commission() {
    let Some(f) = Fixture::new().await else { return };
    let mut l = VendorLedger::open(f.tenant, f.vendor, PERIOD.into());
    let leg = Uuid::new_v4();
    assert!(!f.repo.leg_credited(f.tenant, leg).await.expect("leg_credited"));

    l.credit_leg_cash_held(34_000, 5_100, Uuid::new_v4(), leg);
    f.repo.save(&l).await.expect("save");

    let stored = f.load(PERIOD).await;
    assert_eq!(stored.balance_cents, -5_100);
    assert_eq!(stored.entries.len(), 3);
    assert_eq!(stored.recomputed_balance_cents(), stored.balance_cents);
    assert!(f.repo.leg_credited(f.tenant, leg).await.expect("leg_credited"));
    assert!(
        !f.repo.leg_credited(Uuid::new_v4(), leg).await.expect("leg_credited"),
        "another tenant must not see this leg as credited",
    );
}

/// The migration must not have turned the CHECK into "anything goes".
#[tokio::test]
async fn an_unknown_kind_is_still_refused() {
    let Some(f) = Fixture::new().await else { return };
    let l = f.open(PERIOD).await;
    let r = sqlx::query(
        "INSERT INTO omnideliv.vendor_ledger_entries (ledger_id, kind, amount_cents)
         VALUES ($1, 'made_up', 1)",
    )
    .bind(l.id).execute(&f.pool).await;
    assert!(r.is_err(), "the kind CHECK is gone");
}

/// The lost-money bug: writers that loaded the same ledger and append different
/// numbers of entries (a cash table three, a courier collection two). All of
/// them must land, and the balance must be the sum of all of them.
#[tokio::test]
async fn concurrent_credits_for_different_legs_all_land() {
    let Some(f) = Fixture::new().await else { return };
    let base = f.open(PERIOD).await;

    let mut tasks = Vec::new();
    for i in 0..10 {
        let mut mine = base.clone();
        if i % 2 == 0 {
            mine.credit_leg_cash_held(10_000, 1_500, Uuid::new_v4(), Uuid::new_v4());
        } else {
            mine.credit_leg(10_000, 1_500, Uuid::new_v4(), Uuid::new_v4());
        }
        let repo = f.repo.clone();
        tasks.push(tokio::spawn(async move { repo.save(&mine).await }));
    }
    for t in tasks {
        t.await.expect("join").expect("every credit lands");
    }

    let stored = f.load(PERIOD).await;
    assert_eq!(stored.entries.len(), 5 * 3 + 5 * 2);
    // 5 cash legs at -1_500, 5 courier legs at +8_500.
    assert_eq!(stored.balance_cents, 5 * -1_500 + 5 * 8_500);
    assert_eq!(stored.recomputed_balance_cents(), stored.balance_cents);
}

/// The vendor-action fast path and the sweep settle the same leg at once. Both
/// passed `leg_credited`, and their entry ids differ, so only the dedupe under
/// the lock stands between the store and a double credit.
#[tokio::test]
async fn concurrent_credits_for_the_same_leg_land_once() {
    let Some(f) = Fixture::new().await else { return };
    let base = f.open(PERIOD).await;
    let (order, leg) = (Uuid::new_v4(), Uuid::new_v4());

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let mut mine = base.clone();
        mine.credit_leg_cash_held(34_000, 5_100, order, leg);
        let repo = f.repo.clone();
        tasks.push(tokio::spawn(async move { repo.save(&mine).await }));
    }
    for t in tasks {
        t.await.expect("join").expect("a duplicate is skipped, not an error");
    }

    let stored = f.load(PERIOD).await;
    assert_eq!(stored.entries.len(), 3, "one credit, however many settlers");
    assert_eq!(stored.balance_cents, -5_100);
}

/// First credit of the period, racing: each writer mints its own ledger row and
/// `(tenant, vendor, period)` lets one in. The others must post into the winner's
/// ledger rather than fail: an error here spends the courier event's retries
/// and, once they run out, is a store that is not paid until someone replays it.
#[tokio::test]
async fn a_race_to_open_the_period_loses_no_credit() {
    let Some(f) = Fixture::new().await else { return };

    let mut tasks = Vec::new();
    for _ in 0..4 {
        let mut mine = VendorLedger::open(f.tenant, f.vendor, PERIOD.into());
        mine.credit_leg(10_000, 1_500, Uuid::new_v4(), Uuid::new_v4());
        let repo = f.repo.clone();
        tasks.push(tokio::spawn(async move { repo.save(&mine).await }));
    }
    for t in tasks {
        t.await.expect("join").expect("every credit lands");
    }

    let stored = f.load(PERIOD).await;
    assert_eq!(stored.entries.len(), 4 * 2);
    assert_eq!(stored.balance_cents, 4 * 8_500);
    assert_eq!(stored.recomputed_balance_cents(), stored.balance_cents);
    assert_eq!(f.entry_count().await, 4 * 2, "every entry is in the one ledger");
}

/// The same race, lost after the winner's period already closed.
#[tokio::test]
async fn a_second_ledger_for_a_closed_period_is_refused() {
    let Some(f) = Fixture::new().await else { return };
    let first = f.open(PERIOD).await;
    f.set_status(first.id, "closed").await;

    let mut second = VendorLedger::open(f.tenant, f.vendor, PERIOD.into());
    second.credit_leg(10_000, 1_500, Uuid::new_v4(), Uuid::new_v4());
    assert!(f.repo.save(&second).await.is_err());
    assert_eq!(f.entry_count().await, 0);
}

/// A replayed save of the same copy is a no-op on the money.
#[tokio::test]
async fn saving_the_same_copy_twice_changes_nothing() {
    let Some(f) = Fixture::new().await else { return };
    let mut l = f.open(PERIOD).await;
    l.credit_leg(10_000, 1_500, Uuid::new_v4(), Uuid::new_v4());
    l.adjust(-200, "correction".into());
    f.repo.save(&l).await.expect("save");
    f.repo.save(&l).await.expect("replay");

    let stored = f.load(PERIOD).await;
    assert_eq!(stored.entries.len(), 3);
    assert_eq!(stored.balance_cents, 8_300);
}

/// Payouts and adjustments carry no leg, and two that look alike are two.
#[tokio::test]
async fn entries_without_a_leg_are_never_deduplicated() {
    let Some(f) = Fixture::new().await else { return };
    let mut l = f.open(PERIOD).await;
    l.adjust(-100, "a".into());
    l.adjust(-100, "a".into());
    l.record_payout(50, None);
    l.record_payout(50, None);
    f.repo.save(&l).await.expect("save");

    let stored = f.load(PERIOD).await;
    assert_eq!(stored.entries.len(), 4);
    assert_eq!(stored.balance_cents, -300);
}

/// The period closed between the caller's load and its save.
#[tokio::test]
async fn a_ledger_that_closed_meanwhile_takes_no_new_entries() {
    let Some(f) = Fixture::new().await else { return };
    let mut stale = f.open(PERIOD).await;
    f.set_status(stale.id, "closed").await;

    stale.credit_leg(10_000, 1_500, Uuid::new_v4(), Uuid::new_v4());
    assert!(f.repo.save(&stale).await.is_err());
    assert_eq!(f.entry_count().await, 0);

    // The caller's stale `open` must not reopen it either.
    assert!(
        f.repo.find_open(f.tenant, f.vendor, PERIOD).await.expect("find_open").is_none(),
        "a stale copy reopened a closed period",
    );
}

/// A ledger id is not authority: the tenant has to match too.
#[tokio::test]
async fn another_tenants_ledger_takes_no_entries() {
    let Some(f) = Fixture::new().await else { return };
    let mut l = f.open(PERIOD).await;
    l.tenant_id = Uuid::new_v4();
    l.credit_leg(10_000, 1_500, Uuid::new_v4(), Uuid::new_v4());
    assert!(f.repo.save(&l).await.is_err());
    assert_eq!(f.entry_count().await, 0);
}

/// The ISO week rolls over between two settlers of one leg: different ledgers,
/// so the row lock does not serialise them. Sequentially the dedupe reads the
/// first one's entries and skips.
#[tokio::test]
async fn a_leg_credited_last_period_is_not_credited_again_in_this_one() {
    let Some(f) = Fixture::new().await else { return };
    let (order, leg) = (Uuid::new_v4(), Uuid::new_v4());
    let mut last = f.open("2026-W48").await;
    last.credit_leg(10_000, 1_500, order, leg);
    f.repo.save(&last).await.expect("save");

    let mut this = f.open(PERIOD).await;
    this.credit_leg(10_000, 1_500, order, leg);
    f.repo.save(&this).await.expect("skipped, not an error");

    assert_eq!(f.load(PERIOD).await.balance_cents, 0);
    assert_eq!(f.entry_count().await, 2);
}

/// The same rollover, truly concurrent: only the unique index can stop it. The
/// loser may skip (it saw the winner's commit) or fail on the index; either way
/// the leg is credited exactly once and no ledger holds half a credit.
#[tokio::test]
async fn a_leg_racing_across_two_periods_is_credited_once() {
    let Some(f) = Fixture::new().await else { return };
    let a0 = f.open("2026-W48").await;
    let b0 = f.open(PERIOD).await;

    // Repeated because one round can serialise by luck.
    for _ in 0..20 {
        let (order, leg) = (Uuid::new_v4(), Uuid::new_v4());
        let (mut a, mut b) = (a0.clone(), b0.clone());
        a.credit_leg_cash_held(10_000, 1_500, order, leg);
        b.credit_leg_cash_held(10_000, 1_500, order, leg);
        let (ra, rb) = tokio::join!(f.repo.save(&a), f.repo.save(&b));
        assert!(ra.is_ok() || rb.is_ok(), "one of the two must land: {ra:?} / {rb:?}");

        let rows = sqlx::query(
            "SELECT COUNT(*) AS n, COUNT(DISTINCT ledger_id) AS ledgers
               FROM omnideliv.vendor_ledger_entries WHERE leg_id = $1",
        )
        .bind(leg).fetch_one(&f.pool).await.expect("count");
        assert_eq!(rows.get::<i64, _>("n"), 3);
        assert_eq!(rows.get::<i64, _>("ledgers"), 1, "a credit split across two periods");
    }

    for p in ["2026-W48", PERIOD] {
        let l = f.load(p).await;
        assert_eq!(l.recomputed_balance_cents(), l.balance_cents);
    }
}
