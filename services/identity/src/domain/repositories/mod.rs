use async_trait::async_trait;
use chrono::{DateTime, Utc};
use logisticos_types::{TenantId, UserId};
use crate::domain::entities::{Tenant, User, ApiKey, AuthIdentity, AuthProvider, PickupAddress, Branding, PricingFeature, PartnerMembership, NewPartnerMembership};

/// What `PartnerMembershipRepository::upsert_active` found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpsertOutcome {
    /// The user now has this active membership, newly created or already there.
    Active(PartnerMembership),
    /// A membership for this partner exists but is suspended. Returned as it is:
    /// a retried approval must not undo a suspension.
    Suspended(PartnerMembership),
    /// The user already acts for a different partner (its carrier id).
    ConflictsWith(uuid::Uuid),
}

/// What a user's memberships say about their partner binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartnerBinding {
    /// No membership rows at all: not a partner's person.
    Unbound,
    /// An active membership for this carrier.
    Active(uuid::Uuid),
    /// Membership rows exist but none is active. Must not be treated as
    /// `Unbound`: that would turn a suspension into wider access.
    SuspendedOnly,
}

#[async_trait]
pub trait PartnerMembershipRepository: Send + Sync {
    /// The user's binding across all of their membership rows.
    async fn binding(&self, tenant_id: uuid::Uuid, user_id: uuid::Uuid) -> anyhow::Result<PartnerBinding>;
    /// The user's active membership, if any. At most one can exist.
    async fn find_active(&self, tenant_id: uuid::Uuid, user_id: uuid::Uuid) -> anyhow::Result<Option<PartnerMembership>>;
    /// Create the membership if it does not exist. Idempotent on
    /// `(tenant_id, user_id, carrier_id)` and never reactivates a suspended row.
    async fn upsert_active(&self, new: &NewPartnerMembership) -> anyhow::Result<UpsertOutcome>;
}

#[async_trait]
pub trait TenantRepository: Send + Sync {
    async fn find_by_id(&self, id: &TenantId) -> anyhow::Result<Option<Tenant>>;
    async fn find_by_slug(&self, slug: &str) -> anyhow::Result<Option<Tenant>>;
    async fn save(&self, tenant: &Tenant) -> anyhow::Result<()>;
    async fn slug_exists(&self, slug: &str) -> anyhow::Result<bool>;
}

#[async_trait]
pub trait BrandingRepository: Send + Sync {
    /// Load the persisted branding row for a tenant, if any.
    async fn find_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Option<Branding>>;
    /// Resolve branding by tenant slug (subdomain → tenant). Joins on
    /// `identity.tenants.slug`. Returns `None` when the slug is unknown or the
    /// tenant has no branding row.
    async fn find_by_slug(&self, slug: &str) -> anyhow::Result<Option<Branding>>;
    /// Resolve branding by a verified custom domain (custom-domain phase).
    async fn find_by_custom_domain(&self, host: &str) -> anyhow::Result<Option<Branding>>;
    /// Insert or update the tenant's branding row.
    async fn upsert(&self, branding: &Branding) -> anyhow::Result<()>;
}

#[async_trait]
pub trait UserRepository: Send + Sync {
    async fn find_by_id(&self, id: &UserId) -> anyhow::Result<Option<User>>;
    async fn find_by_email(&self, tenant_id: &TenantId, email: &str) -> anyhow::Result<Option<User>>;
    /// Cross-tenant email lookup — used by `exchange_firebase` to link an invited
    /// admin/partner user's Firebase UID to their pre-provisioned identity row.
    /// Returns the most-recently-created match (by `created_at DESC LIMIT 1`).
    async fn find_by_email_global(&self, email: &str) -> anyhow::Result<Option<User>>;
    /// Look up a user by their E.164-normalised phone number within a tenant.
    /// Used by `otp_verify` to resolve a pre-registered driver without relying
    /// on the synthetic-email fallback.
    async fn find_by_phone(&self, tenant_id: &TenantId, phone: &str) -> anyhow::Result<Option<User>>;
    /// The password hash is written for a new user only: see `set_password`.
    async fn save(&self, user: &User) -> anyhow::Result<()>;
    async fn list_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<User>>;
    /// The only way to change an existing password. Also ends every sign-in
    /// made before it. `save` touches neither, so a stale copy cannot undo it.
    async fn set_password(&self, id: &UserId, password_hash: &str) -> anyhow::Result<()>;
    /// Note a password sign-in. `false`, with nothing written, if the account
    /// is deactivated or its password is no longer the one that was checked.
    async fn record_login(&self, id: &UserId, verified_hash: &str, at: DateTime<Utc>) -> anyhow::Result<bool>;
    /// Refresh tokens issued before this are refused. `None`: nothing was ended.
    async fn sessions_valid_from(&self, id: &UserId) -> anyhow::Result<Option<DateTime<Utc>>>;
}

#[async_trait]
pub trait ApiKeyRepository: Send + Sync {
    async fn find_by_hash(&self, key_hash: &str) -> anyhow::Result<Option<ApiKey>>;
    async fn save(&self, key: &ApiKey) -> anyhow::Result<()>;
    async fn list_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<ApiKey>>;
    async fn revoke(&self, id: &logisticos_types::ApiKeyId) -> anyhow::Result<()>;
}

#[async_trait]
pub trait PickupAddressRepository: Send + Sync {
    async fn list_by_user(&self, user_id: &UserId) -> anyhow::Result<Vec<PickupAddress>>;
    async fn find_by_id(&self, id: uuid::Uuid) -> anyhow::Result<Option<PickupAddress>>;
    async fn insert(&self, addr: &PickupAddress) -> anyhow::Result<()>;
    async fn delete(&self, id: uuid::Uuid, user_id: &UserId) -> anyhow::Result<()>;
    /// Atomically sets one address as default and clears all others for the user.
    async fn set_default(&self, id: uuid::Uuid, user_id: &UserId) -> anyhow::Result<()>;
}

#[async_trait]
pub trait PricingFeatureRepository: Send + Sync {
    /// All features, ordered by sort_order.
    async fn list_all(&self) -> anyhow::Result<Vec<PricingFeature>>;
    /// Only features whose enabled_tiers array contains the given tier slug.
    async fn list_for_tier(&self, tier: &str) -> anyhow::Result<Vec<PricingFeature>>;
    /// Replace the enabled_tiers for a specific feature key.
    async fn set_enabled_tiers(&self, feature_key: &str, tiers: &[String]) -> anyhow::Result<()>;
}

#[async_trait]
pub trait AuthIdentityRepository: Send + Sync {
    async fn find_by_provider_subject(
        &self,
        provider: AuthProvider,
        subject: &str,
    ) -> anyhow::Result<Option<AuthIdentity>>;

    async fn list_for_user(&self, user_id: &UserId) -> anyhow::Result<Vec<AuthIdentity>>;

    async fn insert(&self, identity: &AuthIdentity) -> anyhow::Result<()>;
}
