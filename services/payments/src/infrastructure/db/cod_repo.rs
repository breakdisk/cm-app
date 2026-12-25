use async_trait::async_trait;
use sqlx::PgPool;
use logisticos_types::{MerchantId, Money, Currency, TenantId};
use uuid::Uuid;
use crate::domain::{entities::{CodCollection, CodStatus}, repositories::{CodBalanceSummary, CodRepository}};

pub struct PgCodRepository { pool: PgPool }
impl PgCodRepository { pub fn new(pool: PgPool) -> Self { Self { pool } } }

#[derive(sqlx::FromRow)]
struct CodRow {
    id:           Uuid,
    tenant_id:    Uuid,
    merchant_id:  Uuid,
    shipment_id:  Uuid,
    driver_id:    Uuid,
    pod_id:       Uuid,
    amount_cents: i64,
    currency:     String,
    status:       String,
    collected_at: chrono::DateTime<chrono::Utc>,
    remitted_at:  Option<chrono::DateTime<chrono::Utc>>,
    batch_id:     Option<Uuid>,
}

fn parse_status(s: &str) -> CodStatus {
    match s {
        "in_batch"  => CodStatus::InBatch,
        "remitted"  => CodStatus::Remitted,
        "disputed"  => CodStatus::Disputed,
        _           => CodStatus::Collected,
    }
}
fn status_str(s: CodStatus) -> &'static str {
    match s {
        CodStatus::Collected => "collected",
        CodStatus::InBatch   => "in_batch",
        CodStatus::Remitted  => "remitted",
        CodStatus::Disputed  => "disputed",
    }
}

const SELECT_COLS: &str =
    "id, tenant_id, merchant_id, shipment_id, driver_id, pod_id, amount_cents, currency,
     status, collected_at, remitted_at, batch_id";

impl From<CodRow> for CodCollection {
    fn from(r: CodRow) -> Self {
        let currency = if r.currency == "USD" { Currency::USD } else { Currency::PHP };
        CodCollection {
            id:           r.id,
            tenant_id:    TenantId::from_uuid(r.tenant_id),
            merchant_id:  MerchantId::from_uuid(r.merchant_id),
            shipment_id:  r.shipment_id,
            driver_id:    r.driver_id,
            pod_id:       r.pod_id,
            amount:       Money::new(r.amount_cents, currency),
            status:       parse_status(&r.status),
            collected_at: r.collected_at,
            remitted_at:  r.remitted_at,
            batch_id:     r.batch_id,
        }
    }
}

#[async_trait]
impl CodRepository for PgCodRepository {
    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<CodCollection>> {
        let sql = format!(
            "SELECT {SELECT_COLS} FROM payments.cod_collections WHERE id = $1"
        );
        let row = sqlx::query_as::<_, CodRow>(&sql)
            .bind(id).fetch_optional(&self.pool).await?;
        Ok(row.map(CodCollection::from))
    }

    async fn find_by_shipment(&self, shipment_id: Uuid) -> anyhow::Result<Option<CodCollection>> {
        let sql = format!(
            "SELECT {SELECT_COLS} FROM payments.cod_collections WHERE shipment_id = $1"
        );
        let row = sqlx::query_as::<_, CodRow>(&sql)
            .bind(shipment_id).fetch_optional(&self.pool).await?;
        Ok(row.map(CodCollection::from))
    }

    async fn list_pending_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<CodCollection>> {
        let sql = format!(
            "SELECT {SELECT_COLS}
               FROM payments.cod_collections
              WHERE tenant_id = $1 AND status = 'collected'
              ORDER BY collected_at ASC"
        );
        let rows = sqlx::query_as::<_, CodRow>(&sql)
            .bind(tenant_id.inner()).fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(CodCollection::from).collect())
    }

    async fn save(&self, c: &CodCollection) -> anyhow::Result<()> {
        let status = status_str(c.status);
        let currency = c.amount.currency.to_string();
        sqlx::query(
            r#"INSERT INTO payments.cod_collections
                   (id, tenant_id, merchant_id, shipment_id, driver_id, pod_id, amount_cents,
                    currency, status, collected_at, remitted_at, batch_id)
               VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
               ON CONFLICT (shipment_id) DO UPDATE SET
                   status      = EXCLUDED.status,
                   remitted_at = EXCLUDED.remitted_at,
                   batch_id    = EXCLUDED.batch_id"#
        )
        .bind(c.id).bind(c.tenant_id.inner()).bind(c.merchant_id.inner())
        .bind(c.shipment_id).bind(c.driver_id).bind(c.pod_id)
        .bind(c.amount.amount).bind(currency).bind(status)
        .bind(c.collected_at).bind(c.remitted_at).bind(c.batch_id)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn record_collected(&self, c: &CodCollection) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let inserted = sqlx::query(
            "INSERT INTO payments.cod_collections
                 (id, tenant_id, merchant_id, shipment_id, driver_id, pod_id, amount_cents,
                  currency, status, collected_at, needs_handin, announced)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,TRUE,FALSE)
             ON CONFLICT (shipment_id) DO NOTHING",
        )
        .bind(c.id).bind(c.tenant_id.inner()).bind(c.merchant_id.inner())
        .bind(c.shipment_id).bind(c.driver_id).bind(c.pod_id)
        .bind(c.amount.amount).bind(c.amount.currency.to_string()).bind(status_str(c.status))
        .bind(c.collected_at)
        .execute(&mut *tx)
        .await?
        .rows_affected() == 1;
        if inserted {
            crate::infrastructure::db::driver_cash_repo::debit_cod(&mut tx, c).await?;
            tx.commit().await?;
        }
        Ok(inserted)
    }

    async fn debit_cash(
        &self,
        tenant_id:    &TenantId,
        driver_id:    Uuid,
        amount_cents: i64,
        shipment_id:  Uuid,
        pod_id:       Uuid,
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        // Once per shipment: a second proof waits here, then finds the first.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("cash:{}:{shipment_id}", tenant_id.inner()))
            .execute(&mut *tx)
            .await?;
        let debited: Option<Uuid> = sqlx::query_scalar(
            "SELECT l.driver_id FROM payments.driver_ledger_entries e
               JOIN payments.driver_ledgers l ON l.id = e.ledger_id
              WHERE l.tenant_id = $1 AND e.shipment_id = $2 AND e.kind = 'cod_debit'
              LIMIT 1",
        )
        .bind(tenant_id.inner())
        .bind(shipment_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(holder) = debited {
            if holder != driver_id {
                tracing::error!(%shipment_id, %pod_id, %driver_id, %holder,
                    "cash of one shipment reported by two drivers — kept with the first");
            }
            return Ok(false);
        }
        let written = crate::infrastructure::db::driver_cash_repo::debit_delivery(
            &mut tx, tenant_id.inner(), driver_id, amount_cents, shipment_id, pod_id,
        )
        .await?;
        // Dropped otherwise, which undoes the balance.
        if written {
            tx.commit().await?;
        }
        Ok(written)
    }

    async fn is_announced(&self, id: Uuid) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar("SELECT announced FROM payments.cod_collections WHERE id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await?)
    }

    async fn mark_announced(&self, id: Uuid) -> anyhow::Result<()> {
        sqlx::query("UPDATE payments.cod_collections SET announced = TRUE WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_unbatched_for_merchant(
        &self,
        tenant_id:   &TenantId,
        merchant_id: &MerchantId,
        cutoff:      chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<Vec<CodCollection>> {
        let sql = format!(
            "SELECT {SELECT_COLS}
               FROM payments.cod_collections
              WHERE tenant_id   = $1
                AND merchant_id = $2
                AND status      = 'collected'
                AND batch_id    IS NULL
                AND (NOT needs_handin OR handed_in_at IS NOT NULL)
                AND collected_at <= $3
              ORDER BY collected_at ASC"
        );
        let rows = sqlx::query_as::<_, CodRow>(&sql)
            .bind(tenant_id.inner())
            .bind(merchant_id.inner())
            .bind(cutoff)
            .fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(CodCollection::from).collect())
    }

    async fn list_for_driver_on_day(
        &self,
        tenant_id: &TenantId,
        driver_id: Uuid,
        day:       chrono::NaiveDate,
    ) -> anyhow::Result<Vec<CodCollection>> {
        use chrono::{Duration, NaiveTime, TimeZone, Utc};
        let start_utc = Utc.from_utc_datetime(&day.and_time(NaiveTime::MIN));
        let end_utc   = Utc.from_utc_datetime(
            &(day + Duration::days(1)).and_time(NaiveTime::MIN),
        );
        let sql = format!(
            "SELECT {SELECT_COLS}
               FROM payments.cod_collections
              WHERE tenant_id    = $1
                AND driver_id    = $2
                AND collected_at >= $3
                AND collected_at <  $4
              ORDER BY collected_at ASC"
        );
        let rows = sqlx::query_as::<_, CodRow>(&sql)
            .bind(tenant_id.inner())
            .bind(driver_id)
            .bind(start_utc)
            .bind(end_utc)
            .fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(CodCollection::from).collect())
    }

    async fn distinct_merchants_with_unbatched_cod(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<Vec<(uuid::Uuid, uuid::Uuid)>> {
        #[derive(sqlx::FromRow)]
        struct Row { tenant_id: Uuid, merchant_id: Uuid }
        let rows = sqlx::query_as::<_, Row>(
            r#"SELECT DISTINCT tenant_id, merchant_id
               FROM payments.cod_collections
               WHERE batch_id IS NULL
                 AND status = 'collected'
                 AND (NOT needs_handin OR handed_in_at IS NOT NULL)
                 AND collected_at <= $1"#
        )
        .bind(cutoff)
        .fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(|r| (r.tenant_id, r.merchant_id)).collect())
    }

    async fn mark_batch_remitted(
        &self,
        tenant_id: &TenantId,
        batch_id:  Uuid,
    ) -> anyhow::Result<u64> {
        let res = sqlx::query(
            r#"UPDATE payments.cod_collections
                  SET status = 'remitted', remitted_at = NOW()
                WHERE tenant_id = $1
                  AND batch_id  = $2
                  AND status    = 'in_batch'"#
        )
        .bind(tenant_id.inner())
        .bind(batch_id)
        .execute(&self.pool).await?;
        Ok(res.rows_affected())
    }

    async fn cod_balance_for_merchant(
        &self,
        tenant_id:   &TenantId,
        merchant_id: Uuid,
    ) -> anyhow::Result<CodBalanceSummary> {
        #[derive(sqlx::FromRow)]
        struct BalanceRow {
            pending_cents:  Option<i64>,
            remitted_cents: Option<i64>,
            total_cents:    Option<i64>,
            pending_count:  Option<i64>,
        }

        // cod_collections has no merchant_id column; tenant_id is sufficient for the
        // merchant portal (1:1 merchant=tenant model). merchant_id param is kept in the
        // trait signature for future multi-merchant support.
        let _ = merchant_id;
        let row = sqlx::query_as::<_, BalanceRow>(
            r#"SELECT
                   SUM(amount_cents) FILTER (WHERE status IN ('collected','in_batch')) AS pending_cents,
                   SUM(amount_cents) FILTER (WHERE status = 'remitted')                AS remitted_cents,
                   SUM(amount_cents)                                                    AS total_cents,
                   COUNT(*)          FILTER (WHERE status IN ('collected','in_batch')) AS pending_count
               FROM payments.cod_collections
               WHERE tenant_id = $1"#
        )
        .bind(tenant_id.inner())
        .fetch_one(&self.pool)
        .await?;

        Ok(CodBalanceSummary {
            pending_cents:  row.pending_cents.unwrap_or(0),
            remitted_cents: row.remitted_cents.unwrap_or(0),
            total_cents:    row.total_cents.unwrap_or(0),
            pending_count:  row.pending_count.unwrap_or(0),
        })
    }
}
