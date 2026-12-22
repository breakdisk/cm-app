use async_trait::async_trait;
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::collections::HashMap;
use uuid::Uuid;

use super::cash_handin_repo::held_by_courier;

use crate::domain::entities::{
    CourierEntryKind, CourierLedger, CourierLedgerEntry, CourierLedgerStatus,
};

/// Courier earnings persistence.
///
/// Mirrors OmniDeliv's vendor ledger repository: the ledger row is
/// version-gated, entries insert with `DO NOTHING` so a replay cannot rewrite
/// history.
#[async_trait]
pub trait CourierLedgerRepository: Send + Sync {
    async fn find_open(&self, tenant_id: Uuid, courier_id: Uuid, period: &str)
        -> anyhow::Result<Option<CourierLedger>>;
    async fn save(&self, ledger: &CourierLedger) -> anyhow::Result<()>;

    /// Every open ledger of one tenant for a period, for the payout run.
    ///
    /// Returns them all rather than pre-filtering to positive balances: the
    /// decision about who gets paid belongs to the payout logic where it can be
    /// tested, not to a SQL predicate nobody reads.
    async fn find_all_open(&self, tenant_id: Uuid, period: &str)
        -> anyhow::Result<Vec<CourierLedger>>;

    /// Cash each courier of the tenant is holding, across every week. Couriers
    /// holding none are absent.
    async fn cash_held_by_courier(&self, tenant_id: Uuid)
        -> anyhow::Result<HashMap<Uuid, i64>>;

    /// Save a ledger carrying a new payout entry, unless the courier is holding
    /// cash by now; `Some(held)` means nothing was written.
    async fn save_payout(&self, ledger: &CourierLedger) -> anyhow::Result<Option<i64>> {
        let held = self.cash_held_by_courier(ledger.tenant_id).await?;
        if let Some(&cents) = held.get(&ledger.courier_id) {
            return Ok(Some(cents));
        }
        self.save(ledger).await?;
        Ok(None)
    }

    /// Has this courier already been credited for this job, in **any** period?
    ///
    /// Scanning one period's entries is not enough: `current_period()` is the
    /// ISO week, so a retry that crosses the Sunday→Monday boundary opens a
    /// fresh ledger, finds nothing, and pays twice.
    async fn entry_exists_for_job(
        &self,
        tenant_id: Uuid,
        courier_id: Uuid,
        external_ref: Uuid,
    ) -> anyhow::Result<bool>;

    /// As above, but for one entry kind. The attempt fee needs this because
    /// `entry_exists_for_job` answers "any kind", and the unique index that
    /// backstops the credit is per `(kind, external_ref)`.
    async fn entry_exists_for_job_kind(
        &self,
        tenant_id: Uuid,
        courier_id: Uuid,
        kind: CourierEntryKind,
        external_ref: Uuid,
    ) -> anyhow::Result<bool>;
}

pub struct PgCourierLedgerRepository { pool: PgPool }

impl PgCourierLedgerRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

fn entry_kind(s: &str) -> anyhow::Result<CourierEntryKind> {
    Ok(match s {
        "trip_earning" => CourierEntryKind::TripEarning,
        "tip"          => CourierEntryKind::Tip,
        "adjustment"   => CourierEntryKind::Adjustment,
        "payout"       => CourierEntryKind::Payout,
        "cod_collected" => CourierEntryKind::CodCollected,
        "cod_remitted"  => CourierEntryKind::CodRemitted,
        "attempt_fee"   => CourierEntryKind::AttemptFee,
        other => anyhow::bail!("unknown courier ledger entry kind in database: {other}"),
    })
}

fn ledger_status(s: &str) -> anyhow::Result<CourierLedgerStatus> {
    Ok(match s {
        "open"    => CourierLedgerStatus::Open,
        "closed"  => CourierLedgerStatus::Closed,
        "settled" => CourierLedgerStatus::Settled,
        other => anyhow::bail!("unknown courier ledger status in database: {other}"),
    })
}

/// The ledger row, version-gated, plus its entries. The caller commits.
async fn write_ledger(
    tx: &mut Transaction<'_, Postgres>,
    l: &CourierLedger,
) -> anyhow::Result<()> {
    let result = sqlx::query(
        r#"
        INSERT INTO field_ops.courier_ledgers (
            id, tenant_id, courier_id, period, status, balance_cents, version,
            created_at, updated_at
        ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
        ON CONFLICT (id) DO UPDATE SET
            status        = EXCLUDED.status,
            balance_cents = EXCLUDED.balance_cents,
            version       = EXCLUDED.version,
            updated_at    = EXCLUDED.updated_at
        WHERE field_ops.courier_ledgers.version < EXCLUDED.version
        "#,
    )
    .bind(l.id).bind(l.tenant_id).bind(l.courier_id).bind(&l.period)
    .bind(l.status.as_str()).bind(l.balance_cents).bind(l.version)
    .bind(l.created_at).bind(l.updated_at)
    .execute(&mut **tx)
    .await?;

    if result.rows_affected() == 0 {
        anyhow::bail!("courier ledger {} was modified concurrently", l.id);
    }

    for e in &l.entries {
        sqlx::query(
            r#"
            INSERT INTO field_ops.courier_ledger_entries (
                id, ledger_id, tenant_id, courier_id,
                kind, amount_cents, external_ref, reference, created_at
            ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
            ON CONFLICT (id) DO NOTHING
            "#,
        )
        // Denormalised from the ledger, not carried on the entry: they exist
        // so `uq_courier_ledger_entry_job` can span periods, and the ledger
        // is the only thing that knows them. Bind order matters — sqlx binds
        // positionally and would not warn if `kind` and a uuid transposed.
        .bind(e.id).bind(e.ledger_id).bind(l.tenant_id).bind(l.courier_id)
        .bind(e.kind.as_str()).bind(e.amount_cents)
        .bind(e.external_ref).bind(&e.reference).bind(e.created_at)
        .execute(&mut **tx)
        .await?;
    }

    // The log is the truth. A writer holding an older read can still pass the
    // version gate by appending several entries, and its `balance_cents`
    // would drop a hand-in confirmed in between.
    sqlx::query(
        "UPDATE field_ops.courier_ledgers
            SET balance_cents = (SELECT COALESCE(SUM(amount_cents), 0)::BIGINT
                                   FROM field_ops.courier_ledger_entries
                                  WHERE ledger_id = $1)
          WHERE id = $1",
    )
    .bind(l.id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[async_trait]
impl CourierLedgerRepository for PgCourierLedgerRepository {
    async fn find_open(
        &self,
        tenant_id: Uuid,
        courier_id: Uuid,
        period: &str,
    ) -> anyhow::Result<Option<CourierLedger>> {
        let Some(r) = sqlx::query(
            "SELECT * FROM field_ops.courier_ledgers
              WHERE tenant_id = $1 AND courier_id = $2 AND period = $3 AND status = 'open'",
        )
        .bind(tenant_id).bind(courier_id).bind(period)
        .fetch_optional(&self.pool).await?
        else {
            return Ok(None);
        };

        let id: Uuid = r.get("id");
        let entry_rows = sqlx::query(
            "SELECT * FROM field_ops.courier_ledger_entries WHERE ledger_id = $1 ORDER BY created_at, id",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;

        let mut entries = Vec::with_capacity(entry_rows.len());
        for er in &entry_rows {
            let kind: String = er.get("kind");
            entries.push(CourierLedgerEntry {
                id:           er.get("id"),
                ledger_id:    er.get("ledger_id"),
                kind:         entry_kind(&kind)?,
                amount_cents: er.get("amount_cents"),
                external_ref: er.get("external_ref"),
                reference:    er.get("reference"),
                created_at:   er.get("created_at"),
            });
        }

        let status: String = r.get("status");
        Ok(Some(CourierLedger {
            id,
            tenant_id:     r.get("tenant_id"),
            courier_id:    r.get("courier_id"),
            period:        r.get("period"),
            status:        ledger_status(&status)?,
            balance_cents: r.get("balance_cents"),
            version:       r.get("version"),
            entries,
            created_at:    r.get("created_at"),
            updated_at:    r.get("updated_at"),
        }))
    }

    async fn find_all_open(&self, tenant_id: Uuid, period: &str)
        -> anyhow::Result<Vec<CourierLedger>> {
        let ids: Vec<(Uuid,)> = sqlx::query_as(
            "SELECT courier_id FROM field_ops.courier_ledgers
              WHERE tenant_id = $1 AND period = $2 AND status = 'open'",
        )
        .bind(tenant_id)
        .bind(period)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(ids.len());
        for (courier_id,) in ids {
            if let Some(l) = self.find_open(tenant_id, courier_id, period).await? {
                out.push(l);
            }
        }
        Ok(out)
    }

    async fn save(&self, l: &CourierLedger) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        write_ledger(&mut tx, l).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn cash_held_by_courier(&self, tenant_id: Uuid)
        -> anyhow::Result<HashMap<Uuid, i64>> {
        held_by_courier(&self.pool, tenant_id, None).await
    }

    async fn save_payout(&self, l: &CourierLedger) -> anyhow::Result<Option<i64>> {
        let mut tx = self.pool.begin().await?;
        // Same lock order as the hand-in writes. A writer on an existing week
        // waits here or has already committed, so the read below sees it.
        sqlx::query(
            "SELECT id FROM field_ops.courier_ledgers
              WHERE tenant_id = $1 AND courier_id = $2
              ORDER BY period, id
                FOR UPDATE",
        )
        .bind(l.tenant_id)
        .bind(l.courier_id)
        .fetch_all(&mut *tx)
        .await?;

        let held = held_by_courier(&mut *tx, l.tenant_id, Some(l.courier_id)).await?;
        if let Some(&cents) = held.get(&l.courier_id) {
            return Ok(Some(cents));
        }
        write_ledger(&mut tx, l).await?;
        tx.commit().await?;
        Ok(None)
    }

    async fn entry_exists_for_job(
        &self,
        tenant_id: Uuid,
        courier_id: Uuid,
        external_ref: Uuid,
    ) -> anyhow::Result<bool> {
        // Deliberately not scoped to a period. That scoping is the bug this
        // exists to close: `current_period()` is the ISO week, so a retry that
        // crosses the Sunday→Monday boundary would otherwise look like a first
        // credit. `uq_courier_ledger_entry_job` (migration 0007) backstops it.
        let found: Option<(i32,)> = sqlx::query_as(
            "SELECT 1 FROM field_ops.courier_ledger_entries
              WHERE tenant_id = $1 AND courier_id = $2 AND external_ref = $3
              LIMIT 1",
        )
        .bind(tenant_id)
        .bind(courier_id)
        .bind(external_ref)
        .fetch_optional(&self.pool)
        .await?;
        Ok(found.is_some())
    }

    async fn entry_exists_for_job_kind(
        &self,
        tenant_id: Uuid,
        courier_id: Uuid,
        kind: CourierEntryKind,
        external_ref: Uuid,
    ) -> anyhow::Result<bool> {
        let found: Option<(i32,)> = sqlx::query_as(
            "SELECT 1 FROM field_ops.courier_ledger_entries
              WHERE tenant_id = $1 AND courier_id = $2 AND kind = $3 AND external_ref = $4
              LIMIT 1",
        )
        .bind(tenant_id)
        .bind(courier_id)
        .bind(kind.as_str())
        .bind(external_ref)
        .fetch_optional(&self.pool)
        .await?;
        Ok(found.is_some())
    }
}
