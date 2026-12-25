//! SQL for what partners are owed for card sales. Every statement filters on
//! the tenant; the table is append-only.

use chrono::{DateTime, Utc};
use logisticos_errors::AppResult;
use logisticos_types::Pagination;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::domain::entities::partner_ledger::Balance;

/// One order's sale and the commission on it.
#[derive(Debug, Clone)]
pub struct CardSale {
    pub tenant_id:        Uuid,
    pub carrier_id:       Uuid,
    pub shipment_id:      Uuid,
    pub awb:              String,
    pub currency:         String,
    pub sale_cents:       i64,
    pub commission_cents: i64,
    pub commission_bps:   i32,
    pub occurred_at:      DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct CardSaleEntry {
    pub id:             Uuid,
    pub carrier_id:     Uuid,
    pub entry_type:     String,
    pub amount_cents:   i64,
    pub currency:       String,
    pub commission_bps: Option<i32>,
    pub shipment_id:    Option<Uuid>,
    pub awb:            Option<String>,
    pub reason:         Option<String>,
    pub occurred_at:    DateTime<Utc>,
    pub recorded_at:    DateTime<Utc>,
}

#[derive(Clone)]
pub struct MarketplaceLedgerRepo {
    pool: PgPool,
}

impl MarketplaceLedgerRepo {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Writes both entries together, once per shipment. Returns the sale amount
    /// on the books, which on a repeat is the one written the first time.
    pub async fn record(&self, sale: &CardSale) -> anyhow::Result<i64> {
        let sale_key = format!("sale:{}", sale.shipment_id);
        let rows = [
            ("card_sale", sale_key.clone(), sale.sale_cents, None),
            (
                "commission",
                format!("commission:{}", sale.shipment_id),
                -sale.commission_cents,
                Some(sale.commission_bps),
            ),
        ];
        let mut tx = self.pool.begin().await?;
        for (entry_type, key, amount, bps) in rows {
            // A price of a few cents earns no commission, and a row is never zero.
            if amount == 0 {
                continue;
            }
            sqlx::query(
                "INSERT INTO payments.marketplace_ledger_entries \
                 (tenant_id, carrier_id, entry_type, amount_cents, currency, commission_bps, \
                  shipment_id, awb, idempotency_key, occurred_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
                 ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
            )
            .bind(sale.tenant_id)
            .bind(sale.carrier_id)
            .bind(entry_type)
            .bind(amount)
            .bind(&sale.currency)
            .bind(bps)
            .bind(sale.shipment_id)
            .bind(&sale.awb)
            .bind(key)
            .bind(sale.occurred_at)
            .execute(&mut *tx)
            .await?;
        }
        let booked: i64 = sqlx::query_scalar(
            "SELECT amount_cents FROM payments.marketplace_ledger_entries \
             WHERE tenant_id = $1 AND idempotency_key = $2",
        )
        .bind(sale.tenant_id)
        .bind(sale_key)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(booked)
    }

    pub async fn entries(
        &self,
        tenant: Uuid,
        carrier: Uuid,
        page: &Pagination,
    ) -> AppResult<(Vec<CardSaleEntry>, u64)> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM payments.marketplace_ledger_entries WHERE tenant_id = $1 AND carrier_id = $2",
        )
        .bind(tenant)
        .bind(carrier)
        .fetch_one(&self.pool)
        .await?;
        let rows = sqlx::query_as::<_, CardSaleEntry>(
            "SELECT id, carrier_id, entry_type, amount_cents, currency, commission_bps, shipment_id, \
                    awb, reason, occurred_at, recorded_at \
             FROM payments.marketplace_ledger_entries WHERE tenant_id = $1 AND carrier_id = $2 \
             ORDER BY occurred_at DESC, id LIMIT $3 OFFSET $4",
        )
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
             FROM payments.marketplace_ledger_entries \
             WHERE tenant_id = $1 AND carrier_id = $2 \
             GROUP BY currency ORDER BY currency LIMIT 200",
        )
        .bind(tenant)
        .bind(carrier)
        .fetch_all(&self.pool)
        .await?)
    }
}
