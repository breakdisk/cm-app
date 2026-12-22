//! Cash hand-ins. Every decision and its ledger writes share one transaction.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgExecutor, PgPool, Postgres, Row, Transaction};
use std::collections::HashMap;
use uuid::Uuid;

use crate::domain::entities::{allocate_oldest_first, CourierEntryKind, HandinStatus, LedgerCash};

#[derive(Debug, Clone, Serialize)]
pub struct HandinRow {
    pub id:              Uuid,
    pub courier_id:      Uuid,
    pub courier_name:    String,
    pub amount_cents:    i64,
    pub received_cents:  Option<i64>,
    pub reference:       Option<String>,
    pub status:          String,
    pub declared_at:     DateTime<Utc>,
    pub decided_at:      Option<DateTime<Utc>>,
    pub note:            Option<String>,
    /// Across every week, as of now.
    pub cash_held_cents: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HoldingRow {
    pub courier_id:      Uuid,
    pub courier_name:    String,
    pub cash_held_cents: i64,
    pub has_pending:     bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeclareOutcome {
    NotACourier,
    ExceedsCashHeld { cash_held_cents: i64 },
    AlreadyPending,
    Declared { id: Uuid, cash_held_cents: i64 },
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecideOutcome {
    NotFound,
    NotPending,
    ExceedsCashHeld { cash_held_cents: i64 },
    Decided { cash_still_held_cents: i64 },
}

#[derive(Debug, PartialEq, Eq)]
pub enum RecordOutcome {
    NotFound,
    ExceedsCashHeld { cash_held_cents: i64 },
    PendingExists,
    /// The idempotency id already names a different hand-in.
    IdConflict,
    Recorded { id: Uuid, cash_still_held_cents: i64 },
}

#[derive(Clone)]
pub struct PgCashHandinRepository { pool: PgPool }

/// Lock every ledger of one courier and return the cash outstanding on each,
/// oldest week first. A separate read after the lock, so it sees whatever the
/// previous holder committed.
async fn lock_cash(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    courier_id: Uuid,
) -> anyhow::Result<Vec<LedgerCash>> {
    sqlx::query(
        "SELECT id FROM field_ops.courier_ledgers
          WHERE tenant_id = $1 AND courier_id = $2
          ORDER BY period, id
            FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(courier_id)
    .fetch_all(&mut **tx)
    .await?;

    let rows = sqlx::query(
        "SELECT l.id, (-SUM(e.amount_cents))::BIGINT AS held
           FROM field_ops.courier_ledgers l
           JOIN field_ops.courier_ledger_entries e ON e.ledger_id = l.id
          WHERE l.tenant_id = $1 AND l.courier_id = $2
            AND e.kind IN ('cod_collected', 'cod_remitted')
          GROUP BY l.id, l.period
         HAVING SUM(e.amount_cents) < 0
          ORDER BY l.period, l.id",
    )
    .bind(tenant_id)
    .bind(courier_id)
    .fetch_all(&mut **tx)
    .await?;

    Ok(rows
        .iter()
        .map(|r| LedgerCash { ledger_id: r.get("id"), held_cents: r.get("held") })
        .collect())
}

/// Cash held per courier, across every week. A week in credit does not offset
/// a week that is short.
pub(crate) async fn held_by_courier<'e>(
    executor: impl PgExecutor<'e>,
    tenant_id: Uuid,
    courier_id: Option<Uuid>,
) -> anyhow::Result<HashMap<Uuid, i64>> {
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT t.courier_id, SUM(t.held)::BIGINT
           FROM (SELECT courier_id, -SUM(amount_cents) AS held
                   FROM field_ops.courier_ledger_entries
                  WHERE tenant_id = $1 AND ($2::uuid IS NULL OR courier_id = $2)
                    AND kind IN ('cod_collected', 'cod_remitted')
                  GROUP BY courier_id, ledger_id
                 HAVING SUM(amount_cents) < 0) t
          GROUP BY t.courier_id",
    )
    .bind(tenant_id)
    .bind(courier_id)
    .fetch_all(executor)
    .await?;
    Ok(rows.into_iter().collect())
}

fn total(cash: &[LedgerCash]) -> i64 {
    cash.iter().map(|c| c.held_cents).sum()
}

/// Write the `cod_remitted` entries. `false` when the amount is more than is
/// held, in which case nothing was written.
async fn credit(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    courier_id: Uuid,
    cash: &[LedgerCash],
    amount_cents: i64,
    handin_id: Uuid,
) -> anyhow::Result<bool> {
    let Some(parts) = allocate_oldest_first(cash, amount_cents) else {
        return Ok(false);
    };
    for part in parts {
        sqlx::query(
            "INSERT INTO field_ops.courier_ledger_entries (
                 id, ledger_id, tenant_id, courier_id, kind, amount_cents, reference
             ) VALUES ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(Uuid::new_v4())
        .bind(part.ledger_id)
        .bind(tenant_id)
        .bind(courier_id)
        .bind(CourierEntryKind::CodRemitted.as_str())
        .bind(part.held_cents)
        .bind(format!("cash-handin:{handin_id}"))
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "UPDATE field_ops.courier_ledgers
                SET balance_cents = balance_cents + $2, version = version + 1, updated_at = NOW()
              WHERE id = $1",
        )
        .bind(part.ledger_id)
        .bind(part.held_cents)
        .execute(&mut **tx)
        .await?;
    }
    Ok(true)
}

impl PgCashHandinRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }

    pub async fn declare(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        amount_cents: i64,
        reference: Option<&str>,
    ) -> anyhow::Result<DeclareOutcome> {
        let mut tx = self.pool.begin().await?;
        let courier: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM field_ops.couriers WHERE tenant_id = $1 AND user_id = $2",
        )
        .bind(tenant_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((courier_id,)) = courier else {
            return Ok(DeclareOutcome::NotACourier);
        };

        let held = total(&lock_cash(&mut tx, tenant_id, courier_id).await?);
        if amount_cents > held {
            return Ok(DeclareOutcome::ExceedsCashHeld { cash_held_cents: held });
        }

        let id = Uuid::new_v4();
        let inserted = sqlx::query(
            "INSERT INTO field_ops.cash_handins
                 (id, tenant_id, courier_id, amount_cents, reference, declared_by)
             VALUES ($1,$2,$3,$4,$5,$6)
             ON CONFLICT (tenant_id, courier_id) WHERE status = 'pending' DO NOTHING",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(courier_id)
        .bind(amount_cents)
        .bind(reference)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            return Ok(DeclareOutcome::AlreadyPending);
        }
        tx.commit().await?;
        Ok(DeclareOutcome::Declared { id, cash_held_cents: held })
    }

    /// Lock one pending hand-in of this tenant.
    async fn lock_pending(
        tx: &mut Transaction<'_, Postgres>,
        tenant_id: Uuid,
        id: Uuid,
    ) -> anyhow::Result<Result<(Uuid, i64), DecideOutcome>> {
        let row = sqlx::query(
            "SELECT courier_id, amount_cents, status FROM field_ops.cash_handins
              WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(match row {
            None => Err(DecideOutcome::NotFound),
            Some(r) if r.get::<String, _>("status") != HandinStatus::Pending.as_str() => {
                Err(DecideOutcome::NotPending)
            }
            Some(r) => Ok((r.get("courier_id"), r.get("amount_cents"))),
        })
    }

    pub async fn confirm(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        received_cents: Option<i64>,
        actor: Uuid,
    ) -> anyhow::Result<DecideOutcome> {
        let mut tx = self.pool.begin().await?;
        let (courier_id, declared) = match Self::lock_pending(&mut tx, tenant_id, id).await? {
            Ok(found) => found,
            Err(refusal) => return Ok(refusal),
        };
        let received = received_cents.unwrap_or(declared);

        let cash = lock_cash(&mut tx, tenant_id, courier_id).await?;
        let held = total(&cash);
        if !credit(&mut tx, tenant_id, courier_id, &cash, received, id).await? {
            return Ok(DecideOutcome::ExceedsCashHeld { cash_held_cents: held });
        }

        sqlx::query(
            "UPDATE field_ops.cash_handins
                SET status = $3, received_cents = $4, decided_by = $5, decided_at = NOW()
              WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(id)
        .bind(HandinStatus::Confirmed.as_str())
        .bind(received)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(DecideOutcome::Decided { cash_still_held_cents: held - received })
    }

    pub async fn reject(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        note: &str,
        actor: Uuid,
    ) -> anyhow::Result<DecideOutcome> {
        let mut tx = self.pool.begin().await?;
        let courier_id = match Self::lock_pending(&mut tx, tenant_id, id).await? {
            Ok((courier_id, _)) => courier_id,
            Err(refusal) => return Ok(refusal),
        };
        let held = total(&lock_cash(&mut tx, tenant_id, courier_id).await?);
        sqlx::query(
            "UPDATE field_ops.cash_handins
                SET status = $3, note = $4, decided_by = $5, decided_at = NOW()
              WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(id)
        .bind(HandinStatus::Rejected.as_str())
        .bind(note)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(DecideOutcome::Decided { cash_still_held_cents: held })
    }

    /// Ops took the cash with no declaration: recorded and confirmed at once.
    pub async fn record(
        &self,
        tenant_id: Uuid,
        courier_id: Uuid,
        received_cents: i64,
        reference: Option<&str>,
        idempotency_id: Option<Uuid>,
        actor: Uuid,
    ) -> anyhow::Result<RecordOutcome> {
        let mut tx = self.pool.begin().await?;
        let found: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM field_ops.couriers WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(courier_id)
        .fetch_optional(&mut *tx)
        .await?;
        if found.is_none() {
            return Ok(RecordOutcome::NotFound);
        }

        // The ledger locks also serialise a double click, so the replay check
        // has to come after them.
        let cash = lock_cash(&mut tx, tenant_id, courier_id).await?;
        let held = total(&cash);
        let id = idempotency_id.unwrap_or_else(Uuid::new_v4);

        let existing = sqlx::query(
            "SELECT tenant_id, courier_id, received_cents, status
               FROM field_ops.cash_handins WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(r) = existing {
            let same = r.get::<Uuid, _>("tenant_id") == tenant_id
                && r.get::<Uuid, _>("courier_id") == courier_id
                && r.get::<Option<i64>, _>("received_cents") == Some(received_cents)
                && r.get::<String, _>("status") == HandinStatus::Confirmed.as_str();
            return Ok(if same {
                RecordOutcome::Recorded { id, cash_still_held_cents: held }
            } else {
                RecordOutcome::IdConflict
            });
        }

        // Recording beside an undecided declaration could credit the same cash
        // twice, once here and once when the declaration is confirmed.
        let pending: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM field_ops.cash_handins
              WHERE tenant_id = $1 AND courier_id = $2 AND status = 'pending'",
        )
        .bind(tenant_id)
        .bind(courier_id)
        .fetch_optional(&mut *tx)
        .await?;
        if pending.is_some() {
            return Ok(RecordOutcome::PendingExists);
        }

        if !credit(&mut tx, tenant_id, courier_id, &cash, received_cents, id).await? {
            return Ok(RecordOutcome::ExceedsCashHeld { cash_held_cents: held });
        }
        sqlx::query(
            "INSERT INTO field_ops.cash_handins
                 (id, tenant_id, courier_id, amount_cents, received_cents, reference,
                  status, declared_by, decided_by, decided_at)
             VALUES ($1,$2,$3,$4,$4,$5,$6,$7,$7,NOW())",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(courier_id)
        .bind(received_cents)
        .bind(reference)
        .bind(HandinStatus::Confirmed.as_str())
        .bind(actor)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(RecordOutcome::Recorded { id, cash_still_held_cents: held - received_cents })
    }

    pub async fn list(&self, tenant_id: Uuid, status: HandinStatus)
        -> anyhow::Result<Vec<HandinRow>> {
        let rows = sqlx::query(
            "SELECT h.*, c.first_name || ' ' || c.last_name AS courier_name,
                    (SELECT COALESCE(SUM(t.held), 0)::BIGINT FROM (
                         SELECT GREATEST(-SUM(e.amount_cents), 0) AS held
                           FROM field_ops.courier_ledger_entries e
                          WHERE e.tenant_id = h.tenant_id AND e.courier_id = h.courier_id
                            AND e.kind IN ('cod_collected', 'cod_remitted')
                          GROUP BY e.ledger_id) t) AS cash_held_cents
               FROM field_ops.cash_handins h
               JOIN field_ops.couriers c ON c.id = h.courier_id
              WHERE h.tenant_id = $1 AND h.status = $2
              ORDER BY h.declared_at
              LIMIT 200",
        )
        .bind(tenant_id)
        .bind(status.as_str())
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .iter()
            .map(|r| HandinRow {
                id:              r.get("id"),
                courier_id:      r.get("courier_id"),
                courier_name:    r.get("courier_name"),
                amount_cents:    r.get("amount_cents"),
                received_cents:  r.get("received_cents"),
                reference:       r.get("reference"),
                status:          r.get("status"),
                declared_at:     r.get("declared_at"),
                decided_at:      r.get("decided_at"),
                note:            r.get("note"),
                cash_held_cents: r.get("cash_held_cents"),
            })
            .collect())
    }

    /// Couriers holding cash from any week.
    pub async fn holding(&self, tenant_id: Uuid) -> anyhow::Result<Vec<HoldingRow>> {
        let rows = sqlx::query(
            "SELECT t.courier_id, c.first_name || ' ' || c.last_name AS courier_name,
                    SUM(t.held)::BIGINT AS cash_held_cents,
                    EXISTS (SELECT 1 FROM field_ops.cash_handins h
                             WHERE h.tenant_id = $1 AND h.courier_id = t.courier_id
                               AND h.status = 'pending') AS has_pending
               FROM (SELECT courier_id, -SUM(amount_cents) AS held
                       FROM field_ops.courier_ledger_entries
                      WHERE tenant_id = $1 AND kind IN ('cod_collected', 'cod_remitted')
                      GROUP BY courier_id, ledger_id
                     HAVING SUM(amount_cents) < 0) t
               JOIN field_ops.couriers c ON c.id = t.courier_id
              GROUP BY t.courier_id, c.first_name, c.last_name
              ORDER BY cash_held_cents DESC
              LIMIT 500",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .iter()
            .map(|r| HoldingRow {
                courier_id:      r.get("courier_id"),
                courier_name:    r.get("courier_name"),
                cash_held_cents: r.get("cash_held_cents"),
                has_pending:     r.get("has_pending"),
            })
            .collect())
    }
}
