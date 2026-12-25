//! Saved box rate cards. Append-only: the highest version is the current one.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{types::Json, PgPool};
use uuid::Uuid;

use super::NOT_A_STORE;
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

    /// `(carrier id, carrier name, latest card)` of every active partner of the
    /// tenant that has saved one. A card that cannot be read is left out; it is
    /// an error when none can, so that it does not look like no rates at all.
    async fn latest_for_tenant(&self, tenant_id: Uuid) -> anyhow::Result<Vec<(Uuid, String, StoredBoxRates)>>;

    /// `(carrier name, card)` of one saved version, for an active partner of
    /// the tenant only.
    async fn active_version(
        &self,
        tenant_id: Uuid,
        carrier_id: Uuid,
        version: i32,
    ) -> anyhow::Result<Option<(String, StoredBoxRates)>>;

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

    async fn latest_for_tenant(&self, tenant_id: Uuid) -> anyhow::Result<Vec<(Uuid, String, StoredBoxRates)>> {
        let rows: Vec<(Uuid, String, i32, Json<serde_json::Value>, DateTime<Utc>)> = sqlx::query_as(&format!(
            "SELECT DISTINCT ON (carriers.id) carriers.id, carriers.name, card.version, card.rates, card.created_at
             FROM carrier.carriers
             JOIN carrier.box_rate_cards card
               ON card.carrier_id = carriers.id AND card.tenant_id = carriers.tenant_id
             WHERE carriers.tenant_id = $1 AND carriers.status = 'active' AND {NOT_A_STORE}
             ORDER BY carriers.id, card.version DESC"
        ))
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await?;

        let saved = rows.len();
        let cards: Vec<_> = rows
            .into_iter()
            .filter_map(|(carrier_id, name, version, Json(rates), saved_at)| {
                match serde_json::from_value(rates) {
                    Ok(rates) => Some((carrier_id, name, StoredBoxRates { version, rates, saved_at })),
                    Err(e) => {
                        tracing::warn!(%tenant_id, %carrier_id, version, error = %e, "box rate card cannot be read");
                        None
                    }
                }
            })
            .collect();
        anyhow::ensure!(saved == 0 || !cards.is_empty(), "no saved box rate card can be read");
        Ok(cards)
    }

    async fn active_version(
        &self,
        tenant_id: Uuid,
        carrier_id: Uuid,
        version: i32,
    ) -> anyhow::Result<Option<(String, StoredBoxRates)>> {
        let row: Option<(String, Json<BoxRates>, DateTime<Utc>)> = sqlx::query_as(&format!(
            "SELECT carriers.name, card.rates, card.created_at
             FROM carrier.carriers
             JOIN carrier.box_rate_cards card
               ON card.carrier_id = carriers.id AND card.tenant_id = carriers.tenant_id
             WHERE carriers.tenant_id = $1 AND carriers.id = $2 AND card.version = $3
               AND carriers.status = 'active' AND {NOT_A_STORE}"
        ))
        .bind(tenant_id)
        .bind(carrier_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(name, Json(rates), saved_at)| (name, StoredBoxRates { version, rates, saved_at })))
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
