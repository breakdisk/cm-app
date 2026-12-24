//! The first driver's hub drop: the store projection, the fee history, and the
//! one transaction that ends a delivery leg at the hub.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct HubDropFee {
    pub amount_cents: i64,
    pub currency: String,
    pub effective_from: DateTime<Utc>,
}

/// A delivery leg this call ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandedTask {
    pub task_id: Uuid,
    pub driver_user_id: Uuid,
    pub tracking_number: Option<String>,
}

#[derive(Clone)]
pub struct PgHubDropStore {
    pool: PgPool,
}

const ACTIVE_STORE: &str =
    "SELECT EXISTS (SELECT 1 FROM driver_ops.partner_stores WHERE tenant_id = $1 AND status = 'active')";

impl PgHubDropStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Applies a store's profile. An older version than the one held is dropped.
    pub async fn upsert_store(
        &self,
        tenant_id: Uuid,
        carrier_id: Uuid,
        status: &str,
        version: i64,
        updated_at: DateTime<Utc>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            r#"INSERT INTO driver_ops.partner_stores (tenant_id, carrier_id, status, version, updated_at)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT (tenant_id, carrier_id) DO UPDATE
                   SET status = EXCLUDED.status, version = EXCLUDED.version, updated_at = EXCLUDED.updated_at
                 WHERE driver_ops.partner_stores.version < EXCLUDED.version"#,
        )
        .bind(tenant_id)
        .bind(carrier_id)
        .bind(status)
        .bind(version)
        .bind(updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn has_active_store(&self, tenant_id: Uuid) -> anyhow::Result<bool> {
        Ok(sqlx::query_scalar(ACTIVE_STORE).bind(tenant_id).fetch_one(&self.pool).await?)
    }

    /// Remembers when the hub last scanned the parcel in. An older scan changes
    /// nothing. Nothing is kept for a tenant without an active store.
    pub async fn record_scan(&self, tenant_id: Uuid, shipment_id: Uuid, at: DateTime<Utc>) -> anyhow::Result<()> {
        sqlx::query(
            r#"INSERT INTO driver_ops.hub_inbound_scans AS h (tenant_id, shipment_id, scanned_at)
               SELECT $1, $2, $3 WHERE EXISTS (SELECT 1 FROM driver_ops.partner_stores
                                                WHERE tenant_id = $1 AND status = 'active')
               ON CONFLICT (tenant_id, shipment_id) DO UPDATE SET scanned_at = EXCLUDED.scanned_at
                 WHERE h.scanned_at < EXCLUDED.scanned_at"#,
        )
        .bind(tenant_id)
        .bind(shipment_id)
        .bind(at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Ends the open delivery leg of a scanned parcel whose driver has done the
    /// pickup, and puts the fee on it. Only a leg created before the scan: a
    /// later one is taking the parcel out of the hub. Safe to call repeatedly.
    pub async fn close(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<Vec<HandedTask>> {
        let mut tx = self.pool.begin().await?;
        // One close at a time per shipment, so the fee cannot be given twice.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 21))")
            .bind(shipment_id)
            .execute(&mut *tx)
            .await?;

        let rows: Vec<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
            r#"UPDATE driver_ops.tasks d
                  SET status = 'handed_to_hub', completed_at = NOW()
                 FROM driver_ops.drivers r
                WHERE d.driver_id = r.id
                  AND r.tenant_id = $1
                  AND d.shipment_id = $2
                  AND d.task_type = 'delivery'
                  AND d.status IN ('pending', 'in_progress')
                  AND EXISTS (SELECT 1 FROM driver_ops.partner_stores s
                               WHERE s.tenant_id = $1 AND s.status = 'active')
                  AND EXISTS (SELECT 1 FROM driver_ops.hub_inbound_scans h
                                JOIN driver_ops.tasks p
                                  ON p.shipment_id = d.shipment_id AND p.route_id = d.route_id
                                 AND p.driver_id = d.driver_id AND p.task_type = 'pickup'
                                 AND p.status = 'completed'
                               WHERE h.tenant_id = $1 AND h.shipment_id = $2
                                 AND d.created_at < h.scanned_at AND p.created_at < h.scanned_at)
            RETURNING d.id, r.user_id, d.tracking_number"#,
        )
        .bind(tenant_id)
        .bind(shipment_id)
        .fetch_all(&mut *tx)
        .await?;

        if let Some((task_id, _, _)) = rows.first() {
            let fee: Option<(i64, String)> = sqlx::query_as(
                r#"SELECT amount_cents, currency FROM driver_ops.hub_drop_fees
                    WHERE tenant_id = $1 AND effective_from <= NOW()
                    ORDER BY effective_from DESC, created_at DESC
                    LIMIT 1"#,
            )
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            match fee {
                Some((cents, currency)) => {
                    sqlx::query(
                        r#"UPDATE driver_ops.tasks
                              SET hub_drop_fee_cents = $3, hub_drop_fee_currency = $4
                            WHERE id = $1
                              AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                                               WHERE t.shipment_id = $2 AND t.hub_drop_fee_cents IS NOT NULL)"#,
                    )
                    .bind(task_id)
                    .bind(shipment_id)
                    .bind(cents)
                    .bind(currency)
                    .execute(&mut *tx)
                    .await?;
                }
                None => tracing::warn!(%tenant_id, %shipment_id, "hub drop: no pickup fee is set - none paid"),
            }
        }
        tx.commit().await?;

        Ok(rows
            .into_iter()
            .map(|(task_id, driver_user_id, tracking_number)| HandedTask { task_id, driver_user_id, tracking_number })
            .collect())
    }

    /// The fee in force now.
    pub async fn current_fee(&self, tenant_id: Uuid) -> anyhow::Result<Option<HubDropFee>> {
        Ok(sqlx::query_as(
            r#"SELECT amount_cents, currency, effective_from FROM driver_ops.hub_drop_fees
                WHERE tenant_id = $1 AND effective_from <= NOW()
                ORDER BY effective_from DESC, created_at DESC
                LIMIT 1"#,
        )
        .bind(tenant_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn add_fee(
        &self,
        tenant_id: Uuid,
        amount_cents: i64,
        currency: &str,
        effective_from: Option<DateTime<Utc>>,
        created_by: Uuid,
    ) -> anyhow::Result<HubDropFee> {
        Ok(sqlx::query_as(
            r#"INSERT INTO driver_ops.hub_drop_fees (tenant_id, amount_cents, currency, effective_from, created_by)
               VALUES ($1, $2, $3, COALESCE($4, NOW()), $5)
               RETURNING amount_cents, currency, effective_from"#,
        )
        .bind(tenant_id)
        .bind(amount_cents)
        .bind(currency)
        .bind(effective_from)
        .bind(created_by)
        .fetch_one(&self.pool)
        .await?)
    }
}
