//! The routes against a real database.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use logisticos_auth::claims::Claims;
use sqlx::{postgres::PgPoolOptions, PgPool, Row};

use super::*;
use crate::domain::entities::{Courier, CourierLedger};
use crate::domain::repositories::CourierRepository;
use crate::infrastructure::db::{
    CourierLedgerRepository, PgCourierLedgerRepository, PgCourierRepository,
};

struct Fx {
    pool: PgPool,
    repo: Arc<PgCashHandinRepository>,
    ledgers: PgCourierLedgerRepository,
    tenant: Uuid,
    courier: Courier,
    ops: Uuid,
}

async fn fixture() -> Option<Fx> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL is unset while CI is set; these tests must not be skipped here."
        );
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = PgPoolOptions::new()
        .after_connect(|c, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO field_ops, public").execute(&mut *c).await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .expect("connect");
    logisticos_common::migrations::run(&pool, "field_ops", &sqlx::migrate!("./migrations"))
        .await
        .expect("migrate");

    let tenant = Uuid::new_v4();
    let courier =
        Courier::new(tenant, Uuid::new_v4(), "Cash".into(), "Holder".into(), "+63".into());
    PgCourierRepository::new(pool.clone(), false).save(&courier).await.expect("courier");
    Some(Fx {
        repo: Arc::new(PgCashHandinRepository::new(pool.clone())),
        ledgers: PgCourierLedgerRepository::new(pool.clone()),
        pool,
        tenant,
        courier,
        ops: Uuid::new_v4(),
    })
}

impl Fx {
    async fn collect(&self, period: &str, cents: i64) -> Uuid {
        let mut l = CourierLedger::open(self.tenant, self.courier.id, period.into());
        l.record_cod_collected(cents, Uuid::new_v4());
        self.ledgers.save(&l).await.expect("ledger");
        l.id
    }

    /// `(balance, sum of entries, entry count)` of one ledger.
    async fn ledger(&self, id: Uuid) -> (i64, i64, i64) {
        let r = sqlx::query(
            "SELECT l.balance_cents, SUM(e.amount_cents)::BIGINT AS total, COUNT(*) AS n
               FROM field_ops.courier_ledgers l
               JOIN field_ops.courier_ledger_entries e ON e.ledger_id = l.id
              WHERE l.id = $1 GROUP BY l.balance_cents",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await
        .expect("ledger row");
        (r.get("balance_cents"), r.get("total"), r.get("n"))
    }

    fn caller(&self, tenant: Uuid, user: Uuid, permissions: &[&str]) -> AuthClaims {
        AuthClaims(Claims::new(
            user, tenant, "demo".into(), "internal".into(), "u@example.test".into(),
            Vec::new(), permissions.iter().map(|p| p.to_string()).collect(), 3600,
        ))
    }

    fn ops(&self) -> AuthClaims {
        self.caller(self.tenant, self.ops, &[permissions::PAYMENTS_RECONCILE])
    }

    async fn declare(&self, cents: i64) -> Result<RemitResponse, StatusCode> {
        declare(
            State(self.repo.clone()),
            self.caller(self.tenant, self.courier.user_id, &[]),
            Json(RemitRequest { amount_cents: cents, reference: None }),
        )
        .await
        .map(|r| r.0)
    }

    async fn confirm(&self, who: AuthClaims, id: Uuid, received: Option<i64>)
        -> Result<DecisionResponse, StatusCode> {
        confirm(State(self.repo.clone()), who, Path(id),
                Json(ConfirmRequest { received_cents: received }))
            .await
            .map(|r| r.0)
    }

    async fn reject(&self, who: AuthClaims, id: Uuid, note: &str)
        -> Result<DecisionResponse, StatusCode> {
        reject(State(self.repo.clone()), who, Path(id),
               Json(RejectRequest { note: note.into() }))
            .await
            .map(|r| r.0)
    }

    async fn record(&self, who: AuthClaims, cents: i64, key: Option<Uuid>)
        -> Result<DecisionResponse, StatusCode> {
        record(
            State(self.repo.clone()),
            who,
            Path(self.courier.id),
            Json(RecordRequest {
                received_cents: cents,
                reference: Some("counter".into()),
                idempotency_id: key,
            }),
        )
        .await
        .map(|r| r.0)
    }

    async fn pending(&self) -> ListResponse {
        list(State(self.repo.clone()), self.ops(), Query(ListQuery { status: None }))
            .await
            .expect("list")
            .0
    }
}

#[tokio::test]
async fn declaring_changes_no_balance_and_only_one_may_be_pending() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;

    assert_eq!(fx.declare(1_001).await.err(), Some(StatusCode::CONFLICT));
    let res = fx.declare(400).await.expect("declare");

    assert_eq!((res.status, res.cash_still_held_cents), ("pending", 1_000));
    assert_eq!(fx.ledger(week).await, (-1_000, -1_000, 1));
    assert_eq!(fx.declare(100).await.err(), Some(StatusCode::CONFLICT));

    let listed = fx.pending().await;
    assert_eq!(listed.handins.len(), 1);
    assert_eq!(listed.handins[0].courier_name, "Cash Holder");
    assert_eq!(listed.handins[0].cash_held_cents, 1_000);
    assert_eq!(listed.holding.len(), 1);
    assert!(listed.holding[0].has_pending);
}

#[tokio::test]
async fn confirming_credits_once() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let id = fx.declare(1_000).await.expect("declare").id;

    let res = fx.confirm(fx.ops(), id, None).await.expect("confirm");
    assert_eq!(res.cash_still_held_cents, 0);
    assert_eq!(fx.confirm(fx.ops(), id, None).await.err(), Some(StatusCode::CONFLICT));
    assert_eq!(fx.reject(fx.ops(), id, "late").await.err(), Some(StatusCode::CONFLICT));

    assert_eq!(fx.ledger(week).await, (0, 0, 2));
}

#[tokio::test]
async fn a_partial_amount_leaves_the_rest_held() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let id = fx.declare(1_000).await.expect("declare").id;

    let res = fx.confirm(fx.ops(), id, Some(300)).await.expect("confirm");

    assert_eq!(res.cash_still_held_cents, 700);
    assert_eq!(fx.ledger(week).await, (-700, -700, 2));
    assert!(fx.declare(700).await.is_ok());
}

#[tokio::test]
async fn cash_from_an_earlier_week_is_cleared_first() {
    let Some(fx) = fixture().await else { return };
    let newer = fx.collect("2026-W51", 500).await;
    let older = fx.collect("2026-W49", 1_000).await;

    assert_eq!(fx.declare(1_501).await.err(), Some(StatusCode::CONFLICT));
    let res = fx.record(fx.ops(), 1_200, None).await.expect("record");

    assert_eq!(res.cash_still_held_cents, 300);
    assert_eq!(fx.ledger(older).await, (0, 0, 2));
    assert_eq!(fx.ledger(newer).await, (-300, -300, 2));
}

#[tokio::test]
async fn more_than_is_held_writes_nothing() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let too_much = fx.record(fx.ops(), 1_001, None).await;
    assert_eq!(too_much.err(), Some(StatusCode::UNPROCESSABLE_ENTITY));

    let id = fx.declare(500).await.expect("declare").id;
    let too_much = fx.confirm(fx.ops(), id, Some(1_001)).await;

    assert_eq!(too_much.err(), Some(StatusCode::UNPROCESSABLE_ENTITY));
    assert_eq!(fx.ledger(week).await, (-1_000, -1_000, 1));
    let listed = fx.pending().await;
    assert_eq!(listed.handins.len(), 1);
    assert_eq!(listed.handins[0].received_cents, None);
}

#[tokio::test]
async fn rejecting_changes_no_balance_and_needs_a_reason() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let id = fx.declare(1_000).await.expect("declare").id;

    assert_eq!(fx.reject(fx.ops(), id, "  ").await.err(), Some(StatusCode::BAD_REQUEST));
    fx.reject(fx.ops(), id, "nothing received").await.expect("reject");

    assert_eq!(fx.ledger(week).await, (-1_000, -1_000, 1));
    assert!(fx.pending().await.handins.is_empty());
    assert!(fx.declare(1_000).await.is_ok());
}

#[tokio::test]
async fn another_tenant_sees_nothing_and_decides_nothing() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let id = fx.declare(1_000).await.expect("declare").id;
    let outsider = || fx.caller(Uuid::new_v4(), Uuid::new_v4(), &["payments:reconcile"]);

    assert_eq!(fx.confirm(outsider(), id, None).await.err(), Some(StatusCode::NOT_FOUND));
    assert_eq!(fx.reject(outsider(), id, "no").await.err(), Some(StatusCode::NOT_FOUND));
    assert_eq!(fx.record(outsider(), 100, None).await.err(), Some(StatusCode::NOT_FOUND));
    let listed = list(State(fx.repo.clone()), outsider(), Query(ListQuery { status: None }))
        .await
        .expect("list")
        .0;

    assert!(listed.handins.is_empty() && listed.holding.is_empty());
    assert_eq!(fx.ledger(week).await, (-1_000, -1_000, 1));
}

#[tokio::test]
async fn every_ops_route_needs_payments_reconcile() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let id = fx.declare(1_000).await.expect("declare").id;
    let reader = || fx.caller(fx.tenant, fx.courier.user_id, &["payments:read"]);
    let forbidden = Some(StatusCode::FORBIDDEN);

    assert_eq!(fx.confirm(reader(), id, None).await.err(), forbidden);
    assert_eq!(fx.reject(reader(), id, "no").await.err(), forbidden);
    assert_eq!(fx.record(reader(), 100, None).await.err(), forbidden);
    let listed = list(State(fx.repo.clone()), reader(), Query(ListQuery { status: None })).await;
    assert_eq!(listed.err(), forbidden);
    assert_eq!(fx.ledger(week).await, (-1_000, -1_000, 1));
}

#[tokio::test]
async fn a_repeated_record_with_one_idempotency_id_credits_once() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let key = Some(Uuid::new_v4());

    let (a, b) = tokio::join!(fx.record(fx.ops(), 400, key), fx.record(fx.ops(), 400, key));

    assert_eq!(a.expect("first").cash_still_held_cents, 600);
    assert_eq!(b.expect("second").cash_still_held_cents, 600);
    assert_eq!(fx.ledger(week).await, (-600, -600, 2));
    assert_eq!(fx.record(fx.ops(), 500, key).await.err(), Some(StatusCode::CONFLICT));
}

#[tokio::test]
async fn recording_is_refused_while_a_declaration_is_undecided() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    fx.declare(400).await.expect("declare");

    assert_eq!(fx.record(fx.ops(), 400, None).await.err(), Some(StatusCode::CONFLICT));
    assert_eq!(fx.ledger(week).await, (-1_000, -1_000, 1));
}

#[tokio::test]
async fn concurrent_confirms_credit_once() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let id = fx.declare(400).await.expect("declare").id;

    let results = tokio::join!(
        fx.confirm(fx.ops(), id, None),
        fx.confirm(fx.ops(), id, None),
        fx.confirm(fx.ops(), id, None),
        fx.confirm(fx.ops(), id, None),
    );

    let ok = [results.0, results.1, results.2, results.3].iter().filter(|r| r.is_ok()).count();
    assert_eq!(ok, 1);
    assert_eq!(fx.ledger(week).await, (-600, -600, 2));
}

/// A delivery that read the ledger before the confirm and writes after it must
/// not put the old balance back.
#[tokio::test]
async fn a_stale_collection_write_keeps_the_confirmed_cash_in_the_balance() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let mut stale = fx
        .ledgers
        .find_open(fx.tenant, fx.courier.id, "2026-W50")
        .await
        .expect("read")
        .expect("ledger");

    fx.record(fx.ops(), 1_000, None).await.expect("record");
    let job = Uuid::new_v4();
    stale.credit_trip(50, 0, job);
    stale.credit_tip(10, job);
    stale.record_cod_collected(200, job);
    fx.ledgers.save(&stale).await.expect("save");

    assert_eq!(fx.ledger(week).await, (-140, -140, 5));
}

/// Payout works from the same read: it must lose to a confirm it did not see.
#[tokio::test]
async fn a_payout_computed_before_a_confirm_is_refused() {
    let Some(fx) = fixture().await else { return };
    let week = fx.collect("2026-W50", 1_000).await;
    let mut stale = fx
        .ledgers
        .find_open(fx.tenant, fx.courier.id, "2026-W50")
        .await
        .expect("read")
        .expect("ledger");

    fx.record(fx.ops(), 1_000, None).await.expect("record");
    stale.record_payout(1, None);

    assert!(fx.ledgers.save(&stale).await.is_err());
    assert_eq!(fx.ledger(week).await, (0, 0, 2));
}

#[tokio::test]
async fn cash_held_is_summed_over_weeks_and_stops_a_stale_payout() {
    let Some(f) = fixture().await else { return };
    f.collect("2026-W01", 700).await;
    let mut paying = CourierLedger::open(f.tenant, f.courier.id, "2026-W02".into());
    paying.credit_trip(5_000, 1, Uuid::new_v4());
    f.ledgers.save(&paying).await.expect("earning");
    f.collect("2026-W03", 300).await;

    let held = f.ledgers.cash_held_by_courier(f.tenant).await.expect("held");
    assert_eq!(held.get(&f.courier.id), Some(&1_000));

    // The ledger as a run read it, before it learnt of the cash.
    paying.record_payout(5_000, None);
    assert_eq!(f.ledgers.save_payout(&paying).await.expect("save"), Some(1_000));
    assert_eq!(f.ledger(paying.id).await, (5_000, 5_000, 1));

    f.repo.record(f.tenant, f.courier.id, 1_000, None, None, f.ops).await.expect("hand-in");
    assert_eq!(f.ledgers.save_payout(&paying).await.expect("save"), None);
    assert_eq!(f.ledger(paying.id).await, (0, 0, 2));
}
