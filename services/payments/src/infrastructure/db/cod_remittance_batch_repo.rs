use async_trait::async_trait;
use sqlx::PgPool;
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{Currency, MerchantId, Money, TenantId};
use uuid::Uuid;
use crate::domain::{
    entities::{CodBatchStatus, CodRemittanceBatch, WalletTransaction},
    repositories::CodRemittanceBatchRepository,
};

pub struct PgCodRemittanceBatchRepository { pool: PgPool }
impl PgCodRemittanceBatchRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[derive(sqlx::FromRow)]
struct BatchRow {
    id:                 Uuid,
    tenant_id:          Uuid,
    merchant_id:        Uuid,
    cutoff_date:        chrono::NaiveDate,
    currency:           String,
    cod_count:          i32,
    gross_cents:        i64,
    platform_fee_cents: i64,
    net_cents:          i64,
    status:             String,
    failure_reason:     Option<String>,
    created_at:         chrono::DateTime<chrono::Utc>,
    paid_at:            Option<chrono::DateTime<chrono::Utc>>,
}

fn db(e: sqlx::Error) -> AppError {
    AppError::Internal(e.into())
}

fn parse_status(s: &str) -> CodBatchStatus {
    match s {
        "paid"   => CodBatchStatus::Paid,
        "failed" => CodBatchStatus::Failed,
        _        => CodBatchStatus::Created,
    }
}
fn status_str(s: CodBatchStatus) -> &'static str {
    match s {
        CodBatchStatus::Created => "created",
        CodBatchStatus::Paid    => "paid",
        CodBatchStatus::Failed  => "failed",
    }
}

impl From<BatchRow> for CodRemittanceBatch {
    fn from(r: BatchRow) -> Self {
        let currency = if r.currency == "USD" { Currency::USD } else { Currency::PHP };
        CodRemittanceBatch {
            id:                 r.id,
            tenant_id:          TenantId::from_uuid(r.tenant_id),
            merchant_id:        MerchantId::from_uuid(r.merchant_id),
            cutoff_date:        r.cutoff_date,
            currency,
            cod_count:          r.cod_count,
            gross_cents:        r.gross_cents,
            platform_fee_cents: r.platform_fee_cents,
            net_cents:          r.net_cents,
            status:             parse_status(&r.status),
            created_at:         r.created_at,
            paid_at:            r.paid_at,
            failure_reason:     r.failure_reason,
        }
    }
}

const SELECT_COLS: &str =
    "id, tenant_id, merchant_id, cutoff_date, currency, cod_count,
     gross_cents, platform_fee_cents, net_cents, status, failure_reason,
     created_at, paid_at";

#[async_trait]
impl CodRemittanceBatchRepository for PgCodRemittanceBatchRepository {
    async fn list_by_tenant(
        &self,
        tenant_id: &TenantId,
        status:    Option<&str>,
    ) -> anyhow::Result<Vec<CodRemittanceBatch>> {
        let sql = format!(
            "SELECT {SELECT_COLS} FROM payments.cod_remittance_batches
             WHERE tenant_id = $1 AND ($2::TEXT IS NULL OR status = $2)
             ORDER BY created_at DESC
             LIMIT 200"
        );
        let rows = sqlx::query_as::<_, BatchRow>(&sql)
            .bind(tenant_id.inner())
            .bind(status)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(CodRemittanceBatch::from).collect())
    }

    async fn confirm(
        &self,
        tenant_id: &TenantId,
        batch_id:  Uuid,
        actor:     Option<Uuid>,
    ) -> AppResult<(CodRemittanceBatch, bool)> {
        let tenant = tenant_id.inner();
        let mut tx = self.pool.begin().await.map_err(db)?;

        // A second caller waits here and then finds the batch paid.
        let sql = format!(
            "SELECT {SELECT_COLS} FROM payments.cod_remittance_batches
              WHERE id = $1 AND tenant_id = $2 FOR UPDATE"
        );
        let mut batch: CodRemittanceBatch = sqlx::query_as::<_, BatchRow>(&sql)
            .bind(batch_id)
            .bind(tenant)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?
            .ok_or_else(|| AppError::NotFound {
                resource: "CodRemittanceBatch",
                id: batch_id.to_string(),
            })?
            .into();
        match batch.status {
            CodBatchStatus::Paid => return Ok((batch, false)),
            CodBatchStatus::Failed => {
                return Err(AppError::BusinessRule("Cannot confirm a failed batch".into()));
            }
            CodBatchStatus::Created => {}
        }
        batch.mark_paid().map_err(|e| AppError::BusinessRule(e.to_string()))?;
        let currency = batch.currency.to_string();

        // The rows first: money only moves for a batch that still matches them.
        let flipped: Vec<i64> = sqlx::query_scalar(
            "UPDATE payments.cod_collections SET status = 'remitted', remitted_at = NOW()
              WHERE tenant_id = $1 AND batch_id = $2 AND status = 'in_batch'
              RETURNING amount_cents",
        )
        .bind(tenant)
        .bind(batch.id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let sum: i64 = flipped.iter().sum();
        if flipped.len() as i64 != i64::from(batch.cod_count) || sum != batch.gross_cents {
            tracing::error!(
                batch_id = %batch.id, expected_count = batch.cod_count, count = flipped.len(),
                expected_cents = batch.gross_cents, cents = sum,
                "COD batch does not match its collections — not paid",
            );
            return Err(AppError::Conflict(format!(
                "Batch {} does not match its collections and needs an audit before it can be paid",
                batch.id
            )));
        }

        sqlx::query(
            "INSERT INTO payments.wallets
                 (tenant_id, owner_type, owner_id, balance_cents, currency, version,
                  reserved_cents, created_at, updated_at)
             VALUES ($1, 'merchant', $1, 0, $2, 0, 0, NOW(), NOW())
             ON CONFLICT (tenant_id, owner_type, owner_id) DO NOTHING",
        )
        .bind(tenant)
        .bind(&currency)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        let wallet_id: Uuid = sqlx::query_scalar(
            "UPDATE payments.wallets
                SET balance_cents = balance_cents + $2, version = version + 1, updated_at = NOW()
              WHERE tenant_id = $1 AND owner_type = 'merchant' AND currency = $3
              RETURNING id",
        )
        .bind(tenant)
        .bind(batch.net_cents)
        .bind(&currency)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or_else(|| AppError::BusinessRule(format!("The wallet does not hold {currency}")))?;

        let credit = WalletTransaction::cod_credit(
            wallet_id,
            tenant_id.clone(),
            Money::new(batch.net_cents, batch.currency),
            batch.id,
        );
        sqlx::query(
            "INSERT INTO payments.wallet_transactions
                 (id, wallet_id, tenant_id, transaction_type, amount_cents, currency,
                  reference_id, description, created_at)
             VALUES ($1,$2,$3,'cod_credit',$4,$5,$6,$7,$8)",
        )
        .bind(credit.id).bind(wallet_id).bind(tenant).bind(batch.net_cents).bind(&currency)
        .bind(batch.id).bind(&credit.description).bind(credit.created_at)
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        sqlx::query(
            "UPDATE payments.cod_remittance_batches
                SET status = 'paid', paid_at = $2, confirmed_by = $3
              WHERE id = $1",
        )
        .bind(batch.id)
        .bind(batch.paid_at)
        .bind(actor)
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        tx.commit().await.map_err(db)?;
        Ok((batch, true))
    }

    async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<CodRemittanceBatch>> {
        let sql = format!(
            "SELECT {SELECT_COLS} FROM payments.cod_remittance_batches WHERE id = $1"
        );
        let row = sqlx::query_as::<_, BatchRow>(&sql)
            .bind(id).fetch_optional(&self.pool).await?;
        Ok(row.map(CodRemittanceBatch::from))
    }

    async fn list_by_merchant(
        &self,
        tenant_id:   &TenantId,
        merchant_id: Uuid,
        limit:       u32,
    ) -> anyhow::Result<Vec<CodRemittanceBatch>> {
        let sql = format!(
            "SELECT {SELECT_COLS} FROM payments.cod_remittance_batches
             WHERE tenant_id = $1 AND merchant_id = $2
             ORDER BY created_at DESC
             LIMIT $3"
        );
        let rows = sqlx::query_as::<_, BatchRow>(&sql)
            .bind(tenant_id.inner())
            .bind(merchant_id)
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(CodRemittanceBatch::from).collect())
    }

    async fn create(&self, b: &CodRemittanceBatch, cod_ids: &[Uuid]) -> AppResult<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query(
            r#"INSERT INTO payments.cod_remittance_batches
                   (id, tenant_id, merchant_id, cutoff_date, currency, cod_count,
                    gross_cents, platform_fee_cents, net_cents, status, failure_reason,
                    created_at, paid_at)
               VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)"#
        )
        .bind(b.id)
        .bind(b.tenant_id.inner())
        .bind(b.merchant_id.inner())
        .bind(b.cutoff_date)
        .bind(b.currency.to_string())
        .bind(b.cod_count)
        .bind(b.gross_cents)
        .bind(b.platform_fee_cents)
        .bind(b.net_cents)
        .bind(status_str(b.status))
        .bind(b.failure_reason.as_deref())
        .bind(b.created_at)
        .bind(b.paid_at)
        .execute(&mut *tx)
        .await
        .map_err(db)?;

        let taken = sqlx::query(
            "UPDATE payments.cod_collections
                SET status = 'in_batch', batch_id = $1
              WHERE tenant_id = $2 AND id = ANY($3)
                AND status = 'collected' AND batch_id IS NULL",
        )
        .bind(b.id)
        .bind(b.tenant_id.inner())
        .bind(cod_ids)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
        if taken != cod_ids.len() as u64 {
            return Err(AppError::Conflict("Concurrent batch update — retry".into()));
        }
        tx.commit().await.map_err(db)
    }
}
