use async_trait::async_trait;
use sqlx::PgPool;
use logisticos_types::{TenantId, SubscriptionTier};
use crate::domain::{
    entities::{CompanyState, Standing, Tenant, TenantStatus},
    repositories::{SubmitOutcome, TenantRepository},
};

pub struct PgTenantRepository {
    pool: PgPool,
}

impl PgTenantRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

pub(crate) fn tier_name(tier: SubscriptionTier) -> String {
    format!("{tier:?}").to_lowercase()
}

/// An unknown word reads as `active`, the column's default.
pub(crate) fn status_of(s: &str) -> TenantStatus {
    TenantStatus::parse(s).unwrap_or(TenantStatus::Active)
}

#[derive(sqlx::FromRow)]
struct StandingRow {
    is_active:        bool,
    status:           String,
    review:           Option<String>,
    review_note:      Option<String>,
    restricted:       bool,
    restriction_note: Option<String>,
    trial_ends_at:    Option<chrono::DateTime<chrono::Utc>>,
}

/// Database row shape — maps directly from sqlx query
#[derive(sqlx::FromRow)]
struct TenantRow {
    id:                uuid::Uuid,
    name:              String,
    slug:              String,
    subscription_tier: String,
    is_active:         bool,
    status:            String,
    owner_email:       String,
    currency:          Option<String>,
    region:            Option<String>,
    created_at:        chrono::DateTime<chrono::Utc>,
    updated_at:        chrono::DateTime<chrono::Utc>,
}

impl From<TenantRow> for Tenant {
    fn from(r: TenantRow) -> Self {
        Tenant {
            id: TenantId::from_uuid(r.id),
            name: r.name,
            slug: r.slug,
            subscription_tier: match r.subscription_tier.as_str() {
                "growth"     => SubscriptionTier::Growth,
                "business"   => SubscriptionTier::Business,
                "enterprise" => SubscriptionTier::Enterprise,
                _            => SubscriptionTier::Starter,
            },
            is_active: r.is_active,
            status: status_of(&r.status),
            owner_email: r.owner_email,
            currency: r.currency,
            region: r.region,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[async_trait]
impl TenantRepository for PgTenantRepository {
    async fn find_by_id(&self, id: &TenantId) -> anyhow::Result<Option<Tenant>> {
        let row = sqlx::query_as::<_, TenantRow>(
            "SELECT id, name, slug, subscription_tier, is_active, status::text AS status,
                    owner_email, currency, region, created_at, updated_at
             FROM identity.tenants WHERE id = $1"
        )
        .bind(id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Tenant::from))
    }

    async fn find_by_slug(&self, slug: &str) -> anyhow::Result<Option<Tenant>> {
        let row = sqlx::query_as::<_, TenantRow>(
            "SELECT id, name, slug, subscription_tier, is_active, status::text AS status,
                    owner_email, currency, region, created_at, updated_at
             FROM identity.tenants WHERE slug = $1"
        )
        .bind(slug)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Tenant::from))
    }

    async fn save(&self, tenant: &Tenant) -> anyhow::Result<()> {
        let tier = tier_name(tenant.subscription_tier);
        sqlx::query(
            r#"INSERT INTO identity.tenants
                   (id, name, slug, subscription_tier, is_active, status, owner_email,
                    currency, region, created_at, updated_at)
               VALUES ($1, $2, $3, $4, $5, $6::identity.tenant_status, $7, $8, $9, $10, $11)
               ON CONFLICT (id) DO UPDATE SET
                   name              = EXCLUDED.name,
                   slug              = EXCLUDED.slug,
                   currency          = EXCLUDED.currency,
                   region            = EXCLUDED.region,
                   updated_at        = EXCLUDED.updated_at"#
        )
        .bind(tenant.id.inner())
        .bind(&tenant.name)
        .bind(&tenant.slug)
        .bind(tier)
        .bind(tenant.is_active)
        .bind(tenant.status.as_str())
        .bind(&tenant.owner_email)
        .bind(&tenant.currency)
        .bind(&tenant.region)
        .bind(tenant.created_at)
        .bind(tenant.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn standing(&self, id: &TenantId) -> anyhow::Result<Option<Standing>> {
        let row = sqlx::query_as::<_, StandingRow>(
            "SELECT is_active, status::text AS status, review, review_note,
                    restricted_at IS NOT NULL AS restricted, restriction_note, trial_ends_at
             FROM identity.tenants WHERE id = $1",
        )
        .bind(id.inner())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Standing {
            state: CompanyState::of(r.is_active, status_of(&r.status), r.review.as_deref(), r.restricted),
            review_note: r.review_note,
            restriction_note: r.restriction_note,
            trial_ends_at: r.trial_ends_at,
        }))
    }

    async fn submit(
        &self,
        id: &TenantId,
        name: &str,
        currency: &str,
        region: &str,
    ) -> anyhow::Result<SubmitOutcome> {
        let mut tx = self.pool.begin().await?;
        // The lock makes a second request wait and then see what this one did.
        let (is_active, status, review): (bool, String, Option<String>) = sqlx::query_as(
            "SELECT is_active, status::text, review FROM identity.tenants WHERE id = $1 FOR UPDATE",
        )
        .bind(id.inner())
        .fetch_one(&mut *tx)
        .await?;

        let state = CompanyState::of(is_active, status_of(&status), review.as_deref(), false);
        let review_on: bool =
            sqlx::query_scalar("SELECT review_new_companies FROM identity.platform_settings")
                .fetch_one(&mut *tx)
                .await?;

        let outcome = SubmitOutcome::of(state, review_on);
        let change = match outcome {
            SubmitOutcome::Sent => ", review = 'waiting', review_note = NULL, submitted_at = now()",
            SubmitOutcome::Activated => ", status = 'active', review = NULL, review_note = NULL",
            SubmitOutcome::Updated => "",
            SubmitOutcome::AlreadySent | SubmitOutcome::Closed => return Ok(outcome),
        };
        sqlx::query(&format!(
            "UPDATE identity.tenants SET name = $2, currency = $3, region = $4, updated_at = now(){change}
             WHERE id = $1"
        ))
        .bind(id.inner())
        .bind(name)
        .bind(currency)
        .bind(region)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(outcome)
    }

    async fn set_tier(&self, id: &TenantId, tier: SubscriptionTier) -> anyhow::Result<()> {
        sqlx::query("UPDATE identity.tenants SET subscription_tier = $2, updated_at = now() WHERE id = $1")
            .bind(id.inner())
            .bind(tier_name(tier))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn rename(&self, id: &TenantId, name: Option<&str>) -> anyhow::Result<bool> {
        // The condition is checked again on the locked row, so a `submit` that
        // gets there first is seen.
        let done = sqlx::query(
            "UPDATE identity.tenants SET name = COALESCE($2, name), updated_at = now()
             WHERE id = $1
               AND (review IS DISTINCT FROM 'waiting' OR status <> 'draft' OR NOT is_active)",
        )
        .bind(id.inner())
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    async fn vendor_signup_enabled(&self, id: &TenantId) -> anyhow::Result<bool> {
        let enabled: Option<bool> =
            sqlx::query_scalar("SELECT vendor_signup_enabled FROM identity.tenants WHERE id = $1")
                .bind(id.inner())
                .fetch_optional(&self.pool)
                .await?;
        Ok(enabled.unwrap_or(false))
    }

    async fn set_vendor_signup_enabled(&self, id: &TenantId, enabled: bool) -> anyhow::Result<()> {
        sqlx::query("UPDATE identity.tenants SET vendor_signup_enabled = $2, updated_at = now() WHERE id = $1")
            .bind(id.inner())
            .bind(enabled)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn slug_exists(&self, slug: &str) -> anyhow::Result<bool> {
        let row = sqlx::query("SELECT 1 AS exists FROM identity.tenants WHERE slug = $1")
            .bind(slug)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.is_some())
    }
}
