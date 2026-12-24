use async_trait::async_trait;
use chrono::NaiveDate;
use sqlx::PgPool;
use uuid::Uuid;
use logisticos_types::{
    invoice::{InvoiceNumber, InvoiceType},
    Currency, CustomerId, InvoiceId, MerchantId, TenantId,
};

use crate::domain::{
    entities::{BillingPeriod, Invoice, InvoiceAdjustment, InvoiceLineItem, InvoiceStatus},
    repositories::{AdjustmentWrite, InvoiceRepository},
};

pub struct PgInvoiceRepository { pool: PgPool }
impl PgInvoiceRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Inserts `inv`, resolving a clash on the id as `on_conflict` says.
    /// Returns the rows written.
    async fn insert(&self, inv: &Invoice, on_conflict: &str) -> anyhow::Result<u64> {
        let status       = status_str(inv.status);
        let inv_type     = invoice_type_str(inv.invoice_type);
        let currency     = inv.currency.to_string();
        let line_items   = serde_json::to_value(&inv.line_items)?;
        let adjustments  = serde_json::to_value(&inv.adjustments)?;
        let inv_num      = inv.invoice_number.to_string();
        let customer_id  = inv.customer_id.as_ref().map(|c| c.inner());

        let res = sqlx::query(&format!(
            "INSERT INTO payments.invoices
                 (id, invoice_number, invoice_type, tenant_id, merchant_id, customer_id,
                  billing_start, billing_end,
                  status, line_items, adjustments, currency,
                  issued_at, due_at, paid_at, created_at, updated_at, tax_included, shipment_id)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)
             ON CONFLICT (id) {on_conflict}"
        ))
        .bind(inv.id.inner())
        .bind(&inv_num)
        .bind(inv_type)
        .bind(inv.tenant_id.inner())
        .bind(inv.merchant_id.inner())
        .bind(customer_id)
        .bind(inv.billing_period.start)
        .bind(inv.billing_period.end)
        .bind(status)
        .bind(line_items)
        .bind(adjustments)
        .bind(&currency)
        .bind(inv.issued_at)
        .bind(inv.due_at)
        .bind(inv.paid_at)
        .bind(inv.created_at)
        .bind(inv.updated_at)
        .bind(inv.tax_included)
        .bind(inv.shipment_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }
}

// ── Row type ──────────────────────────────────────────────────────────────────

#[derive(sqlx::FromRow)]
struct InvoiceRow {
    id:              Uuid,
    invoice_number:  String,
    invoice_type:    String,
    tenant_id:       Uuid,
    merchant_id:     Uuid,
    customer_id:     Option<Uuid>,
    billing_start:   NaiveDate,
    billing_end:     NaiveDate,
    status:          String,
    line_items:      serde_json::Value,
    adjustments:     serde_json::Value,
    currency:        String,
    issued_at:       chrono::DateTime<chrono::Utc>,
    due_at:          chrono::DateTime<chrono::Utc>,
    paid_at:         Option<chrono::DateTime<chrono::Utc>>,
    created_at:      chrono::DateTime<chrono::Utc>,
    updated_at:      chrono::DateTime<chrono::Utc>,
    tax_included:    bool,
    shipment_id:     Option<Uuid>,
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn parse_currency(s: &str) -> Currency {
    match s {
        "USD" => Currency::USD,
        "SGD" => Currency::SGD,
        "MYR" => Currency::MYR,
        "IDR" => Currency::IDR,
        "AED" => Currency::AED,
        _     => Currency::PHP,
    }
}

fn parse_status(s: &str) -> InvoiceStatus {
    match s {
        "paid"      => InvoiceStatus::Paid,
        "overdue"   => InvoiceStatus::Overdue,
        "disputed"  => InvoiceStatus::Disputed,
        "cancelled" => InvoiceStatus::Cancelled,
        "draft"     => InvoiceStatus::Draft,
        _           => InvoiceStatus::Issued,
    }
}

fn status_str(s: InvoiceStatus) -> &'static str {
    match s {
        InvoiceStatus::Draft     => "draft",
        InvoiceStatus::Issued    => "issued",
        InvoiceStatus::Paid      => "paid",
        InvoiceStatus::Overdue   => "overdue",
        InvoiceStatus::Disputed  => "disputed",
        InvoiceStatus::Cancelled => "cancelled",
    }
}

fn parse_invoice_type(s: &str) -> InvoiceType {
    match s {
        "payment_receipt" => InvoiceType::PaymentReceipt,
        _                 => InvoiceType::ShipmentCharges,
    }
}

fn invoice_type_str(t: InvoiceType) -> &'static str {
    match t {
        InvoiceType::ShipmentCharges => "shipment_charges",
        InvoiceType::PaymentReceipt  => "payment_receipt",
        _                            => "other",
    }
}

// ── Row → Domain ──────────────────────────────────────────────────────────────

impl From<InvoiceRow> for Invoice {
    fn from(r: InvoiceRow) -> Self {
        let currency    = parse_currency(&r.currency);
        let inv_type    = parse_invoice_type(&r.invoice_type);
        let line_items: Vec<InvoiceLineItem>    = serde_json::from_value(r.line_items).unwrap_or_default();
        let adjustments: Vec<InvoiceAdjustment> = serde_json::from_value(r.adjustments).unwrap_or_default();

        // Re-parse the invoice number; fall back to a placeholder on corruption.
        let invoice_number = InvoiceNumber::parse(&r.invoice_number)
            .unwrap_or_else(|_| {
                InvoiceNumber::parse("IN-PH1-2026-01-00001")
                    .expect("placeholder literal has a known prefix, a 3-char tenant, month 01 and sequence 00001")
            });

        Invoice {
            id:             InvoiceId::from_uuid(r.id),
            invoice_number,
            invoice_type:   inv_type,
            tenant_id:      TenantId::from_uuid(r.tenant_id),
            merchant_id:    MerchantId::from_uuid(r.merchant_id),
            customer_id:    r.customer_id.map(CustomerId::from_uuid),
            shipment_id:    r.shipment_id,
            billing_period: BillingPeriod { start: r.billing_start, end: r.billing_end },
            line_items,
            adjustments,
            tax_included:   r.tax_included,
            status:         parse_status(&r.status),
            currency,
            issued_at:      r.issued_at,
            due_at:         r.due_at,
            paid_at:        r.paid_at,
            created_at:     r.created_at,
            updated_at:     r.updated_at,
        }
    }
}

// ── Repository impl ───────────────────────────────────────────────────────────

const SELECT: &str = "SELECT id, invoice_number, invoice_type, tenant_id, merchant_id,
    customer_id, billing_start, billing_end, status, line_items, adjustments, currency,
    issued_at, due_at, paid_at, created_at, updated_at, tax_included, shipment_id
    FROM payments.invoices";

#[async_trait]
impl InvoiceRepository for PgInvoiceRepository {
    async fn find_by_id(&self, id: &InvoiceId) -> anyhow::Result<Option<Invoice>> {
        let row = sqlx::query_as::<_, InvoiceRow>(
            &format!("{SELECT} WHERE id = $1"),
        )
        .bind(id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Invoice::from))
    }

    async fn list_by_merchant(&self, merchant_id: &MerchantId) -> anyhow::Result<Vec<Invoice>> {
        let rows = sqlx::query_as::<_, InvoiceRow>(
            &format!("{SELECT} WHERE merchant_id = $1 ORDER BY issued_at DESC"),
        )
        .bind(merchant_id.inner())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Invoice::from).collect())
    }

    async fn list_by_customer(&self, tenant_id: &TenantId, customer_id: &CustomerId) -> anyhow::Result<Vec<Invoice>> {
        let rows = sqlx::query_as::<_, InvoiceRow>(
            &format!("{SELECT} WHERE customer_id = $1 AND tenant_id = $2 ORDER BY issued_at DESC"),
        )
        .bind(customer_id.inner())
        .bind(tenant_id.inner())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Invoice::from).collect())
    }

    async fn list_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<Invoice>> {
        // Exclude per-shipment customer receipts — the admin oversight view
        // is about merchant billing only.
        let rows = sqlx::query_as::<_, InvoiceRow>(
            &format!(
                "{SELECT} WHERE tenant_id = $1 AND invoice_type <> 'payment_receipt' \
                 ORDER BY issued_at DESC"
            ),
        )
        .bind(tenant_id.inner())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Invoice::from).collect())
    }

    async fn find_latest_issued_for_merchant(
        &self,
        tenant_id:   &TenantId,
        merchant_id: &MerchantId,
    ) -> anyhow::Result<Option<Invoice>> {
        let row = sqlx::query_as::<_, InvoiceRow>(
            &format!(
                "{SELECT} WHERE tenant_id = $1 AND merchant_id = $2
                  AND status IN ('issued', 'overdue')
                  AND invoice_type = 'shipment_charges'
                 ORDER BY issued_at DESC LIMIT 1"
            ),
        )
        .bind(tenant_id.inner())
        .bind(merchant_id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Invoice::from))
    }

    async fn find_unpaid_by_shipments(
        &self,
        shipment_ids: &[Uuid],
    ) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        if shipment_ids.is_empty() {
            return Ok(vec![]);
        }
        // Returns (shipment_id, invoice_id) for any per-shipment invoice that is
        // still outstanding (draft, issued or overdue — not yet paid/voided/
        // cancelled). `overdue` MUST count: the overdue sweep moves unpaid
        // invoices there, and dropping them would open the billing clearance
        // gate on exactly the shipments whose bill is latest.
        let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT shipment_id, id
               FROM payments.invoices
              WHERE shipment_id = ANY($1)
                AND status IN ('draft', 'issued', 'overdue')"
        )
        .bind(shipment_ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn save(&self, inv: &Invoice) -> anyhow::Result<()> {
        self.insert(
            inv,
            "DO UPDATE SET
                 status      = EXCLUDED.status,
                 line_items  = EXCLUDED.line_items,
                 adjustments = EXCLUDED.adjustments,
                 paid_at     = EXCLUDED.paid_at,
                 customer_id = EXCLUDED.customer_id,
                 updated_at  = EXCLUDED.updated_at",
        )
        .await?;
        Ok(())
    }

    async fn insert_if_absent(&self, inv: &Invoice) -> anyhow::Result<bool> {
        Ok(self.insert(inv, "DO NOTHING").await? == 1)
    }

    async fn append_adjustment(
        &self,
        tenant_id:  &TenantId,
        adjustment: &InvoiceAdjustment,
    ) -> anyhow::Result<AdjustmentWrite> {
        // jsonb containment: any array holding an element with this id.
        let marker = serde_json::json!([{ "id": adjustment.id }]);
        let res = sqlx::query(
            "UPDATE payments.invoices
                SET adjustments = adjustments || $3, updated_at = NOW()
              WHERE id = $1 AND tenant_id = $2 AND status IN ('issued', 'overdue')
                AND NOT adjustments @> $4
                AND NOT EXISTS (SELECT 1 FROM payments.invoices other
                                 WHERE other.tenant_id = $2 AND other.adjustments @> $4)",
        )
        .bind(adjustment.invoice_id.inner())
        .bind(tenant_id.inner())
        .bind(serde_json::to_value([adjustment])?)
        .bind(&marker)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 1 {
            return Ok(AdjustmentWrite::Applied);
        }
        let seen: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM payments.invoices
                             WHERE tenant_id = $1 AND adjustments @> $2)",
        )
        .bind(tenant_id.inner())
        .bind(&marker)
        .fetch_one(&self.pool)
        .await?;
        Ok(if seen { AdjustmentWrite::Duplicate } else { AdjustmentWrite::NotOpen })
    }

    async fn is_announced(&self, id: &InvoiceId) -> anyhow::Result<bool> {
        let announced: Option<bool> = sqlx::query_scalar(
            "SELECT announced_at IS NOT NULL FROM payments.invoices WHERE id = $1",
        )
        .bind(id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(announced.unwrap_or(false))
    }

    async fn mark_announced(&self, id: &InvoiceId) -> anyhow::Result<()> {
        sqlx::query("UPDATE payments.invoices SET announced_at = NOW() WHERE id = $1")
            .bind(id.inner())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

// ── Overdue sweep persistence ─────────────────────────────────────────────────

#[derive(sqlx::FromRow)]
struct OverdueNoticeRow {
    #[sqlx(flatten)]
    invoice:               InvoiceRow,
    overdue_days_notified: i32,
}

#[async_trait]
impl crate::application::services::overdue_sweep::OverdueStore for PgInvoiceRepository {
    async fn mark_issued_past_due(
        &self,
        now:   chrono::DateTime<chrono::Utc>,
        limit: i64,
    ) -> anyhow::Result<u64> {
        // Same rule as `Invoice::is_past_due`: status issued, due_at strictly
        // before now. The outer `status = 'issued'` guards a concurrent
        // payment landing between the subselect and the update.
        let res = sqlx::query(
            "UPDATE payments.invoices
                SET status = 'overdue', updated_at = $1
              WHERE status = 'issued'
                AND id IN (SELECT id FROM payments.invoices
                            WHERE status = 'issued' AND due_at < $1
                            ORDER BY due_at
                            LIMIT $2)",
        )
        .bind(now)
        .bind(limit)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    async fn list_overdue_awaiting_notice(
        &self,
        now:   chrono::DateTime<chrono::Utc>,
        limit: i64,
    ) -> anyhow::Result<Vec<(Invoice, i32)>> {
        // FLOOR(days) in SQL only *selects* candidates; the number that is
        // published is recomputed in Rust (`days_overdue`) from the same `now`.
        let rows = sqlx::query_as::<_, OverdueNoticeRow>(
            "SELECT id, invoice_number, invoice_type, tenant_id, merchant_id,
                    customer_id, billing_start, billing_end, status, line_items,
                    adjustments, currency, issued_at, due_at, paid_at, created_at,
                    updated_at, tax_included, shipment_id, overdue_days_notified
               FROM payments.invoices
              WHERE status = 'overdue'
                AND overdue_days_notified <
                    FLOOR(EXTRACT(EPOCH FROM ($1 - due_at)) / 86400)::int
              ORDER BY due_at
              LIMIT $2",
        )
        .bind(now)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| (Invoice::from(r.invoice), r.overdue_days_notified)).collect())
    }

    async fn set_notified_days(&self, id: Uuid, expected: i32, new: i32) -> anyhow::Result<bool> {
        // Compare-and-set: applies for exactly one sweeper. Also used, with the
        // arguments swapped, to put a claim back.
        let res = sqlx::query(
            "UPDATE payments.invoices
                SET overdue_days_notified = $3
              WHERE id = $1 AND overdue_days_notified = $2",
        )
        .bind(id)
        .bind(expected)
        .bind(new)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }
}
