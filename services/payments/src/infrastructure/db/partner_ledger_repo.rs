//! SQL for the store ledger and its settlements. Every statement filters on the
//! tenant; tables are schema-qualified.

use logisticos_errors::{AppError, AppResult};
use logisticos_types::Pagination;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::domain::entities::partner_ledger::{
    Balance, Fee, LedgerEntry, NewAdjustment, NewSettlement, Settlement, Unsettled,
};

/// Columns of a `Settlement`.
const SETTLEMENT: &str = "id, carrier_id, currency, period_start, period_end, status, total_cents, \
    entry_count, created_by, created_at, approved_by, approved_at, paid_by, paid_at, bank_reference";

/// Columns of a `LedgerEntry`, from `ENTRY_JOINS`. A payout belongs to the
/// settlement it paid.
const ENTRY: &str = "e.id, e.carrier_id, e.entry_type, e.bucket, e.amount_cents, e.currency, \
    e.shipment_id, e.awb, e.attempt_no, e.reason, e.occurred_at, e.recorded_at, \
    COALESCE(l.settlement_id, p.id) AS settlement_id";
const ENTRY_JOINS: &str = "payments.partner_ledger_entries e \
    LEFT JOIN payments.partner_settlement_entries l ON l.entry_id = e.id \
    LEFT JOIN payments.partner_settlements p ON p.payout_entry_id = e.id AND p.tenant_id = e.tenant_id";

/// An entry `e` that still waits for a settlement. Cancelling a settlement
/// deletes its links, which frees its entries.
const UNSETTLED: &str = "e.bucket = 'earnings' AND e.entry_type <> 'payout' \
    AND NOT EXISTS (SELECT 1 FROM payments.partner_settlement_entries l WHERE l.entry_id = e.id)";

/// The settlement, locked until the transaction ends.
async fn lock_settlement(conn: &mut PgConnection, tenant: Uuid, id: Uuid) -> AppResult<Settlement> {
    sqlx::query_as::<_, Settlement>(&format!(
        "SELECT {SETTLEMENT} FROM payments.partner_settlements \
         WHERE tenant_id = $1 AND id = $2 FOR UPDATE"
    ))
    .bind(tenant)
    .bind(id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::NotFound { resource: "Settlement", id: id.to_string() })
}

#[derive(Clone)]
pub struct PartnerLedgerRepo {
    pool: PgPool,
}

impl PartnerLedgerRepo {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// `false` when this fee was already written.
    pub async fn post_fee(&self, fee: &Fee, source_event_id: Uuid) -> AppResult<bool> {
        let done = sqlx::query(
            "INSERT INTO payments.partner_ledger_entries \
             (tenant_id, carrier_id, entry_type, amount_cents, currency, shipment_id, awb, \
              attempt_no, idempotency_key, source_event_id, occurred_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(fee.tenant_id)
        .bind(fee.carrier_id)
        .bind(fee.kind.entry_type())
        .bind(fee.amount_cents)
        .bind(&fee.currency)
        .bind(fee.shipment_id)
        .bind(&fee.awb)
        .bind(fee.attempt_no)
        .bind(fee.idempotency_key())
        .bind(source_event_id)
        .bind(fee.occurred_at)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// The entry, and whether this call wrote it. A key reused for a different
    /// adjustment is a conflict.
    pub async fn adjust(&self, new: &NewAdjustment) -> AppResult<(LedgerEntry, bool)> {
        let key = format!("adj:{}", new.idempotency_key);
        let written = sqlx::query(
            "INSERT INTO payments.partner_ledger_entries \
             (tenant_id, carrier_id, entry_type, amount_cents, currency, shipment_id, \
              idempotency_key, reason, actor_id, occurred_at) \
             VALUES ($1, $2, 'adjustment', $3, $4, $5, $6, $7, $8, NOW()) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(new.tenant_id)
        .bind(new.carrier_id)
        .bind(new.amount_cents)
        .bind(&new.currency)
        .bind(new.shipment_id)
        .bind(&key)
        .bind(&new.reason)
        .bind(new.actor_id)
        .execute(&self.pool)
        .await?
        .rows_affected()
            == 1;

        let entry = sqlx::query_as::<_, LedgerEntry>(&format!(
            "SELECT {ENTRY} FROM {ENTRY_JOINS} WHERE e.tenant_id = $1 AND e.idempotency_key = $2"
        ))
        .bind(new.tenant_id)
        .bind(&key)
        .fetch_one(&self.pool)
        .await?;

        let same = entry.carrier_id == new.carrier_id
            && entry.amount_cents == new.amount_cents
            && entry.currency == new.currency
            && entry.shipment_id == new.shipment_id
            && entry.reason.as_deref() == Some(new.reason.as_str());
        if !same {
            return Err(AppError::Conflict(
                "idempotency_key was already used for a different adjustment".into(),
            ));
        }
        Ok((entry, written))
    }

    pub async fn entries(
        &self,
        tenant: Uuid,
        carrier: Uuid,
        page: &Pagination,
    ) -> AppResult<(Vec<LedgerEntry>, u64)> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM payments.partner_ledger_entries WHERE tenant_id = $1 AND carrier_id = $2",
        )
        .bind(tenant)
        .bind(carrier)
        .fetch_one(&self.pool)
        .await?;
        let rows = sqlx::query_as::<_, LedgerEntry>(&format!(
            "SELECT {ENTRY} FROM {ENTRY_JOINS} WHERE e.tenant_id = $1 AND e.carrier_id = $2 \
             ORDER BY e.occurred_at DESC, e.id LIMIT $3 OFFSET $4"
        ))
        .bind(tenant)
        .bind(carrier)
        .bind(page.limit())
        .bind(page.offset())
        .fetch_all(&self.pool)
        .await?;
        Ok((rows, total.unsigned_abs()))
    }

    /// One balance per currency; currencies are never added together.
    pub async fn balances(&self, tenant: Uuid, carrier: Uuid) -> AppResult<Vec<Balance>> {
        Ok(sqlx::query_as::<_, Balance>(
            "SELECT currency, SUM(amount_cents)::BIGINT AS balance_cents \
             FROM payments.partner_ledger_entries \
             WHERE tenant_id = $1 AND carrier_id = $2 AND bucket = 'earnings' \
             GROUP BY currency ORDER BY currency LIMIT 200",
        )
        .bind(tenant)
        .bind(carrier)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn settlements(
        &self,
        tenant: Uuid,
        carrier: Option<Uuid>,
        status: Option<&str>,
        page: &Pagination,
    ) -> AppResult<(Vec<Settlement>, u64)> {
        const FILTER: &str = "tenant_id = $1 AND ($2::uuid IS NULL OR carrier_id = $2) \
                              AND ($3::text IS NULL OR status = $3)";
        let total: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM payments.partner_settlements WHERE {FILTER}"
        ))
        .bind(tenant)
        .bind(carrier)
        .bind(status)
        .fetch_one(&self.pool)
        .await?;
        let rows = sqlx::query_as::<_, Settlement>(&format!(
            "SELECT {SETTLEMENT} FROM payments.partner_settlements WHERE {FILTER} \
             ORDER BY period_end DESC, created_at DESC, id LIMIT $4 OFFSET $5"
        ))
        .bind(tenant)
        .bind(carrier)
        .bind(status)
        .bind(page.limit())
        .bind(page.offset())
        .fetch_all(&self.pool)
        .await?;
        Ok((rows, total.unsigned_abs()))
    }

    /// One settlement of the tenant; `carrier` also limits it to that store.
    pub async fn settlement(&self, tenant: Uuid, id: Uuid, carrier: Option<Uuid>) -> AppResult<Settlement> {
        sqlx::query_as::<_, Settlement>(&format!(
            "SELECT {SETTLEMENT} FROM payments.partner_settlements \
             WHERE tenant_id = $1 AND id = $2 AND ($3::uuid IS NULL OR carrier_id = $3)"
        ))
        .bind(tenant)
        .bind(id)
        .bind(carrier)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::NotFound { resource: "Settlement", id: id.to_string() })
    }

    /// The entries a settlement pays, oldest first. The caller checks the
    /// settlement is one it may see.
    pub async fn settlement_entries(
        &self,
        tenant: Uuid,
        id: Uuid,
        page: &Pagination,
    ) -> AppResult<(Vec<LedgerEntry>, u64)> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM payments.partner_settlement_entries \
             WHERE tenant_id = $1 AND settlement_id = $2",
        )
        .bind(tenant)
        .bind(id)
        .fetch_one(&self.pool)
        .await?;
        let rows = sqlx::query_as::<_, LedgerEntry>(&format!(
            "SELECT {ENTRY} FROM {ENTRY_JOINS} WHERE e.tenant_id = $1 AND l.settlement_id = $2 \
             ORDER BY e.occurred_at, e.id LIMIT $3 OFFSET $4"
        ))
        .bind(tenant)
        .bind(id)
        .bind(page.limit())
        .bind(page.offset())
        .fetch_all(&self.pool)
        .await?;
        Ok((rows, total.unsigned_abs()))
    }

    /// One row per store and currency still waiting, longest waiting first.
    pub async fn unsettled(&self, tenant: Uuid, page: &Pagination) -> AppResult<(Vec<Unsettled>, u64)> {
        let total: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM (SELECT 1 FROM payments.partner_ledger_entries e \
             WHERE e.tenant_id = $1 AND {UNSETTLED} GROUP BY e.carrier_id, e.currency) g"
        ))
        .bind(tenant)
        .fetch_one(&self.pool)
        .await?;
        let rows = sqlx::query_as::<_, Unsettled>(&format!(
            "SELECT e.carrier_id, e.currency, COUNT(*) AS entry_count, \
                    SUM(e.amount_cents)::BIGINT AS total_cents, MIN(e.occurred_at) AS oldest_entry_at \
             FROM payments.partner_ledger_entries e \
             WHERE e.tenant_id = $1 AND {UNSETTLED} \
             GROUP BY e.carrier_id, e.currency \
             ORDER BY oldest_entry_at, e.carrier_id, e.currency LIMIT $2 OFFSET $3"
        ))
        .bind(tenant)
        .bind(page.limit())
        .bind(page.offset())
        .fetch_all(&self.pool)
        .await?;
        Ok((rows, total.unsigned_abs()))
    }

    /// A draft over every unsettled entry of the store before `period_end`.
    /// Asking again for the same period returns the same settlement (`false`).
    pub async fn create_draft(&self, new: &NewSettlement) -> AppResult<(Settlement, bool)> {
        let mut tx = self.pool.begin().await?;
        // One creation at a time per store and currency.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("partner_settlement:{}:{}:{}", new.tenant_id, new.carrier_id, new.currency))
            .execute(&mut *tx)
            .await?;

        let existing = sqlx::query_as::<_, Settlement>(&format!(
            "SELECT {SETTLEMENT} FROM payments.partner_settlements \
             WHERE tenant_id = $1 AND carrier_id = $2 AND currency = $3 AND period_end = $4 \
               AND status <> 'cancelled'"
        ))
        .bind(new.tenant_id)
        .bind(new.carrier_id)
        .bind(&new.currency)
        .bind(new.period_end)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(found) = existing {
            // Postgres keeps microseconds.
            if found.period_start.timestamp_micros() != new.period_start.timestamp_micros() {
                return Err(AppError::Conflict(format!(
                    "settlement {} already covers this period end",
                    found.id
                )));
            }
            return Ok((found, false));
        }

        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO payments.partner_settlements \
             (tenant_id, carrier_id, currency, period_start, period_end, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
        )
        .bind(new.tenant_id)
        .bind(new.carrier_id)
        .bind(&new.currency)
        .bind(new.period_start)
        .bind(new.period_end)
        .bind(new.actor_id)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(&format!(
            "INSERT INTO payments.partner_settlement_entries (entry_id, settlement_id, tenant_id) \
             SELECT e.id, $1, e.tenant_id FROM payments.partner_ledger_entries e \
             WHERE e.tenant_id = $2 AND e.carrier_id = $3 AND e.currency = $4 AND e.occurred_at < $5 \
               AND {UNSETTLED} \
             ON CONFLICT (entry_id) DO NOTHING"
        ))
        .bind(id)
        .bind(new.tenant_id)
        .bind(new.carrier_id)
        .bind(&new.currency)
        .bind(new.period_end)
        .execute(&mut *tx)
        .await?;

        let draft = sqlx::query_as::<_, Settlement>(&format!(
            "UPDATE payments.partner_settlements SET (total_cents, entry_count) = ( \
                 SELECT COALESCE(SUM(e.amount_cents), 0)::BIGINT, COUNT(*) \
                 FROM payments.partner_settlement_entries l \
                 JOIN payments.partner_ledger_entries e ON e.id = l.entry_id \
                 WHERE l.settlement_id = $1 AND l.tenant_id = $2) \
             WHERE id = $1 AND tenant_id = $2 RETURNING {SETTLEMENT}"
        ))
        .bind(id)
        .bind(new.tenant_id)
        .fetch_one(&mut *tx)
        .await?;

        if draft.entry_count == 0 {
            // Dropping the transaction removes the empty draft.
            return Err(AppError::BusinessRule("there is nothing to settle for this MicroHub".into()));
        }
        tx.commit().await?;
        Ok((draft, true))
    }

    /// Approving an approved or paid settlement returns it as it is. `None`:
    /// `actor` drafted this draft or entered one of its adjustments.
    pub async fn approve(&self, tenant: Uuid, id: Uuid, actor: Uuid) -> AppResult<Option<Settlement>> {
        let mut tx = self.pool.begin().await?;
        let found = lock_settlement(&mut tx, tenant, id).await?;
        match found.status.as_str() {
            "approved" | "paid" => return Ok(Some(found)),
            "draft" => {}
            other => return Err(AppError::Conflict(format!("a {other} settlement cannot be approved"))),
        }
        if found.total_cents <= 0 {
            return Err(AppError::BusinessRule(
                "a settlement of zero or less cannot be paid; cancel it and settle later".into(),
            ));
        }
        let adjusted: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM payments.partner_settlement_entries l \
             JOIN payments.partner_ledger_entries e ON e.id = l.entry_id \
             WHERE l.settlement_id = $1 AND l.tenant_id = $2 \
               AND e.entry_type = 'adjustment' AND e.actor_id = $3)",
        )
        .bind(id)
        .bind(tenant)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        if adjusted || found.created_by == Some(actor) {
            return Ok(None);
        }
        let approved = sqlx::query_as::<_, Settlement>(&format!(
            "UPDATE payments.partner_settlements \
             SET status = 'approved', approved_by = $3, approved_at = NOW() \
             WHERE tenant_id = $1 AND id = $2 RETURNING {SETTLEMENT}"
        ))
        .bind(tenant)
        .bind(id)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(approved))
    }

    /// Records a bank payment finance has already made: the status change and
    /// the `payout` entry, in one transaction.
    pub async fn pay(
        &self,
        tenant: Uuid,
        id: Uuid,
        actor: Uuid,
        bank_reference: &str,
    ) -> AppResult<Settlement> {
        let mut tx = self.pool.begin().await?;
        let found = lock_settlement(&mut tx, tenant, id).await?;
        match found.status.as_str() {
            "paid" if found.bank_reference.as_deref() == Some(bank_reference) => return Ok(found),
            "paid" => return Err(AppError::Conflict("already paid under another bank reference".into())),
            "approved" => {}
            other => return Err(AppError::Conflict(format!("a {other} settlement cannot be paid"))),
        }

        let payout: Uuid = sqlx::query_scalar(
            "INSERT INTO payments.partner_ledger_entries \
             (tenant_id, carrier_id, entry_type, amount_cents, currency, idempotency_key, actor_id, occurred_at) \
             VALUES ($1, $2, 'payout', $3, $4, $5, $6, NOW()) RETURNING id",
        )
        .bind(tenant)
        .bind(found.carrier_id)
        .bind(-found.total_cents)
        .bind(&found.currency)
        .bind(format!("payout:{id}"))
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;

        let paid = sqlx::query_as::<_, Settlement>(&format!(
            "UPDATE payments.partner_settlements \
             SET status = 'paid', paid_by = $3, paid_at = NOW(), bank_reference = $4, payout_entry_id = $5 \
             WHERE tenant_id = $1 AND id = $2 RETURNING {SETTLEMENT}"
        ))
        .bind(tenant)
        .bind(id)
        .bind(actor)
        .bind(bank_reference)
        .bind(payout)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| match e.as_database_error().and_then(sqlx::error::DatabaseError::constraint) {
            Some("partner_settlements_bank_reference_uq") => {
                AppError::Conflict("this bank reference is already recorded".into())
            }
            _ => AppError::Database(e),
        })?;
        tx.commit().await?;
        Ok(paid)
    }

    /// Frees the entries of a draft for a later settlement.
    pub async fn cancel(&self, tenant: Uuid, id: Uuid, actor: Uuid) -> AppResult<Settlement> {
        let mut tx = self.pool.begin().await?;
        let found = lock_settlement(&mut tx, tenant, id).await?;
        match found.status.as_str() {
            "cancelled" => return Ok(found),
            "draft" => {}
            other => return Err(AppError::Conflict(format!("a {other} settlement cannot be cancelled"))),
        }
        sqlx::query(
            "DELETE FROM payments.partner_settlement_entries WHERE settlement_id = $1 AND tenant_id = $2",
        )
        .bind(id)
        .bind(tenant)
        .execute(&mut *tx)
        .await?;
        let cancelled = sqlx::query_as::<_, Settlement>(&format!(
            "UPDATE payments.partner_settlements \
             SET status = 'cancelled', cancelled_by = $3, cancelled_at = NOW() \
             WHERE tenant_id = $1 AND id = $2 RETURNING {SETTLEMENT}"
        ))
        .bind(tenant)
        .bind(id)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(cancelled)
    }
}

#[cfg(test)]
#[path = "partner_ledger_repo_tests.rs"]
mod tests;
