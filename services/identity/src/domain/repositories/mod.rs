use async_trait::async_trait;
use chrono::{DateTime, Utc};
use logisticos_types::{TenantId, UserId};
use crate::domain::entities::{is_store_user, mixes_store_and_other_roles, Tenant, User, ApiKey, AuthIdentity, AuthProvider, PickupAddress, Branding, PricingFeature, PartnerMembership, NewPartnerMembership};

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

/// What became of an invite.
#[derive(Debug)]
pub enum InviteOutcome {
    Created,
    /// The same store invite repeated; the account is left as it is.
    AlreadyInvited(Box<User>),
    /// A store login is involved and the address is not free.
    EmailTaken,
}

/// What became of a role change.
#[derive(Debug)]
pub enum RoleChange {
    Changed(Box<User>),
    NotFound,
    MixedRoles,
    EmailTaken,
}

/// Decide an invite given everyone already on that address, in any tenant.
/// `claimed` says a store login there has signed in; until then it is only a
/// pending invite and refuses nobody else. `None` means the user can be created.
pub fn invite_conflict(new: &User, holders: &[User], claimed: bool) -> Option<InviteOutcome> {
    if !is_store_user(&new.roles) {
        return claimed.then_some(InviteOutcome::EmailTaken);
    }
    match holders {
        [] => None,
        [h] if h.tenant_id == new.tenant_id
            && is_store_user(&h.roles)
            && new.roles.iter().all(|r| h.roles.contains(r)) =>
        {
            Some(InviteOutcome::AlreadyInvited(Box::new(h.clone())))
        }
        _ => Some(InviteOutcome::EmailTaken),
    }
}

/// Grant or take away one role. Taking away is always allowed, so a mixed
/// account can be cleaned up.
pub fn apply_role_change(mut user: User, role: &str, assign: bool, email_is_shared: bool) -> RoleChange {
    if !assign {
        user.revoke_role(role);
        return RoleChange::Changed(Box::new(user));
    }
    let was_store = is_store_user(&user.roles);
    user.assign_role(role);
    if mixes_store_and_other_roles(&user.roles) {
        RoleChange::MixedRoles
    } else if !was_store && is_store_user(&user.roles) && email_is_shared {
        RoleChange::EmailTaken
    } else {
        RoleChange::Changed(Box::new(user))
    }
}

/// What `PartnerMembershipRepository::reactivate` found or did. Only `Active`
/// wrote anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reactivation {
    /// No suspended membership of this partner: link as usual.
    NotSuspended,
    Active(PartnerMembership),
    ConflictsWith(uuid::Uuid),
    LacksRole,
    MixedRoles,
    EmailTaken,
}

#[async_trait]
pub trait PartnerMembershipRepository: Send + Sync {
    /// The user's binding across all of their membership rows.
    async fn binding(&self, tenant_id: uuid::Uuid, user_id: uuid::Uuid) -> anyhow::Result<PartnerBinding>;
    /// Suspends the membership of exactly this partner. Unless another one is
    /// active, also takes the store roles and ends earlier sign-ins. `false`
    /// when there is no membership of this partner.
    async fn remove_member(&self, _tenant_id: uuid::Uuid, _user_id: uuid::Uuid, _carrier_id: uuid::Uuid) -> anyhow::Result<bool> {
        anyhow::bail!("removing members is not supported here")
    }
    /// Bring back a suspended membership of exactly this partner, giving back
    /// the store role it records if that was taken. Never gives `driver`, and
    /// does not revive earlier sign-ins.
    async fn reactivate(&self, _new: &NewPartnerMembership) -> anyhow::Result<Reactivation> {
        Ok(Reactivation::NotSuspended)
    }
    /// The user's active membership, if any. At most one can exist.
    async fn find_active(&self, tenant_id: uuid::Uuid, user_id: uuid::Uuid) -> anyhow::Result<Option<PartnerMembership>>;
    /// The membership that describes the user now: the active one, else the
    /// newest suspended one.
    async fn current(&self, tenant_id: uuid::Uuid, user_id: uuid::Uuid) -> anyhow::Result<Option<PartnerMembership>> {
        self.find_active(tenant_id, user_id).await
    }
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

    // The three below have plain defaults; the database versions are atomic and
    // match the address without regard to case.

    /// The store login on this address, in whichever tenant.
    async fn find_store_user_by_email(&self, email: &str) -> anyhow::Result<Option<User>> {
        Ok(self.find_by_email_global(email).await?.filter(|u| is_store_user(&u.roles)))
    }

    /// The newest account on this address that is not a store login.
    async fn find_non_store_user_by_email(&self, email: &str) -> anyhow::Result<Option<User>> {
        Ok(self.find_by_email_global(email).await?.filter(|u| !is_store_user(&u.roles)))
    }

    /// Create an invited user unless `invite_conflict` refuses it.
    async fn insert_invited(&self, user: &User) -> anyhow::Result<InviteOutcome> {
        let holders: Vec<User> = self.find_by_email_global(&user.email).await?.into_iter().collect();
        let claimed = holders.iter().any(|h| is_store_user(&h.roles));
        if let Some(refused) = invite_conflict(user, &holders, claimed) {
            return Ok(refused);
        }
        self.save(user).await?;
        Ok(InviteOutcome::Created)
    }

    /// Apply `apply_role_change` to a user of this tenant and store the result.
    async fn change_role(&self, tenant_id: &TenantId, id: &UserId, role: &str, assign: bool) -> anyhow::Result<RoleChange> {
        let Some(user) = self.find_by_id(id).await?.filter(|u| &u.tenant_id == tenant_id) else {
            return Ok(RoleChange::NotFound);
        };
        let shared = self.find_by_email_global(&user.email).await?.is_some_and(|o| o.id != user.id);
        let change = apply_role_change(user, role, assign, shared);
        if let RoleChange::Changed(u) = &change {
            self.save(u).await?;
        }
        Ok(change)
    }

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

    /// A store login's first sign-in, which makes `email` its own. Writes
    /// nothing and returns false if another kind of account holds it.
    async fn insert_claiming_address(&self, identity: &AuthIdentity, email: &str) -> anyhow::Result<bool> {
        let _ = email;
        self.insert(identity).await?;
        Ok(true)
    }
}
