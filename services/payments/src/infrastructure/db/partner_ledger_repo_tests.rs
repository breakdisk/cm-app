//! Against a real Postgres with the payments migrations applied. Skipped
//! locally when DATABASE_URL is unset; fatal in CI.

use chrono::{DateTime, Duration, TimeZone, Utc};

use super::*;
use crate::domain::entities::partner_ledger::{FeeKind, Unsettled};
use crate::infrastructure::messaging::test_support::pool;

struct Store {
    repo:    PartnerLedgerRepo,
    pool:    PgPool,
    tenant:  Uuid,
    carrier: Uuid,
}

async fn store() -> Option<Store> {
    let pool = pool().await?;
    Some(Store {
        repo: PartnerLedgerRepo::new(pool.clone()),
        pool,
        tenant: Uuid::new_v4(),
        carrier: Uuid::new_v4(),
    })
}

fn at(day: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, day, 12, 0, 0).single().expect("date")
}

impl Store {
    fn fee(&self, shipment: Uuid, amount: i64, currency: &str, day: u32) -> Fee {
        Fee {
            kind: FeeKind::Delivery,
            tenant_id: self.tenant,
            carrier_id: self.carrier,
            job_id: Uuid::new_v4(),
            shipment_id: shipment,
            awb: "AWB".into(),
            attempt_no: 1,
            amount_cents: amount,
            currency: currency.into(),
            occurred_at: at(day),
        }
    }

    async fn earn(&self, amount: i64, currency: &str, day: u32) {
        let fee = self.fee(Uuid::new_v4(), amount, currency, day);
        assert!(self.repo.post_fee(&fee, Uuid::new_v4()).await.expect("fee"));
    }

    fn adjustment(&self, amount: i64, key: &str) -> NewAdjustment {
        NewAdjustment {
            tenant_id: self.tenant,
            carrier_id: self.carrier,
            amount_cents: amount,
            currency: "PHP".into(),
            reason: "correction".into(),
            idempotency_key: key.into(),
            shipment_id: None,
            actor_id: Uuid::new_v4(),
        }
    }

    fn draft(&self, currency: &str, end_day: u32) -> NewSettlement {
        NewSettlement {
            tenant_id: self.tenant,
            carrier_id: self.carrier,
            currency: currency.into(),
            period_start: at(1),
            period_end: at(end_day),
            actor_id: Uuid::new_v4(),
        }
    }

    async fn settle(&self, end_day: u32) -> Settlement {
        self.repo.create_draft(&self.draft("PHP", end_day)).await.expect("draft").0
    }

    async fn balance(&self, currency: &str) -> i64 {
        self.repo
            .balances(self.tenant, self.carrier)
            .await
            .expect("balances")
            .into_iter()
            .find(|b| b.currency == currency)
            .map_or(0, |b| b.balance_cents)
    }

    async fn payouts(&self) -> Vec<i64> {
        sqlx::query_scalar(
            "SELECT amount_cents FROM payments.partner_ledger_entries \
             WHERE tenant_id = $1 AND entry_type = 'payout'",
        )
        .bind(self.tenant)
        .fetch_all(&self.pool)
        .await
        .expect("payouts")
    }
}

fn page() -> Pagination {
    Pagination { page: 1, per_page: 50 }
}

#[tokio::test]
async fn a_fee_is_written_once_however_often_it_arrives() {
    let Some(s) = store().await else { return };
    let fee = s.fee(Uuid::new_v4(), 2500, "PHP", 2);
    let (a, b, c) = tokio::join!(
        s.repo.post_fee(&fee, Uuid::new_v4()),
        s.repo.post_fee(&fee, Uuid::new_v4()),
        s.repo.post_fee(&fee, Uuid::new_v4()),
    );
    let written = [a, b, c].into_iter().filter(|r| *r.as_ref().expect("ok")).count();
    assert_eq!(written, 1);
    assert_eq!(s.balance("PHP").await, 2500);
}

#[tokio::test]
async fn one_tenants_key_never_blocks_another() {
    let Some(a) = store().await else { return };
    let Some(b) = store().await else { return };
    let shipment = Uuid::new_v4();
    for s in [&a, &b] {
        assert!(s.repo.post_fee(&s.fee(shipment, 100, "PHP", 2), Uuid::new_v4()).await.expect("fee"));
        assert!(s.repo.adjust(&s.adjustment(5, "same-key")).await.expect("adj").1);
    }
    assert_eq!((a.balance("PHP").await, b.balance("PHP").await), (105, 105));
}

#[tokio::test]
async fn entries_cannot_be_changed_or_removed() {
    let Some(s) = store().await else { return };
    s.earn(100, "PHP", 2).await;
    for sql in [
        "UPDATE payments.partner_ledger_entries SET amount_cents = 1 WHERE tenant_id = $1",
        "DELETE FROM payments.partner_ledger_entries WHERE tenant_id = $1",
    ] {
        let err = sqlx::query(sql).bind(s.tenant).execute(&s.pool).await.expect_err(sql);
        assert!(err.to_string().contains("append-only"), "{err}");
    }
    // Checked in the catalog: a real TRUNCATE locks out the tests beside this one.
    // Bit 32 of tgtype is TRUNCATE.
    let guards: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_trigger \
         WHERE tgrelid = 'payments.partner_ledger_entries'::regclass AND tgtype & 32 <> 0",
    )
    .fetch_one(&s.pool)
    .await
    .expect("triggers");
    assert_eq!(guards, 1);
}

#[tokio::test]
async fn an_adjustment_repeats_safely_and_a_reused_key_is_refused() {
    let Some(s) = store().await else { return };
    let new = s.adjustment(-300, "k1");
    let (first, second) = tokio::join!(s.repo.adjust(&new), s.repo.adjust(&new));
    let (first, second) = (first.expect("first"), second.expect("second"));
    assert_eq!(first.0.id, second.0.id);
    assert_ne!(first.1, second.1, "exactly one call writes");
    assert_eq!(s.balance("PHP").await, -300);

    let err = s.repo.adjust(&s.adjustment(-301, "k1")).await.expect_err("different amount");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
}

#[tokio::test]
async fn balances_and_settlements_keep_currencies_apart() {
    let Some(s) = store().await else { return };
    s.earn(100, "PHP", 2).await;
    s.earn(40, "AED", 2).await;
    assert_eq!((s.balance("PHP").await, s.balance("AED").await), (100, 40));
    let draft = s.settle(10).await;
    assert_eq!((draft.total_cents, draft.entry_count), (100, 1));
}

#[tokio::test]
async fn a_draft_takes_the_unsettled_entries_up_to_the_period_end() {
    let Some(s) = store().await else { return };
    s.earn(100, "PHP", 2).await;
    s.earn(200, "PHP", 9).await;
    s.earn(400, "PHP", 15).await;
    let first = s.settle(10).await;
    assert_eq!((first.total_cents, first.entry_count), (300, 2));
    s.repo.approve(s.tenant, first.id, Uuid::new_v4()).await.expect("approve");

    // Arrives late, dated inside the approved period.
    s.earn(800, "PHP", 3).await;
    let second = s.settle(20).await;
    assert_eq!((second.total_cents, second.entry_count), (1200, 2));

    let (all, _) = s.repo.settlements(s.tenant, Some(s.carrier), None, &page()).await.expect("list");
    assert_eq!(all.iter().find(|x| x.id == first.id).map(|x| x.total_cents), Some(300));
    let (entries, total) = s.repo.entries(s.tenant, s.carrier, &page()).await.expect("entries");
    assert_eq!(total, 4);
    assert_eq!(entries.iter().filter(|e| e.settlement_id == Some(first.id)).count(), 2);
}

#[tokio::test]
async fn an_approved_settlement_cannot_change() {
    let Some(s) = store().await else { return };
    s.earn(100, "PHP", 2).await;
    let draft = s.settle(10).await;
    s.repo.approve(s.tenant, draft.id, Uuid::new_v4()).await.expect("approve");
    for sql in [
        "UPDATE payments.partner_settlements SET total_cents = 1 WHERE id = $1",
        "UPDATE payments.partner_settlements SET status = 'draft' WHERE id = $1",
        "DELETE FROM payments.partner_settlement_entries WHERE settlement_id = $1",
        "DELETE FROM payments.partner_settlements WHERE id = $1",
    ] {
        sqlx::query(sql).bind(draft.id).execute(&s.pool).await.expect_err(sql);
    }
}

/// A draft holding one adjustment, with who drafted it and who adjusted it.
async fn adjusted_draft(s: &Store) -> (Settlement, Uuid, Uuid) {
    let adjustment = s.adjustment(500, &Uuid::new_v4().to_string());
    let adjuster = adjustment.actor_id;
    s.repo.adjust(&adjustment).await.expect("adj");
    // Adjustments are dated now.
    let new = NewSettlement { period_end: Utc::now() + Duration::seconds(1), ..s.draft("PHP", 10) };
    let draft = s.repo.create_draft(&new).await.expect("draft").0;
    (draft, new.actor_id, adjuster)
}

const APPROVE_SQL: &str = "UPDATE payments.partner_settlements \
    SET status = 'approved', approved_by = $2, approved_at = NOW() WHERE id = $1";

#[tokio::test]
async fn the_database_refuses_an_approval_by_the_drafter_or_an_adjuster() {
    let Some(s) = store().await else { return };
    let (draft, drafter, adjuster) = adjusted_draft(&s).await;
    for who in [drafter, adjuster] {
        let err = sqlx::query(APPROVE_SQL).bind(draft.id).bind(who).execute(&s.pool).await.expect_err("same person");
        assert!(err.to_string().contains("someone else"), "{err}");
    }
    // Renaming the drafter first would sidestep the rule.
    sqlx::query("UPDATE payments.partner_settlements SET created_by = $2 WHERE id = $1")
        .bind(draft.id)
        .bind(Uuid::new_v4())
        .execute(&s.pool)
        .await
        .expect_err("created_by is fixed");
    sqlx::query(APPROVE_SQL).bind(draft.id).bind(Uuid::new_v4()).execute(&s.pool).await.expect("third person");
}

#[tokio::test]
async fn a_refused_approval_changes_nothing_and_a_third_person_approves() {
    let Some(s) = store().await else { return };
    let (draft, drafter, adjuster) = adjusted_draft(&s).await;
    for who in [drafter, adjuster] {
        assert!(s.repo.approve(s.tenant, draft.id, who).await.expect("refused").is_none());
    }
    let found = s.repo.settlement(s.tenant, draft.id, None).await.expect("found");
    assert_eq!((found.status.as_str(), found.approved_by, found.approved_at), ("draft", None, None));

    // Racing the drafter: whoever locks first, the third person is the approver.
    let third = Uuid::new_v4();
    let (a, b) = tokio::join!(
        s.repo.approve(s.tenant, draft.id, drafter),
        s.repo.approve(s.tenant, draft.id, third)
    );
    assert_eq!(b.expect("third").expect("approves").approved_by, Some(third));
    assert!(a.expect("drafter").is_none_or(|x| x.approved_by == Some(third)));
    s.repo.pay(s.tenant, draft.id, drafter, "BANK-S").await.expect("the drafter records the payment");
}

#[tokio::test]
async fn an_adjustment_elsewhere_does_not_block_an_approver() {
    let Some(s) = store().await else { return };
    let approver = Uuid::new_v4();
    let mine = |a: NewAdjustment| NewAdjustment { actor_id: approver, ..a };
    let now = || Utc::now() + Duration::seconds(1);

    // An earlier settlement of this store, another store, and another tenant.
    s.repo.adjust(&mine(s.adjustment(5, "old"))).await.expect("adj");
    s.repo.create_draft(&NewSettlement { period_end: now(), ..s.draft("PHP", 10) }).await.expect("old draft");
    let other = Store { repo: s.repo.clone(), pool: s.pool.clone(), tenant: s.tenant, carrier: Uuid::new_v4() };
    other.repo.adjust(&mine(other.adjustment(5, "other"))).await.expect("adj");
    let Some(elsewhere) = store().await else { return };
    let theirs = NewAdjustment { carrier_id: s.carrier, ..elsewhere.adjustment(5, "theirs") };
    elsewhere.repo.adjust(&mine(theirs)).await.expect("adj");

    s.earn(100, "PHP", 2).await;
    let draft = s.settle(10).await;
    let approved = s.repo.approve(s.tenant, draft.id, approver).await.expect("approve").expect("allowed");
    assert_eq!(approved.approved_by, Some(approver));
}

#[tokio::test]
async fn two_drafts_at_once_give_one_settlement() {
    let Some(s) = store().await else { return };
    s.earn(100, "PHP", 2).await;
    let new = s.draft("PHP", 10);
    let (a, b) = tokio::join!(s.repo.create_draft(&new), s.repo.create_draft(&new));
    let (a, b) = (a.expect("a"), b.expect("b"));
    assert_eq!(a.0.id, b.0.id);
    assert_ne!(a.1, b.1);
    assert_eq!(b.0.total_cents, 100);

    let other = NewSettlement { period_start: at(2), ..new };
    let err = s.repo.create_draft(&other).await.expect_err("same end, other start");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
}

#[tokio::test]
async fn overlapping_drafts_never_share_an_entry() {
    let Some(s) = store().await else { return };
    for day in 2..8 {
        s.earn(10, "PHP", day).await;
    }
    let (early, late) = (s.draft("PHP", 8), s.draft("PHP", 9));
    let (a, b) = tokio::join!(s.repo.create_draft(&early), s.repo.create_draft(&late));
    let total: i64 = [a, b].into_iter().filter_map(Result::ok).map(|(d, _)| d.total_cents).sum();
    assert_eq!(total, 60);
}

#[tokio::test]
async fn an_empty_draft_is_refused_and_cancelling_frees_the_entries() {
    let Some(s) = store().await else { return };
    let err = s.repo.create_draft(&s.draft("PHP", 10)).await.expect_err("nothing");
    assert!(matches!(err, AppError::BusinessRule(_)), "{err:?}");

    s.earn(100, "PHP", 2).await;
    let draft = s.settle(10).await;
    let cancelled = s.repo.cancel(s.tenant, draft.id, Uuid::new_v4()).await.expect("cancel");
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(s.repo.cancel(s.tenant, draft.id, Uuid::new_v4()).await.expect("again").status, "cancelled");
    let err = s.repo.approve(s.tenant, draft.id, Uuid::new_v4()).await.expect_err("cancelled");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");

    let again = s.settle(10).await;
    assert_ne!(again.id, draft.id);
    assert_eq!(again.total_cents, 100);
}

#[tokio::test]
async fn zero_or_negative_is_never_approved_or_paid() {
    let Some(s) = store().await else { return };
    s.earn(100, "PHP", 2).await;
    s.repo.adjust(&s.adjustment(-100, "a")).await.expect("adj");
    // Adjustments are dated now.
    let end = Utc::now() + Duration::seconds(1);
    let draft = s.repo.create_draft(&NewSettlement { period_end: end, ..s.draft("PHP", 10) }).await.expect("draft").0;
    assert_eq!((draft.total_cents, draft.entry_count), (0, 2));
    let err = s.repo.approve(s.tenant, draft.id, Uuid::new_v4()).await.expect_err("zero");
    assert!(matches!(err, AppError::BusinessRule(_)), "{err:?}");
    let err = s.repo.pay(s.tenant, draft.id, Uuid::new_v4(), "R").await.expect_err("draft");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
    assert!(s.payouts().await.is_empty());
}

#[tokio::test]
async fn approval_and_payment_happen_once() {
    let Some(s) = store().await else { return };
    s.earn(700, "PHP", 2).await;
    let id = s.settle(10).await.id;

    let (x, y) = (Uuid::new_v4(), Uuid::new_v4());
    let (a, b) = tokio::join!(s.repo.approve(s.tenant, id, x), s.repo.approve(s.tenant, id, y));
    let (a, b) = (a.expect("a").expect("a approves"), b.expect("b").expect("b approves"));
    assert_eq!(a.approved_by, b.approved_by);
    assert!(a.approved_at.is_some());

    let (a, b) = tokio::join!(s.repo.pay(s.tenant, id, x, "BANK-1"), s.repo.pay(s.tenant, id, y, "BANK-1"));
    let (a, b) = (a.expect("a"), b.expect("b"));
    assert_eq!((a.paid_by, a.status.as_str()), (b.paid_by, "paid"));
    assert_eq!(s.payouts().await, vec![-700]);
    assert_eq!(s.balance("PHP").await, 0);

    let err = s.repo.pay(s.tenant, id, x, "BANK-2").await.expect_err("other reference");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
    // A payout is never swept into a later settlement.
    let err = s.repo.create_draft(&s.draft("PHP", 20)).await.expect_err("nothing left");
    assert!(matches!(err, AppError::BusinessRule(_)), "{err:?}");
}

#[tokio::test]
async fn a_bank_reference_is_used_once_per_tenant() {
    let Some(s) = store().await else { return };
    s.earn(100, "PHP", 2).await;
    let first = s.settle(5).await.id;
    s.earn(100, "PHP", 6).await;
    let second = s.settle(10).await.id;
    for id in [first, second] {
        s.repo.approve(s.tenant, id, Uuid::new_v4()).await.expect("approve");
    }
    s.repo.pay(s.tenant, first, Uuid::new_v4(), "REF").await.expect("pay");
    let err = s.repo.pay(s.tenant, second, Uuid::new_v4(), "REF").await.expect_err("reused");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
    assert_eq!(s.payouts().await, vec![-100]);

    // Another tenant may use the same text.
    let Some(o) = store().await else { return };
    o.earn(50, "PHP", 2).await;
    let id = o.settle(10).await.id;
    o.repo.approve(o.tenant, id, Uuid::new_v4()).await.expect("approve");
    o.repo.pay(o.tenant, id, Uuid::new_v4(), "REF").await.expect("pay");
}

#[tokio::test]
async fn another_tenant_or_store_reaches_nothing() {
    let Some(s) = store().await else { return };
    s.earn(100, "PHP", 2).await;
    let id = s.settle(10).await.id;
    let stranger = Uuid::new_v4();
    for err in [
        s.repo.approve(stranger, id, stranger).await.expect_err("approve"),
        s.repo.pay(stranger, id, stranger, "R").await.expect_err("pay"),
        s.repo.cancel(stranger, id, stranger).await.expect_err("cancel"),
    ] {
        assert!(matches!(err, AppError::NotFound { .. }), "{err:?}");
    }
    for (tenant, carrier) in [(stranger, s.carrier), (s.tenant, stranger)] {
        assert_eq!(s.repo.entries(tenant, carrier, &page()).await.expect("e").1, 0);
        assert!(s.repo.balances(tenant, carrier).await.expect("b").is_empty());
        assert_eq!(s.repo.settlements(tenant, Some(carrier), None, &page()).await.expect("s").1, 0);
    }
}

/// The whole life of a store job touches the partner tables and nothing else:
/// no wallet, COD, invoice or driver ledger row.
#[tokio::test]
async fn a_store_job_writes_to_no_other_money_table() {
    let Some(s) = store().await else { return };
    s.earn(100, "PHP", 2).await;
    s.repo.adjust(&s.adjustment(5, "a")).await.expect("adj");
    let id = s.settle(10).await.id;
    s.repo.approve(s.tenant, id, Uuid::new_v4()).await.expect("approve");
    s.repo.pay(s.tenant, id, Uuid::new_v4(), "R").await.expect("pay");

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.columns \
         WHERE table_schema = 'payments' AND column_name = 'tenant_id' \
           AND table_name NOT LIKE 'partner\\_ledger%' AND table_name NOT LIKE 'partner\\_settlement%' \
         LIMIT 100",
    )
    .fetch_all(&s.pool)
    .await
    .expect("tables");
    for expected in ["wallets", "driver_ledgers", "cod_collections", "invoices"] {
        assert!(tables.iter().any(|t| t == expected), "{expected} not checked: {tables:?}");
    }
    for table in tables {
        let n: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM payments.{table} WHERE tenant_id = $1"))
            .bind(s.tenant)
            .fetch_one(&s.pool)
            .await
            .expect("count");
        assert_eq!(n, 0, "payments.{table}");
    }
}

#[tokio::test]
async fn unsettled_totals_are_what_a_draft_would_still_take() {
    let Some(s) = store().await else { return };
    let other = Store { repo: s.repo.clone(), pool: s.pool.clone(), tenant: s.tenant, carrier: Uuid::new_v4() };
    let rows = || async { s.repo.unsettled(s.tenant, &page()).await.expect("unsettled") };
    let flat = |rows: Vec<Unsettled>| -> Vec<(Uuid, String, i64, i64, DateTime<Utc>)> {
        rows.into_iter()
            .map(|r| (r.carrier_id, r.currency, r.entry_count, r.total_cents, r.oldest_entry_at))
            .collect()
    };
    let php = || "PHP".to_owned();

    assert_eq!(rows().await.1, 0);
    s.earn(100, "PHP", 3).await;
    s.earn(200, "PHP", 9).await;
    s.earn(40, "AED", 5).await;
    other.earn(7, "PHP", 2).await;
    let (all, total) = rows().await;
    assert_eq!(total, 3);
    assert_eq!(
        flat(all),
        vec![
            (other.carrier, php(), 1, 7, at(2)),
            (s.carrier, php(), 2, 300, at(3)),
            (s.carrier, "AED".to_owned(), 1, 40, at(5)),
        ],
        "oldest first"
    );
    let (second, total) = s.repo.unsettled(s.tenant, &Pagination { page: 2, per_page: 2 }).await.expect("page");
    assert_eq!((total, second.len(), second[0].currency.as_str()), (3, 1, "AED"));

    // A draft takes what is before its end; the rest stays listed.
    let draft = s.settle(8).await;
    assert_eq!(flat(rows().await.0)[2], (s.carrier, php(), 1, 200, at(9)));

    s.repo.cancel(s.tenant, draft.id, Uuid::new_v4()).await.expect("cancel");
    assert_eq!(flat(rows().await.0)[1], (s.carrier, php(), 2, 300, at(3)), "cancelling frees them");

    // Paid: neither the settled entries nor the payout come back.
    let draft = s.settle(10).await;
    s.repo.approve(s.tenant, draft.id, Uuid::new_v4()).await.expect("approve");
    s.repo.pay(s.tenant, draft.id, Uuid::new_v4(), "BANK-U").await.expect("pay");
    assert_eq!(s.payouts().await, vec![-300]);
    let (left, total) = rows().await;
    assert_eq!(total, 2);
    assert!(left.iter().all(|r| !(r.carrier_id == s.carrier && r.currency == "PHP")));

    assert_eq!(s.repo.unsettled(Uuid::new_v4(), &page()).await.expect("elsewhere").1, 0);
}
