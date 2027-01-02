use std::time::Duration;

use async_trait::async_trait;
use logisticos_errors::{AppError, AppResult};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::domain::{
    entities::{IncomingOrder, OpenOrder, Platform},
    repositories::{OrderInbox, LEASE},
};

pub struct PgOrderInbox {
    pool: PgPool,
}

impl PgOrderInbox {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn claimed(r: &sqlx::postgres::PgRow) -> Option<IncomingOrder> {
    let platform: String = r.get("platform");
    Some(IncomingOrder {
        id:                r.get("id"),
        tenant_id:         r.get("tenant_id"),
        platform:          Platform::from_str(&platform)?,
        shop:              r.get("shop"),
        external_order_id: r.get("external_order_id"),
        order_number:      r.get("order_number"),
        payload:           r.get("payload"),
        attempts:          r.get("attempts"),
    })
}

#[async_trait]
impl OrderInbox for PgOrderInbox {
    async fn store(&self, order: &IncomingOrder) -> AppResult<bool> {
        let done = sqlx::query(
            "INSERT INTO connectors.incoming_orders
                 (id, tenant_id, platform, shop, external_order_id, order_number,
                  payload, attempts, next_attempt_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW() + make_interval(secs => $9))
             ON CONFLICT (tenant_id, platform, shop, external_order_id) DO NOTHING",
        )
        .bind(order.id)
        .bind(order.tenant_id)
        .bind(order.platform.as_str())
        .bind(&order.shop)
        .bind(&order.external_order_id)
        .bind(&order.order_number)
        .bind(&order.payload)
        .bind(order.attempts)
        .bind(LEASE.as_secs_f64())
        .execute(&self.pool)
        .await
        .map_err(AppError::Database)?;
        Ok(done.rows_affected() > 0)
    }

    async fn claim_due(&self, limit: i64) -> AppResult<Vec<IncomingOrder>> {
        let rows = sqlx::query(
            "UPDATE connectors.incoming_orders o
                SET attempts = o.attempts + 1,
                    next_attempt_at = NOW() + make_interval(secs => $2),
                    updated_at = NOW()
               FROM (SELECT id FROM connectors.incoming_orders
                      WHERE status = 'waiting' AND next_attempt_at <= NOW()
                      ORDER BY next_attempt_at
                      LIMIT $1
                        FOR UPDATE SKIP LOCKED) due
              WHERE o.id = due.id
          RETURNING o.id, o.tenant_id, o.platform, o.shop, o.external_order_id,
                    o.order_number, o.payload, o.attempts",
        )
        .bind(limit)
        .bind(LEASE.as_secs_f64())
        .fetch_all(&self.pool)
        .await
        .map_err(AppError::Database)?;
        Ok(rows.iter().filter_map(claimed).collect())
    }

    async fn booked(&self, id: Uuid, awb: &str) -> AppResult<()> {
        sqlx::query(
            "UPDATE connectors.incoming_orders
                SET status = 'booked', awb = $2, payload = NULL, reason = NULL, updated_at = NOW()
              WHERE id = $1",
        )
        .bind(id)
        .bind(awb)
        .execute(&self.pool)
        .await
        .map_err(AppError::Database)?;
        Ok(())
    }

    async fn try_later(&self, id: Uuid, reason: &str, after: Duration) -> AppResult<()> {
        sqlx::query(
            "UPDATE connectors.incoming_orders
                SET reason = $2, next_attempt_at = NOW() + make_interval(secs => $3), updated_at = NOW()
              WHERE id = $1 AND status = 'waiting'",
        )
        .bind(id)
        .bind(reason)
        .bind(after.as_secs_f64())
        .execute(&self.pool)
        .await
        .map_err(AppError::Database)?;
        Ok(())
    }

    async fn needs_attention(&self, id: Uuid, reason: &str) -> AppResult<()> {
        sqlx::query(
            "UPDATE connectors.incoming_orders
                SET status = 'needs_attention', reason = $2, updated_at = NOW()
              WHERE id = $1 AND status = 'waiting'",
        )
        .bind(id)
        .bind(reason)
        .execute(&self.pool)
        .await
        .map_err(AppError::Database)?;
        Ok(())
    }

    async fn open_orders(&self, tenant_id: Uuid) -> AppResult<Vec<OpenOrder>> {
        let rows = sqlx::query(
            "SELECT id, platform, order_number, status, reason, attempts, next_attempt_at, received_at
               FROM connectors.incoming_orders
              WHERE tenant_id = $1 AND status IN ('waiting', 'needs_attention')
              ORDER BY received_at DESC
              LIMIT 200",
        )
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(AppError::Database)?;
        Ok(rows
            .iter()
            .map(|r| OpenOrder {
                id:              r.get("id"),
                platform:        r.get("platform"),
                order_number:    r.get("order_number"),
                status:          r.get("status"),
                reason:          r.get("reason"),
                attempts:        r.get("attempts"),
                next_attempt_at: r.get("next_attempt_at"),
                received_at:     r.get("received_at"),
            })
            .collect())
    }

    async fn retry(&self, tenant_id: Uuid, id: Uuid) -> AppResult<bool> {
        let done = sqlx::query(
            "UPDATE connectors.incoming_orders
                SET status = 'waiting', attempts = 0, next_attempt_at = NOW(), updated_at = NOW()
              WHERE id = $2 AND tenant_id = $1 AND status = 'needs_attention'",
        )
        .bind(tenant_id)
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(AppError::Database)?;
        Ok(done.rows_affected() > 0)
    }

    async fn dismiss(&self, tenant_id: Uuid, id: Uuid) -> AppResult<bool> {
        let done = sqlx::query(
            "UPDATE connectors.incoming_orders
                SET status = 'dismissed', payload = NULL, reason = NULL, updated_at = NOW()
              WHERE id = $2 AND tenant_id = $1 AND status = 'needs_attention'",
        )
        .bind(tenant_id)
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(AppError::Database)?;
        Ok(done.rows_affected() > 0)
    }
}
