//! Makes a driver a partner's (a store's) rider.

use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkOutcome {
    /// Linked now, or already this partner's.
    Linked,
    NotFound,
    OtherPartner,
    Busy,
}

#[derive(Clone)]
pub struct PgPartnerLinks {
    pool: PgPool,
}

impl PgPartnerLinks {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// One conditional UPDATE, so two partners cannot both take a driver and
    /// no other column is rewritten. Open work is read from the tasks:
    /// `drivers.active_route_id` is never set.
    pub async fn link(&self, tenant_id: Uuid, user_id: Uuid, carrier_id: Uuid) -> anyhow::Result<LinkOutcome> {
        let mut tx = self.pool.begin().await?;
        let linked = sqlx::query(
            r#"UPDATE driver_ops.drivers d
                  SET carrier_id = $3, updated_at = NOW()
                WHERE d.tenant_id = $1 AND d.user_id = $2 AND d.is_active AND d.carrier_id IS NULL
                  AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                                   WHERE t.driver_id = d.id AND t.status IN ('pending', 'in_progress'))"#,
        )
        .bind(tenant_id)
        .bind(user_id)
        .bind(carrier_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();

        let outcome = if linked == 1 {
            LinkOutcome::Linked
        } else {
            let current: Option<Option<Uuid>> = sqlx::query_scalar(
                "SELECT carrier_id FROM driver_ops.drivers
                  WHERE tenant_id = $1 AND user_id = $2 AND is_active",
            )
            .bind(tenant_id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
            match current {
                None => LinkOutcome::NotFound,
                Some(Some(c)) if c == carrier_id => LinkOutcome::Linked,
                Some(Some(_)) => LinkOutcome::OtherPartner,
                Some(None) => LinkOutcome::Busy,
            }
        };
        tx.commit().await?;
        Ok(outcome)
    }
}
