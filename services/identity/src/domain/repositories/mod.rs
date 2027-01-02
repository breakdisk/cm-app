use async_trait::async_trait;
use chrono::{DateTime, Utc};
use logisticos_types::{SubscriptionTier, TenantId, UserId};
use crate::domain::entities::{is_store_user, mixes_store_and_other_roles, Tenant, User, ApiKey, AuthIdentity, AuthProvider, PickupAddress, Branding, PricingFeature, PartnerMembership, NewPartnerMembership, Invitation, CompanyState, Standing, PlatformStaff, is_admin, team_role, STAFF_ROLES, VENDOR_ROLE};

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

/// A change an office manager makes to a team member or vendor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamEdit {
    /// Replaces the staff roles; other roles are kept.
    Role(String),
    Active(bool),
}

/// Whom the caller manages: `users:manage` reaches staff, `vendors:manage`
/// switches vendors on and off.
#[derive(Debug, Clone, Copy)]
pub struct TeamReach {
    pub staff: bool,
    pub vendors: bool,
}

#[derive(Debug)]
pub enum TeamChange {
    Changed(Box<User>),
    /// No such user, or not one this change applies to.
    NotFound,
    /// It would leave the company without an active admin.
    LastAdmin,
}

/// Decide a team change. `other_admin` says another active admin remains.
pub fn apply_team_edit(mut user: User, edit: &TeamEdit, reach: TeamReach, other_admin: bool) -> TeamChange {
    let staff = reach.staff && team_role(&user.roles).is_some();
    let vendor = reach.vendors
        && matches!(edit, TeamEdit::Active(_))
        && user.roles.iter().any(|r| r == VENDOR_ROLE)
        && !user.roles.iter().any(|r| STAFF_ROLES.contains(&r.as_str()));
    if !staff && !vendor {
        return TeamChange::NotFound;
    }
    let drops_admin = match edit {
        TeamEdit::Role(role) => role != "tenant_admin",
        TeamEdit::Active(active) => !active,
    };
    if drops_admin && !other_admin && user.is_active && is_admin(&user.roles) {
        return TeamChange::LastAdmin;
    }
    match edit {
        TeamEdit::Role(role) => {
            user.roles.retain(|r| !STAFF_ROLES.contains(&r.as_str()));
            user.roles.push(role.clone());
        }
        TeamEdit::Active(active) => user.is_active = *active,
    }
    user.updated_at = Utc::now();
    TeamChange::Changed(Box::new(user))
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

/// What became of a new invitation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateOutcome {
    Created,
    /// This company already has a pending, unexpired one for the address.
    AlreadyInvited,
    /// An account already holds the address.
    EmailTaken,
}

/// What became of an attempt to join.
#[derive(Debug)]
pub enum AcceptOutcome {
    Joined(Box<User>),
    /// Not open, or not for this address.
    Gone,
    EmailTaken,
}

/// What became of a vendor signing up.
#[derive(Debug)]
pub enum VendorOutcome {
    /// Created and linked now, or by this same sign-in a moment ago.
    Joined(Box<User>),
    /// The company has taken as many as it does in an hour.
    Busy,
    EmailTaken,
}

/// "Pending" is neither accepted nor cancelled; it may have expired.
#[async_trait]
pub trait InvitationRepository: Send + Sync {
    /// Replaces an expired invitation of the same company and address.
    async fn create(&self, invitation: &Invitation) -> anyhow::Result<CreateOutcome>;
    /// One invitation of this company.
    async fn find(&self, tenant_id: uuid::Uuid, id: uuid::Uuid) -> anyhow::Result<Option<Invitation>>;
    async fn find_by_id(&self, id: uuid::Uuid) -> anyhow::Result<Option<Invitation>>;
    async fn find_by_token_hash(&self, token_hash: &str) -> anyhow::Result<Option<Invitation>>;
    /// The pending ones of a company, vendors' or staff's.
    async fn list_open(&self, tenant_id: uuid::Uuid, vendor: bool) -> anyhow::Result<Vec<Invitation>>;
    /// Those that can be accepted now, in every company.
    async fn open_for_email(&self, email: &str) -> anyhow::Result<Vec<Invitation>>;
    /// `None` when this company has no such pending invitation.
    async fn renew(
        &self,
        tenant_id: uuid::Uuid,
        id: uuid::Uuid,
        token_hash: &str,
        expires_at: DateTime<Utc>,
    ) -> anyhow::Result<Option<Invitation>>;
    async fn cancel(&self, tenant_id: uuid::Uuid, id: uuid::Uuid) -> anyhow::Result<bool>;
    /// Creates the user and the sign-in link and marks the invitation used, in
    /// one step. Company, role and address come from the invitation.
    async fn accept(
        &self,
        id: uuid::Uuid,
        email: &str,
        user: &User,
        identity: &AuthIdentity,
    ) -> anyhow::Result<AcceptOutcome>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// Waits for the platform's review.
    Sent,
    /// Active at once: never reviewed, and new companies are not reviewed.
    Activated,
    /// Already active; only the details changed.
    Updated,
    /// Already waiting; nothing changed.
    AlreadySent,
    /// Nothing changed.
    Closed,
}

impl SubmitOutcome {
    /// What sending the form does. `review_on` only matters for a plain draft.
    pub fn of(state: CompanyState, review_on: bool) -> Self {
        match state {
            CompanyState::Closed => Self::Closed,
            CompanyState::UnderReview => Self::AlreadySent,
            CompanyState::Active | CompanyState::Restricted => Self::Updated,
            // Once reviewed, a company is reviewed again.
            CompanyState::Rejected => Self::Sent,
            CompanyState::Draft if review_on => Self::Sent,
            CompanyState::Draft => Self::Activated,
        }
    }
}

#[async_trait]
pub trait TenantRepository: Send + Sync {
    async fn find_by_id(&self, id: &TenantId) -> anyhow::Result<Option<Tenant>>;
    async fn find_by_slug(&self, slug: &str) -> anyhow::Result<Option<Tenant>>;
    /// `is_active`, `status`, the tier and the owner address are written for a
    /// new company only: see `submit`, `rename` and `set_tier`.
    async fn save(&self, tenant: &Tenant) -> anyhow::Result<()>;
    async fn slug_exists(&self, slug: &str) -> anyhow::Result<bool>;
    async fn standing(&self, id: &TenantId) -> anyhow::Result<Option<Standing>>;
    /// The company's own application, or a later change of the same details.
    /// Atomic, so an application is sent once.
    async fn submit(
        &self,
        id: &TenantId,
        name: &str,
        currency: &str,
        region: &str,
    ) -> anyhow::Result<SubmitOutcome>;
    async fn set_tier(&self, id: &TenantId, tier: SubscriptionTier) -> anyhow::Result<()>;
    /// Writes the name, if one is given, and nothing else. `false`, with nothing
    /// written, while the company is under review. One step.
    async fn rename(&self, id: &TenantId, name: Option<&str>) -> anyhow::Result<bool>;
    /// Whether anyone may sign up as a vendor of this company. Kept apart from
    /// `Tenant`, so saving a company never changes it.
    async fn vendor_signup_enabled(&self, _id: &TenantId) -> anyhow::Result<bool> {
        Ok(false)
    }
    async fn set_vendor_signup_enabled(&self, _id: &TenantId, _enabled: bool) -> anyhow::Result<()> {
        anyhow::bail!("vendor sign-up is not supported here")
    }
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
    /// on the synthetic-email fallback. Confirmed numbers only.
    async fn find_by_phone(&self, tenant_id: &TenantId, phone: &str) -> anyhow::Result<Option<User>>;
    /// The password hash, the phone, the roles and `is_active` are written for a
    /// new user only: see `set_password`, `set_phone`, `change_role` and
    /// `edit_team_user`.
    async fn save(&self, user: &User) -> anyhow::Result<()>;
    /// Store a number its owner has just confirmed, or remove it. An account of
    /// the tenant that holds the number unconfirmed loses it. `false`, with
    /// nothing written, if another account has it confirmed.
    async fn set_phone(&self, id: &UserId, phone: Option<&str>) -> anyhow::Result<bool>;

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

    /// Whether any account, in any company, is on this address.
    async fn email_is_held(&self, email: &str) -> anyhow::Result<bool> {
        Ok(self.find_by_email_global(email).await?.is_some())
    }

    /// Create and link a vendor, unless the address is held or the company
    /// already has `limit` vendors created in the last hour.
    async fn insert_vendor(&self, _user: &User, _identity: &AuthIdentity, _limit: i64) -> anyhow::Result<VendorOutcome> {
        anyhow::bail!("vendor sign-up is not supported here")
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

    /// Apply `apply_team_edit` to a user of this tenant and store the result.
    /// Switching off also ends earlier sign-ins.
    async fn edit_team_user(
        &self,
        tenant_id: &TenantId,
        id: &UserId,
        edit: &TeamEdit,
        reach: TeamReach,
    ) -> anyhow::Result<TeamChange> {
        let users = self.list_by_tenant(tenant_id).await?;
        let other_admin = users.iter().any(|u| &u.id != id && u.is_active && is_admin(&u.roles));
        let Some(user) = users.into_iter().find(|u| &u.id == id) else {
            return Ok(TeamChange::NotFound);
        };
        let change = apply_team_edit(user, edit, reach, other_admin);
        if let TeamChange::Changed(u) = &change {
            self.save(u).await?;
        }
        Ok(change)
    }

    /// The users of this tenant who have a sign-in linked.
    async fn signed_in_ids(&self, _tenant_id: &TenantId) -> anyhow::Result<Vec<UserId>> {
        Ok(Vec::new())
    }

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
    async fn used_now(&self, id: &logisticos_types::ApiKeyId) -> anyhow::Result<()>;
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

#[async_trait]
pub trait PlatformStaffRepository: Send + Sync {
    /// `email` lower-cased and trimmed.
    async fn find_active_by_email(&self, email: &str) -> anyhow::Result<Option<PlatformStaff>>;
    async fn find_active(&self, id: uuid::Uuid) -> anyhow::Result<Option<PlatformStaff>>;
    /// Record a sign-in under this identity, linking it if none is linked yet.
    /// `false` if the person is linked to another, or the identity belongs to
    /// someone else.
    async fn bind_sign_in(&self, id: uuid::Uuid, firebase_uid: &str) -> anyhow::Result<bool>;
}

#[cfg(test)]
mod team_edit_tests {
    use super::*;

    const ALL: TeamReach = TeamReach { staff: true, vendors: true };

    fn user(roles: &[&str]) -> User {
        User::new(TenantId::new(), "a@b.test".into(), String::new(), "A".into(), "B".into(),
            roles.iter().map(|r| r.to_string()).collect())
    }

    fn roles_after(change: TeamChange) -> Vec<String> {
        match change {
            TeamChange::Changed(u) => u.roles,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_new_role_replaces_the_staff_roles_and_keeps_the_others() {
        let edit = TeamEdit::Role("finance".into());
        let after = apply_team_edit(user(&["merchant", "dispatcher", "readonly"]), &edit, ALL, false);
        assert_eq!(roles_after(after), ["merchant", "finance"]);
    }

    #[test]
    fn the_last_active_admin_keeps_admin() {
        for held in ["admin", "tenant_admin"] {
            for edit in [TeamEdit::Active(false), TeamEdit::Role("finance".into())] {
                let r = apply_team_edit(user(&[held]), &edit, ALL, false);
                assert!(matches!(r, TeamChange::LastAdmin), "{held} {edit:?}");
                roles_after(apply_team_edit(user(&[held]), &edit, ALL, true));
            }
            roles_after(apply_team_edit(user(&[held]), &TeamEdit::Role("tenant_admin".into()), ALL, false));
        }
        // One who is switched off does not count, so changing them takes nothing away.
        let mut off = user(&["admin"]);
        off.is_active = false;
        roles_after(apply_team_edit(off, &TeamEdit::Role("finance".into()), ALL, false));
    }

    #[test]
    fn only_team_members_and_for_vendor_managers_vendors_are_found() {
        let off = TeamEdit::Active(false);
        let staff = TeamReach { staff: true, vendors: false };
        let vendors = TeamReach { staff: false, vendors: true };
        for roles in [&["driver"][..], &["driver", "hub_scanner"], &["partner"], &["store_clerk"], &["customer"], &["merchant"]] {
            let r = apply_team_edit(user(roles), &off, ALL, true);
            assert!(matches!(r, TeamChange::NotFound), "{roles:?}");
        }
        assert!(matches!(apply_team_edit(user(&["vendor"]), &off, staff, true), TeamChange::NotFound));
        roles_after(apply_team_edit(user(&["vendor"]), &off, vendors, true));
        assert!(matches!(apply_team_edit(user(&["finance"]), &off, vendors, true), TeamChange::NotFound));
        assert!(matches!(apply_team_edit(user(&["vendor", "finance"]), &off, vendors, true), TeamChange::NotFound));
        let r = apply_team_edit(user(&["vendor"]), &TeamEdit::Role("finance".into()), ALL, true);
        assert!(matches!(r, TeamChange::NotFound), "a vendor is not given a staff role");
    }
}
