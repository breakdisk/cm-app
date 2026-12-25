//! Cash in drivers' hands: the debit at delivery and the hand-in to finance.
//! Both lock the driver's open ledger row, and bump its version so the other
//! ledger writers (optimistic lock) reload.

use chrono::{DateTime, Utc};
use logisticos_errors::{AppError, AppResult};
use logisticos_types::TenantId;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::domain::entities::CodCollection;

#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct CashHandIn {
    pub id:           Uuid,
    pub driver_id:    Uuid,
    pub amount_cents: i64,
    pub note:         Option<String>,
    pub confirmed_by: Uuid,
    pub created_at:   DateTime<Utc>,
}

#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct DriverCashBalance {
    pub driver_id:        Uuid,
    pub balance_cents:    i64,
    /// When the oldest delivery not yet paid in full was made.
    pub oldest_unpaid_at: Option<DateTime<Utc>>,
}

/// Puts a delivery's cash on the driver, in the transaction that records it.
pub(crate) async fn debit_cod(
    tx:  &mut Transaction<'_, Postgres>,
    cod: &CodCollection,
) -> anyhow::Result<()> {
    let written = debit_delivery(
        tx, cod.tenant_id.inner(), cod.driver_id, cod.amount.amount, cod.shipment_id, cod.pod_id,
    )
    .await?;
    anyhow::ensure!(written, "proof {} is already debited", cod.pod_id);
    Ok(())
}

/// `false`: this proof is already on the driver; the caller must not commit.
pub(crate) async fn debit_delivery(
    tx:           &mut Transaction<'_, Postgres>,
    tenant_id:    Uuid,
    driver_id:    Uuid,
    amount_cents: i64,
    shipment_id:  Uuid,
    pod_id:       Uuid,
) -> anyhow::Result<bool> {
    sqlx::query(
        "INSERT INTO payments.driver_ledgers (tenant_id, driver_id)
         VALUES ($1, $2)
         ON CONFLICT (tenant_id, driver_id, COALESCE(shift_id, '00000000-0000-0000-0000-000000000000'))
             WHERE status = 'open'
         DO NOTHING",
    )
    .bind(tenant_id)
    .bind(driver_id)
    .execute(&mut **tx)
    .await?;

    let ledger_id: Uuid = sqlx::query_scalar(
        "UPDATE payments.driver_ledgers
            SET balance_cents = balance_cents + $3, version = version + 1, updated_at = NOW()
          WHERE tenant_id = $1 AND driver_id = $2 AND shift_id IS NULL AND status = 'open'
          RETURNING id",
    )
    .bind(tenant_id)
    .bind(driver_id)
    .bind(amount_cents)
    .fetch_one(&mut **tx)
    .await?;

    let written = sqlx::query(
        "INSERT INTO payments.driver_ledger_entries
             (ledger_id, kind, amount_cents, shipment_id, reference, created_at)
         VALUES ($1, 'cod_debit', $2, $3, $4, clock_timestamp())
         ON CONFLICT (reference) WHERE kind = 'cod_debit' DO NOTHING",
    )
    .bind(ledger_id)
    .bind(amount_cents)
    .bind(shipment_id)
    .bind(pod_id.to_string())
    .execute(&mut **tx)
    .await?
    .rows_affected() == 1;
    Ok(written)
}

pub struct PgDriverCashRepository {
    pool: PgPool,
}

impl PgDriverCashRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Drivers whose balance is not zero, longest unpaid first.
    pub async fn balances(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<DriverCashBalance>> {
        let rows = sqlx::query_as::<_, DriverCashBalance>(
            "WITH entries AS (
                 SELECT l.driver_id, e.id, e.amount_cents, e.created_at
                   FROM payments.driver_ledger_entries e
                   JOIN payments.driver_ledgers l ON l.id = e.ledger_id
                  WHERE l.tenant_id = $1
             ), totals AS (
                 SELECT driver_id,
                        SUM(amount_cents)::BIGINT AS balance_cents,
                        COALESCE(-SUM(amount_cents) FILTER (WHERE amount_cents < 0), 0) AS paid
                   FROM entries GROUP BY driver_id
             ), debits AS (
                 SELECT driver_id, created_at,
                        SUM(amount_cents) OVER (PARTITION BY driver_id ORDER BY created_at, id) AS upto
                   FROM entries WHERE amount_cents > 0
             )
             SELECT t.driver_id, t.balance_cents,
                    (SELECT MIN(d.created_at) FROM debits d
                      WHERE d.driver_id = t.driver_id AND d.upto > t.paid) AS oldest_unpaid_at
               FROM totals t
              WHERE t.balance_cents <> 0
              ORDER BY oldest_unpaid_at",
        )
        .bind(tenant_id.inner())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Records cash received from a driver, all or nothing. The same key with
    /// the same driver and amount answers with the first record.
    pub async fn hand_in(
        &self,
        tenant_id: &TenantId,
        driver_id: Uuid,
        amount_cents: i64,
        note: Option<&str>,
        actor: Uuid,
        key: &str,
    ) -> AppResult<CashHandIn> {
        let tenant = tenant_id.inner();
        let mut tx = self.pool.begin().await.map_err(db)?;

        // Every hand-in for this driver waits here, so what is read below holds.
        let ledgers: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT id, balance_cents FROM payments.driver_ledgers
              WHERE tenant_id = $1 AND driver_id = $2 AND status = 'open'
              ORDER BY shift_id NULLS FIRST, id
                FOR UPDATE",
        )
        .bind(tenant)
        .bind(driver_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;

        let earlier = sqlx::query_as::<_, CashHandIn>(
            "SELECT id, driver_id, amount_cents, note, confirmed_by, created_at
               FROM payments.driver_cash_handins
              WHERE tenant_id = $1 AND idempotency_key = $2",
        )
        .bind(tenant)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        if let Some(earlier) = earlier {
            return if earlier.driver_id == driver_id && earlier.amount_cents == amount_cents {
                Ok(earlier)
            } else {
                Err(key_reused())
            };
        }

        let Some(&(ledger_id, _)) = ledgers.first() else {
            return Err(AppError::NotFound { resource: "DriverCash", id: driver_id.to_string() });
        };
        let balance: i64 = ledgers.iter().map(|(_, b)| b).sum();
        if amount_cents <= 0 || amount_cents > balance {
            return Err(AppError::BusinessRule(format!(
                "Amount must be above zero and no more than the {balance} cents the driver holds"
            )));
        }

        let hand_in = sqlx::query_as::<_, CashHandIn>(
            "INSERT INTO payments.driver_cash_handins
                 (tenant_id, driver_id, amount_cents, note, confirmed_by, idempotency_key)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING
             RETURNING id, driver_id, amount_cents, note, confirmed_by, created_at",
        )
        .bind(tenant)
        .bind(driver_id)
        .bind(amount_cents)
        .bind(note)
        .bind(actor)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        // Only another driver's request can have taken it meanwhile.
        .ok_or_else(key_reused)?;

        sqlx::query(
            "INSERT INTO payments.driver_ledger_entries
                 (ledger_id, kind, amount_cents, reference, created_at)
             VALUES ($1, 'remittance', $2, $3, clock_timestamp())",
        )
        .bind(ledger_id)
        .bind(-amount_cents)
        .bind(hand_in.id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        sqlx::query(
            "UPDATE payments.driver_ledgers
                SET balance_cents = balance_cents - $2, version = version + 1, updated_at = NOW()
              WHERE id = $1",
        )
        .bind(ledger_id)
        .bind(amount_cents)
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        // Everything ever handed in pays the oldest debits first; a delivery is
        // handed in once its debit is paid in full.
        sqlx::query(
            "WITH entries AS (
                 SELECT e.id, e.kind, e.reference, e.amount_cents, e.created_at
                   FROM payments.driver_ledger_entries e
                   JOIN payments.driver_ledgers l ON l.id = e.ledger_id
                  WHERE l.tenant_id = $1 AND l.driver_id = $2
             ), debits AS (
                 SELECT kind, reference, SUM(amount_cents) OVER (ORDER BY created_at, id) AS upto
                   FROM entries WHERE amount_cents > 0
             )
             UPDATE payments.cod_collections c SET handed_in_at = NOW()
               FROM debits d
              WHERE d.kind = 'cod_debit' AND d.reference = c.pod_id::text
                AND d.upto <= (SELECT -SUM(amount_cents) FROM entries WHERE amount_cents < 0)
                AND c.tenant_id = $1 AND c.needs_handin AND c.handed_in_at IS NULL",
        )
        .bind(tenant)
        .bind(driver_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        tx.commit().await.map_err(db)?;
        Ok(hand_in)
    }
}

fn db(e: sqlx::Error) -> AppError {
    AppError::Internal(e.into())
}

fn key_reused() -> AppError {
    AppError::Conflict("This idempotency key was already used for another hand-in".into())
}
