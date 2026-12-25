//! Saved box rate cards. Append-only: the highest version is the current one.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{types::Json, PgPool};
use uuid::Uuid;

use crate::domain::box_rates::BoxRates;

#[derive(Debug, Clone)]
pub struct StoredBoxRates {
    pub version:  i32,
    pub rates:    BoxRates,
    pub saved_at: DateTime<Utc>,
}

#[async_trait]
pub trait BoxRateRepository: Send + Sync {
    async fn latest(&self, tenant_id: Uuid, carrier_id: Uuid) -> anyhow::Result<Option<StoredBoxRates>>;

    /// Stores version `expected + 1` (`expected` is 0 for a first save).
    /// `None` when `expected` is not the current version; nothing is written.
    async fn append(
        &self,
        tenant_id: Uuid,
        carrier_id: Uuid,
        expected: i32,
        rates: &BoxRates,
        saved_by: Uuid,
    ) -> anyhow::Result<Option<StoredBoxRates>>;
}

pub struct PgBoxRateRepository {
    pool: PgPool,
}

impl PgBoxRateRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[async_trait]
impl BoxRateRepository for PgBoxRateRepository {
    async fn latest(&self, tenant_id: Uuid, carrier_id: Uuid) -> anyhow::Result<Option<StoredBoxRates>> {
        let row: Option<(i32, Json<BoxRates>, DateTime<Utc>)> = sqlx::query_as(
            "SELECT version, rates, created_at FROM carrier.box_rate_cards
             WHERE tenant_id = $1 AND carrier_id = $2
             ORDER BY version DESC LIMIT 1",
        )
        .bind(tenant_id)
        .bind(carrier_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(version, Json(rates), saved_at)| StoredBoxRates { version, rates, saved_at }))
    }

    async fn append(
        &self,
        tenant_id: Uuid,
        carrier_id: Uuid,
        expected: i32,
        rates: &BoxRates,
        saved_by: Uuid,
    ) -> anyhow::Result<Option<StoredBoxRates>> {
        let current: i32 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(version), 0) FROM carrier.box_rate_cards
             WHERE tenant_id = $1 AND carrier_id = $2",
        )
        .bind(tenant_id)
        .bind(carrier_id)
        .fetch_one(&self.pool)
        .await?;
        if current != expected {
            return Ok(None);
        }

        // Two saves can both pass the check above; UNIQUE (carrier_id, version)
        // lets only one of them in.
        let version = current + 1;
        let inserted: Result<DateTime<Utc>, sqlx::Error> = sqlx::query_scalar(
            "INSERT INTO carrier.box_rate_cards (id, tenant_id, carrier_id, version, rates, created_by)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING created_at",
        )
        .bind(Uuid::new_v4())
        .bind(tenant_id)
        .bind(carrier_id)
        .bind(version)
        .bind(Json(rates))
        .bind(saved_by)
        .fetch_one(&self.pool)
        .await;

        match inserted {
            Ok(saved_at) => Ok(Some(StoredBoxRates { version, rates: rates.clone(), saved_at })),
            Err(e) if e.as_database_error().is_some_and(|d| d.is_unique_violation()) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}
