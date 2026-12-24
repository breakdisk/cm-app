use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::domain::entities::{EntryKind, LedgerEntry, LegStatus, LedgerStatus, TelemetryEvent, VendorLedger};
use crate::domain::repositories::{LedgerPeriod, TelemetryRepository, VendorLedgerRepository};

pub struct PgVendorLedgerRepository { pool: PgPool }

impl PgVendorLedgerRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

fn entry_kind(s: &str) -> anyhow::Result<EntryKind> {
    Ok(match s {
        "goods_credit"     => EntryKind::GoodsCredit,
        "commission_debit" => EntryKind::CommissionDebit,
        "adjustment"       => EntryKind::Adjustment,
        "payout"           => EntryKind::Payout,
        "cash_held"        => EntryKind::CashHeld,
        other => anyhow::bail!("unknown ledger entry kind in database: {other}"),
    })
}

fn ledger_status(s: &str) -> anyhow::Result<LedgerStatus> {
    Ok(match s {
        "open"    => LedgerStatus::Open,
        "closed"  => LedgerStatus::Closed,
        "settled" => LedgerStatus::Settled,
        other => anyhow::bail!("unknown ledger status in database: {other}"),
    })
}

#[async_trait]
impl VendorLedgerRepository for PgVendorLedgerRepository {
    async fn list_recent(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        limit: i64,
    ) -> anyhow::Result<Vec<LedgerPeriod>> {
        // Period is a sortable `YYYY-Www`/`YYYY-MM` string (see `current_period`),
        // so ordering on it lexically is ordering it chronologically. No entries
        // are joined — this feeds three totals on a card.
        let rows = sqlx::query(
            "SELECT period, status, balance_cents, updated_at
               FROM omnideliv.vendor_ledgers
              WHERE tenant_id = $1 AND vendor_id = $2
              ORDER BY period DESC
              LIMIT $3",
        )
        .bind(tenant_id).bind(vendor_id).bind(limit)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let status: String = r.get("status");
            out.push(LedgerPeriod {
                period:        r.get("period"),
                status:        ledger_status(&status)?,
                balance_cents: r.get("balance_cents"),
                updated_at:    r.get("updated_at"),
            });
        }
        Ok(out)
    }

    async fn find_open(
        &self,
        tenant_id: Uuid,
        vendor_id: Uuid,
        period: &str,
    ) -> anyhow::Result<Option<VendorLedger>> {
        let Some(r) = sqlx::query(
            "SELECT * FROM omnideliv.vendor_ledgers
              WHERE tenant_id = $1 AND vendor_id = $2 AND period = $3 AND status = 'open'",
        )
        .bind(tenant_id).bind(vendor_id).bind(period)
        .fetch_optional(&self.pool).await?
        else {
            return Ok(None);
        };

        let id: Uuid = r.get("id");
        let entry_rows = sqlx::query(
            "SELECT * FROM omnideliv.vendor_ledger_entries WHERE ledger_id = $1 ORDER BY created_at, id",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;

        let mut entries = Vec::with_capacity(entry_rows.len());
        for er in &entry_rows {
            let kind: String = er.get("kind");
            entries.push(LedgerEntry {
                id:           er.get("id"),
                ledger_id:    er.get("ledger_id"),
                kind:         entry_kind(&kind)?,
                amount_cents: er.get("amount_cents"),
                order_id:     er.get("order_id"),
                leg_id:       er.get("leg_id"),
                reference:    er.get("reference"),
                created_at:   er.get("created_at"),
            });
        }

        let status: String = r.get("status");
        Ok(Some(VendorLedger {
            id,
            tenant_id:     r.get("tenant_id"),
            vendor_id:     r.get("vendor_id"),
            period:        r.get("period"),
            status:        ledger_status(&status)?,
            balance_cents: r.get("balance_cents"),
            version:       r.get("version"),
            entries,
            created_at:    r.get("created_at"),
            updated_at:    r.get("updated_at"),
        }))
    }

    async fn save(&self, l: &VendorLedger) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        write_ledger(&mut tx, l).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn save_collection(&self, l: &VendorLedger, leg_id: Uuid) -> anyhow::Result<bool> {
        let awaiting: Vec<&str> = LegStatus::ALL
            .iter()
            .filter(|s| s.blocks_collection())
            .map(|s| s.as_str())
            .collect();
        let mut tx = self.pool.begin().await?;

        // The leg first: its row lock holds off a refusal until the credit is
        // committed, and a refusal already in flight is seen once it commits.
        let moved = sqlx::query(
            "UPDATE omnideliv.order_vendor_legs SET status = 'picked_up', picked_up_at = NOW()
              WHERE id = $1 AND tenant_id = $2 AND vendor_id = $3 AND status = ANY($4)",
        )
        .bind(leg_id)
        .bind(l.tenant_id)
        .bind(l.vendor_id)
        .bind(&awaiting)
        .execute(&mut *tx)
        .await?;
        if moved.rows_affected() == 0 {
            return Ok(false);
        }

        write_ledger(&mut tx, l).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn leg_credited(&self, tenant_id: Uuid, leg_id: Uuid) -> anyhow::Result<bool> {
        leg_credited(&self.pool, tenant_id, leg_id).await
    }
}

async fn write_ledger(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    l: &VendorLedger,
) -> anyhow::Result<()> {
    // The balance is never taken from the caller's copy. It used to be,
    // behind a `version < EXCLUDED.version` guard, and that guard lost
    // money: two writers that loaded the same ledger and appended
    // different numbers of entries (a cash table appends three, a courier
    // collection two) both passed it in turn, and the larger version's
    // stale balance overwrote the other's while both sets of entries
    // persisted. Now the row is locked, the entries go in, and the balance
    // is recomputed from every entry, so concurrent credits both land.

    // Creates the row for a new period. An existing row is left exactly as
    // it is: status in particular is never written from a caller's copy,
    // which could be stale. A status change needs its own guarded method.
    //
    // The conflict is untargeted on purpose: it also covers
    // `(tenant_id, vendor_id, period)`, where another writer opened this
    // period first under its own id. That is resolved below, not raised.
    sqlx::query(
        r#"
        INSERT INTO omnideliv.vendor_ledgers (
            id, tenant_id, vendor_id, period, status, balance_cents, version,
            created_at, updated_at
        ) VALUES ($1,$2,$3,$4,$5,0,0,$6,$7)
        ON CONFLICT DO NOTHING
        "#,
    )
    .bind(l.id).bind(l.tenant_id).bind(l.vendor_id).bind(&l.period)
    .bind(l.status.as_str()).bind(l.created_at).bind(l.updated_at)
    .execute(&mut **tx)
    .await?;

    // Serialises writers on this ledger. Taken as its own statement so the
    // SUM below, a later statement, sees every entry a writer that held the
    // lock before us committed.
    //
    // Only an OPEN ledger is locked. A period closed between the caller's
    // `find_open` and this save must not take new entries; the caller
    // fails, and its retry opens or finds the current period instead.
    //
    // Found by period, not by `l.id`: when two writers open the same period
    // at once, the loser's entries go into the winner's ledger. Failing the
    // loser instead would spend the courier event's retries on a race
    // that has an answer, and dead-letter the credit if they run out.
    let locked = sqlx::query(
        "SELECT id FROM omnideliv.vendor_ledgers
          WHERE tenant_id = $1 AND vendor_id = $2 AND period = $3 AND status = 'open'
            FOR UPDATE",
    )
    .bind(l.tenant_id).bind(l.vendor_id).bind(&l.period)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(locked) = locked else {
        // Not this tenant's ledger, or no longer open. Write nothing: the
        // caller drops the transaction.
        anyhow::bail!("vendor ledger {} is not an open ledger of this tenant", l.id);
    };
    let ledger_id: Uuid = locked.get("id");

    // Entries are inserted, never updated: ON CONFLICT DO NOTHING rather
    // than DO UPDATE, so a replayed save cannot rewrite history. That is the
    // append-only guarantee the REVOKE cannot enforce while services run as
    // the schema owner.
    //
    // A leg is credited at most once. Two settlers (the vendor-action fast
    // path and the sweep, or a redelivered courier event) can both check
    // `leg_credited`, both see false, and both arrive here with freshly
    // minted entry ids that no `ON CONFLICT (id)` would catch. Under the
    // lock the second sees the first's committed entries and skips its
    // own; the partial unique index from migration 0034 backs this for the
    // one case the lock cannot serialise (the two land in different
    // periods' ledgers). Entries without a leg (payouts, adjustments) are
    // never deduplicated this way.
    for e in &l.entries {
        sqlx::query(
            r#"
            INSERT INTO omnideliv.vendor_ledger_entries (
                id, ledger_id, kind, amount_cents, order_id, leg_id, reference, created_at
            )
            SELECT $1,$2,$3,$4,$5,$6,$7,$8
             WHERE $6::uuid IS NULL
                OR NOT EXISTS (
                    SELECT 1
                      FROM omnideliv.vendor_ledger_entries x
                      JOIN omnideliv.vendor_ledgers xl ON xl.id = x.ledger_id
                     WHERE xl.tenant_id = $9
                       AND x.leg_id     = $6
                       AND x.kind       = $3
                       AND x.id        <> $1
                )
            ON CONFLICT (id) DO NOTHING
            "#,
        )
        .bind(e.id).bind(ledger_id).bind(e.kind.as_str()).bind(e.amount_cents)
        .bind(e.order_id).bind(e.leg_id).bind(&e.reference).bind(e.created_at)
        .bind(l.tenant_id)
        .execute(&mut **tx)
        .await?;
    }

    sqlx::query(
        r#"
        UPDATE omnideliv.vendor_ledgers
           SET balance_cents = (SELECT COALESCE(SUM(amount_cents), 0)
                                  FROM omnideliv.vendor_ledger_entries
                                 WHERE ledger_id = $1),
               version       = version + 1,
               updated_at    = NOW()
         WHERE id = $1
        "#,
    )
    .bind(ledger_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn leg_credited(pool: &PgPool, tenant_id: Uuid, leg_id: Uuid) -> anyhow::Result<bool> {
    // Joined to the ledger for the tenant: entries carry no tenant_id of
    // their own, and a leg id alone must never answer for another tenant.
    let row = sqlx::query(
        r#"
        SELECT EXISTS (
            SELECT 1
              FROM omnideliv.vendor_ledger_entries e
              JOIN omnideliv.vendor_ledgers l ON l.id = e.ledger_id
             WHERE l.tenant_id = $1
               AND e.leg_id    = $2
               AND e.kind      = 'goods_credit'
        ) AS credited
        "#,
    )
    .bind(tenant_id)
    .bind(leg_id)
    .fetch_one(pool)
    .await?;
    Ok(row.get("credited"))
}

pub struct PgTelemetryRepository { pool: PgPool }

impl PgTelemetryRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[async_trait]
impl TelemetryRepository for PgTelemetryRepository {
    async fn append(&self, e: &TelemetryEvent) -> anyhow::Result<()> {
        // Plain INSERT with no ON CONFLICT: this table is append-only, and a
        // conflict clause would be a place for a future edit to hide.
        sqlx::query(
            r#"
            INSERT INTO omnideliv.order_telemetry_logs (
                id, order_id, tenant_id, event_type, device_timestamp,
                server_timestamp, actor_id, payload
            ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
            "#,
        )
        .bind(e.id).bind(e.order_id).bind(e.tenant_id).bind(&e.event_type)
        .bind(e.device_timestamp).bind(e.server_timestamp).bind(e.actor_id).bind(&e.payload)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn timeline(&self, tenant_id: Uuid, order_id: Uuid) -> anyhow::Result<Vec<TelemetryEvent>> {
        let rows = sqlx::query(
            "SELECT * FROM omnideliv.order_telemetry_logs
              WHERE tenant_id = $1 AND order_id = $2
              ORDER BY server_timestamp ASC",
        )
        .bind(tenant_id).bind(order_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .iter()
            .map(|r| TelemetryEvent {
                id:               r.get("id"),
                order_id:         r.get("order_id"),
                tenant_id:        r.get("tenant_id"),
                event_type:       r.get("event_type"),
                device_timestamp: r.get("device_timestamp"),
                server_timestamp: r.get("server_timestamp"),
                actor_id:         r.get("actor_id"),
                payload:          r.get("payload"),
            })
            .collect())
    }
}
