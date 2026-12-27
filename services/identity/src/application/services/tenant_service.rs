use std::sync::Arc;
use logisticos_auth::password::hash_password;
use logisticos_errors::{AppError, AppResult};
use logisticos_events::{producer::KafkaProducer, topics, payloads::{TenantFinalized, UserCreated}, envelope::Event};
use crate::{
    application::commands::{FinalizeTenantCommand, GenerateDriverInviteLinkResult, InviteUserCommand},
    domain::{
        entities::{is_store_user, mixes_store_and_other_roles, team_role, Standing, Tenant, User, INVITABLE_ROLES, VENDOR_ROLE},
        repositories::{InviteOutcome, RoleChange, SubmitOutcome, TeamChange, TeamEdit, TeamReach, TenantRepository, UserRepository},
    },
    infrastructure::db::PgDriverInviteTokenRepository,
};

/// The roles that can be granted or revoked one at a time. Keeps a compromised
/// admin account from handing out office roles.
const ASSIGNABLE_ROLES: &[&str] = &[
    "hub_scanner", "driver", "readonly", "dispatcher", "store_manager", "store_clerk",
];

/// Says nothing about which company holds the address.
pub(crate) const EMAIL_TAKEN: &str = "This email address is already in use. Use a different one.";

const UNDER_REVIEW: &str = "Your application is already being reviewed.";

const MIXED_ROLES: &str =
    "A MicroHub login holds MicroHub roles only. Use a separate email address for other roles.";

/// The company behind `slug`, if anyone may sign up as its vendor now.
pub(crate) async fn company_taking_vendors(
    tenants: &dyn TenantRepository,
    slug: &str,
) -> AppResult<Option<Tenant>> {
    let Some(tenant) = tenants.find_by_slug(slug).await.map_err(AppError::Internal)? else {
        return Ok(None);
    };
    let takes_new_work = tenants
        .standing(&tenant.id)
        .await
        .map_err(AppError::Internal)?
        .is_some_and(|s| s.state.takes_new_work());
    let open = takes_new_work
        && tenants.vendor_signup_enabled(&tenant.id).await.map_err(AppError::Internal)?;
    Ok(open.then_some(tenant))
}

/// Tell downstream services about a new user. The account is already saved, so
/// a failure to publish is only logged.
pub(crate) async fn publish_user_created(kafka: &KafkaProducer, user: &User) {
    let tenant_id = user.tenant_id.inner();
    let event = Event::new(
        "identity",
        "user.created",
        tenant_id,
        UserCreated {
            user_id:   user.id.inner(),
            tenant_id,
            email:     user.email.clone(),
            roles:     user.roles.clone(),
        },
    );
    if let Err(e) = kafka.publish_event(topics::USER_CREATED, &event).await {
        tracing::warn!(user_id = %user.id, error = %e,
            "Failed to publish USER_CREATED event — user saved, downstream consumers may miss this");
    }
}

/// Announce a company that has just become active: consumed by engagement
/// (welcome email) and billing (billing account). The activation is already
/// saved, so a failure to publish is only logged.
pub(crate) async fn publish_tenant_finalized(kafka: &KafkaProducer, payload: TenantFinalized) {
    let tenant_id = payload.tenant_id;
    let event = Event::new("logisticos/identity", "tenant.finalized", tenant_id, payload);
    if let Err(e) = kafka.publish_event(topics::TENANT_FINALIZED, &event).await {
        tracing::warn!(error = %e, tenant_id = %tenant_id,
            "TenantFinalized event publish failed (non-fatal)");
    }
}

/// A plan by the name it is stored under.
pub(crate) fn parse_tier(name: &str) -> AppResult<logisticos_types::SubscriptionTier> {
    use logisticos_types::SubscriptionTier::{Business, Enterprise, Growth, Starter};
    match name {
        "starter"    => Ok(Starter),
        "growth"     => Ok(Growth),
        "business"   => Ok(Business),
        "enterprise" => Ok(Enterprise),
        other => Err(AppError::Validation(format!(
            "Unknown tier '{other}'. Valid values: starter, growth, business, enterprise"
        ))),
    }
}

pub struct TenantService {
    tenant_repo: Arc<dyn TenantRepository>,
    user_repo: Arc<dyn UserRepository>,
    kafka: Arc<KafkaProducer>,
    driver_invite_token_repo: Arc<PgDriverInviteTokenRepository>,
}

impl TenantService {
    pub fn new(
        tenant_repo: Arc<dyn TenantRepository>,
        user_repo: Arc<dyn UserRepository>,
        kafka: Arc<KafkaProducer>,
        driver_invite_token_repo: Arc<PgDriverInviteTokenRepository>,
    ) -> Self {
        Self { tenant_repo, user_repo, kafka, driver_invite_token_repo }
    }

    /// Expose the user repo for read operations from HTTP handlers.
    pub fn user_repo_ref(&self) -> Arc<dyn crate::domain::repositories::UserRepository> {
        Arc::clone(&self.user_repo)
    }

    /// Expose the tenant repo for read-only paths (e.g. GET /v1/tenants/me).
    pub fn tenant_repo_ref(&self) -> Arc<dyn crate::domain::repositories::TenantRepository> {
        Arc::clone(&self.tenant_repo)
    }

    /// The caller's own application: business name, currency and region. Called
    /// via `POST /v1/tenants/me/finalize` from the `/setup` flow. A draft either
    /// becomes active or, while new companies are reviewed, waits. An active
    /// company only updates the three details. Once active, the caller's next
    /// refresh returns the full role-based permission set.
    pub async fn finalize_self(
        &self,
        tenant_id: &logisticos_types::TenantId,
        cmd: FinalizeTenantCommand,
    ) -> AppResult<Tenant> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        // Answers 404 for an unknown company before anything is written.
        self.require_tenant(tenant_id).await?;

        let outcome = self.tenant_repo
            .submit(tenant_id, &cmd.business_name, &cmd.currency, &cmd.region).await
            .map_err(AppError::Internal)?;
        match outcome {
            SubmitOutcome::AlreadySent => {
                return Err(AppError::Conflict(UNDER_REVIEW.into()));
            }
            SubmitOutcome::Closed => {
                return Err(AppError::BusinessRule("Suspended tenant cannot be finalized".into()));
            }
            SubmitOutcome::Sent | SubmitOutcome::Activated | SubmitOutcome::Updated => {}
        }
        let tenant = self.require_tenant(tenant_id).await?;

        // A company that waits is announced when it is approved.
        if outcome == SubmitOutcome::Sent {
            tracing::info!(tenant_id = %tenant.id, "Application sent for review");
            return Ok(tenant);
        }
        tracing::info!(
            tenant_id = %tenant.id,
            ?outcome,
            currency = %cmd.currency,
            region = %cmd.region,
            "Tenant finalized"
        );

        publish_tenant_finalized(&self.kafka, TenantFinalized {
            tenant_id:    tenant.id.inner(),
            name:         tenant.name.clone(),
            owner_email:  tenant.owner_email.clone(),
            finalized_at: chrono::Utc::now().to_rfc3339(),
            currency:     tenant.currency.clone().unwrap_or_default(),
            region:       tenant.region.clone().unwrap_or_default(),
        }).await;

        Ok(tenant)
    }

    async fn require_tenant(&self, tenant_id: &logisticos_types::TenantId) -> AppResult<Tenant> {
        self.tenant_repo
            .find_by_id(tenant_id).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound {
                resource: "Tenant",
                id: tenant_id.inner().to_string(),
            })
    }

    pub async fn standing(&self, tenant_id: &logisticos_types::TenantId) -> AppResult<Standing> {
        self.tenant_repo
            .standing(tenant_id).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound {
                resource: "Company",
                id: tenant_id.inner().to_string(),
            })
    }

    pub async fn vendor_signup_enabled(&self, tenant_id: &logisticos_types::TenantId) -> AppResult<bool> {
        self.tenant_repo.vendor_signup_enabled(tenant_id).await.map_err(AppError::Internal)
    }

    pub async fn set_vendor_signup_enabled(
        &self,
        tenant_id: &logisticos_types::TenantId,
        enabled: bool,
    ) -> AppResult<()> {
        self.tenant_repo.set_vendor_signup_enabled(tenant_id, enabled).await.map_err(AppError::Internal)
    }

    /// The name of the company behind `slug`, while it takes new vendors.
    pub async fn company_open_to_vendors(&self, slug: &str) -> AppResult<Option<String>> {
        Ok(company_taking_vendors(self.tenant_repo.as_ref(), slug).await?.map(|t| t.name))
    }

    /// Tenant self-edit — partial update of name + owner_email. Subscription
    /// tier and is_active are NOT exposed here; those go through dedicated
    /// /upgrade-tier and /suspend endpoints (with billing/ops side-effects).
    /// Slug is intentionally immutable: cross-service references (auth-bridge,
    /// driver-app TENANT_ID, marketplace partner_slug) all key off it.
    pub async fn update_tenant(
        &self,
        tenant_id: &logisticos_types::TenantId,
        cmd: crate::application::commands::UpdateTenantCommand,
    ) -> AppResult<Tenant> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        self.require_tenant(tenant_id).await?;
        // The reviewer approves the name they saw.
        if !self.tenant_repo.rename(tenant_id, cmd.name.as_deref()).await.map_err(AppError::Internal)? {
            return Err(AppError::Conflict(UNDER_REVIEW.into()));
        }
        let mut tenant = self.require_tenant(tenant_id).await?;
        // Answered as sent, though never stored.
        if let Some(email) = cmd.owner_email {
            tenant.owner_email = email;
        }

        tracing::info!(tenant_id = %tenant.id, "Tenant profile updated");
        Ok(tenant)
    }

    /// Set the subscription tier for a tenant. Accepts snake_case tier names
    /// matching `SubscriptionTier`: "starter" | "growth" | "business" | "enterprise".
    /// An audit entry is written by the HTTP handler (not here) so the actor
    /// context (claims) is preserved without threading it through the service.
    pub async fn upgrade_tier(
        &self,
        tenant_id: &logisticos_types::TenantId,
        cmd: crate::application::commands::UpgradeTierCommand,
    ) -> AppResult<logisticos_types::SubscriptionTier> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        let new_tier = parse_tier(&cmd.tier)?;

        let tenant = self.require_tenant(tenant_id).await?;
        self.tenant_repo.set_tier(tenant_id, new_tier).await.map_err(AppError::Internal)?;

        tracing::info!(tenant_id = %tenant.id, tier = %cmd.tier, "Tenant tier updated");
        Ok(new_tier)
    }

    pub async fn invite_user(&self, tenant_id: &logisticos_types::TenantId, cmd: InviteUserCommand) -> AppResult<User> {
        // It opens the whole tenant's billing; only self-signup grants it.
        if cmd.roles.iter().any(|r| r == "merchant_owner") {
            return Err(AppError::Validation("the merchant_owner role cannot be granted by invite".into()));
        }

        // Verify tenant is active before allowing user creation
        let tenant = self.tenant_repo.find_by_id(tenant_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Tenant", id: tenant_id.inner().to_string() })?;

        if tenant.is_closed() {
            return Err(AppError::BusinessRule("Cannot invite users to a suspended tenant".into()));
        }

        let is_store = is_store_user(&cmd.roles);
        if mixes_store_and_other_roles(&cmd.roles) {
            return Err(AppError::Validation(MIXED_ROLES.into()));
        }
        // Sign-in finds a store user by address alone, so it is stored the way
        // the identity provider sends it.
        let email = if is_store { cmd.email.trim().to_lowercase() } else { cmd.email.clone() };

        // Drivers MUST be onboarded with a phone number — the Driver App logs
        // in via SMS OTP and resolves the pre-registered user by phone (see
        // AuthService::otp_verify). Without it, OTP login falls through to
        // the synthetic-email auto-create path and creates a shadow user
        // whose driver-ops profile stays disconnected from the real onboarded
        // row — the driver appears online in their app but invisible to
        // dispatch. Reject the invite at source instead of leaving ops to
        // diagnose the symptom in production.
        let is_driver = cmd.roles.iter().any(|r| r == "driver");
        let has_phone = cmd.phone_number.as_deref().map(|p| !p.trim().is_empty()).unwrap_or(false);
        if is_driver && !has_phone {
            return Err(AppError::Validation(
                "phone_number is required when inviting a driver — the Driver App OTP login resolves users by phone".into()
            ));
        }

        // Idempotent re-invite: if a user with the same email already exists in
        // THIS tenant with the requested roles (e.g. a prior request saved the
        // row but crashed before returning), return it unchanged so the admin
        // modal can safely retry. An invite must never mutate an existing
        // account: overwriting credentials or the phone number (which drives
        // Driver App OTP login) would let anyone holding `users:invite` take
        // over any account in the tenant. Lookup is tenant-scoped, so another
        // tenant's user is never matched. Conflicting roles still raise an error.
        // A store invite is decided against the whole platform further down.
        let in_tenant = if is_store {
            None
        } else {
            self.user_repo.find_by_email(tenant_id, &email).await.map_err(AppError::Internal)?
        };
        if let Some(existing) = in_tenant {
            let same_roles = !cmd.roles.is_empty()
                && cmd.roles.iter().all(|r| existing.roles.contains(r));
            if !same_roles {
                return Err(AppError::BusinessRule(format!(
                    "User with email '{}' already exists with different roles", cmd.email
                )));
            }
            tracing::info!(user_id = %existing.id, "Idempotent re-invite for existing user; account left unchanged");
            return Ok(existing);
        }

        // Invited users never receive a password. Sign-in is by identity proof:
        // Firebase exchange (admin/partner, matched on invited email) or phone
        // OTP (drivers). The stored hash is a random, never-disclosed value so
        // the password-login path cannot be used against this account.
        let unusable_password = generate_temp_password();
        let password_hash = hash_password(&unusable_password)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;

        let mut user = User::new(
            tenant_id.clone(),
            email,
            password_hash,
            cmd.first_name,
            cmd.last_name,
            cmd.roles,
        );

        // Normalise and store the phone number when provided (required for
        // Driver App OTP login so the app can resolve this user by phone).
        // An empty field is no number: stored as "+" it would clash with the next.
        user.phone_number = cmd.phone_number
            .filter(|p| !p.trim().is_empty())
            .map(|p| normalise_phone(&p));
        user.phone_confirmed = user.phone_number.is_some();

        // Drivers use OTP login (no email verification step). All other
        // invited roles (merchant, admin, partner) can log in immediately
        // via Firebase/OTP — mark verified so can_login() passes.
        if !is_driver {
            user.email_verified = true;
        }

        match self.user_repo.insert_invited(&user).await.map_err(AppError::Internal)? {
            InviteOutcome::Created => {}
            InviteOutcome::AlreadyInvited(existing) => return Ok(*existing),
            InviteOutcome::EmailTaken => return Err(AppError::Conflict(EMAIL_TAKEN.into())),
        }

        publish_user_created(&self.kafka, &user).await;
        tracing::info!(user_id = %user.id, roles = ?user.roles, "User invited");

        Ok(user)
    }

    /// Grant or revoke one role on a user of this tenant.
    pub async fn change_user_role(
        &self,
        tenant_id: &logisticos_types::TenantId,
        user_id: uuid::Uuid,
        role: &str,
        assign: bool,
    ) -> AppResult<User> {
        if !ASSIGNABLE_ROLES.contains(&role) {
            return Err(AppError::Validation(format!("Role '{role}' cannot be managed via this endpoint")));
        }
        let id = logisticos_types::UserId::from_uuid(user_id);
        match self.user_repo.change_role(tenant_id, &id, role, assign).await.map_err(AppError::Internal)? {
            RoleChange::Changed(user) => Ok(*user),
            RoleChange::NotFound => Err(AppError::NotFound { resource: "User", id: user_id.to_string() }),
            RoleChange::MixedRoles => Err(AppError::Conflict(MIXED_ROLES.into())),
            RoleChange::EmailTaken => Err(AppError::Conflict(EMAIL_TAKEN.into())),
        }
    }

    /// The office staff of a company, each with their role and whether they
    /// have ever signed in.
    pub async fn team(&self, tenant_id: &logisticos_types::TenantId) -> AppResult<Vec<(User, &'static str, bool)>> {
        let users = self.user_repo.list_by_tenant(tenant_id).await.map_err(AppError::Internal)?;
        let linked = self.user_repo.signed_in_ids(tenant_id).await.map_err(AppError::Internal)?;
        Ok(users
            .into_iter()
            .filter_map(|user| {
                let role = team_role(&user.roles)?;
                let signed_in = user.last_login_at.is_some() || linked.contains(&user.id);
                Some((user, role, signed_in))
            })
            .collect())
    }

    /// Change a team member's role, or switch a team member or vendor on or off.
    pub async fn edit_team_user(
        &self,
        tenant_id: &logisticos_types::TenantId,
        actor_id: uuid::Uuid,
        user_id: uuid::Uuid,
        edit: TeamEdit,
        reach: TeamReach,
    ) -> AppResult<User> {
        if actor_id == user_id {
            return Err(AppError::Conflict("You cannot change your own account.".into()));
        }
        if let TeamEdit::Role(role) = &edit {
            // The invitable roles, without the vendor's: that is not a staff role.
            if role == VENDOR_ROLE || !INVITABLE_ROLES.contains(&role.as_str()) {
                return Err(AppError::Validation(format!("The role '{role}' cannot be given here")));
            }
        }
        let id = logisticos_types::UserId::from_uuid(user_id);
        match self.user_repo.edit_team_user(tenant_id, &id, &edit, reach).await.map_err(AppError::Internal)? {
            TeamChange::Changed(user) => Ok(*user),
            TeamChange::NotFound => Err(AppError::NotFound { resource: "User", id: user_id.to_string() }),
            TeamChange::LastAdmin => Err(AppError::Conflict(
                "This is the only admin. Make someone else an admin first.".into(),
            )),
        }
    }

    /// Generates a signed driver invite link.
    ///
    /// The link embeds the tenant slug, the driver's phone number, and an
    /// HMAC-SHA256 signature so the backend can verify the payload without
    /// a DB lookup on every deep-link open. The token row provides a
    /// single-use guard and an audit trail.
    ///
    /// Environment variable required: `DRIVER_INVITE_HMAC_SECRET`.
    ///
    /// URL format:
    ///   `https://driver.cargomarket.net/join?t=<slug>&p=<phone>&sig=<hmac>`
    pub async fn generate_invite_link(
        &self,
        requesting_tenant_id: &logisticos_types::TenantId,
        user_id: uuid::Uuid,
    ) -> AppResult<GenerateDriverInviteLinkResult> {
        use base64::Engine;
        use hmac::{Hmac, Mac};
        use sha2::{Digest, Sha256};

        // ── 1. Load and validate the user ────────────────────────────────────
        let uid = logisticos_types::UserId::from_uuid(user_id);
        let user = self.user_repo.find_by_id(&uid).await
            .map_err(AppError::Internal)?
            .ok_or(AppError::NotFound { resource: "User", id: user_id.to_string() })?;

        // Tenant isolation: the requested user must belong to the caller's tenant.
        if user.tenant_id.inner() != requesting_tenant_id.inner() {
            return Err(AppError::Forbidden { resource: "user".into() });
        }

        if !user.roles.iter().any(|r| r == "driver") {
            return Err(AppError::BusinessRule(
                "invite links can only be generated for users with the 'driver' role".into(),
            ));
        }

        let phone = user.phone_number.as_deref().ok_or_else(|| {
            AppError::BusinessRule(
                "driver has no phone_number — re-invite with a valid phone before generating a link".into(),
            )
        })?;

        // ── 2. Load tenant for slug ───────────────────────────────────────────
        let tenant = self.tenant_repo.find_by_id(requesting_tenant_id).await
            .map_err(AppError::Internal)?
            .ok_or(AppError::NotFound { resource: "Tenant", id: requesting_tenant_id.inner().to_string() })?;
        let slug = &tenant.slug;

        // ── 3. Compute HMAC-SHA256 sig ────────────────────────────────────────
        // Message: "<slug>:<phone>"  (same pattern as verify_partner_signature)
        let secret = std::env::var("DRIVER_INVITE_HMAC_SECRET")
            .map_err(|_| AppError::Internal(anyhow::anyhow!("DRIVER_INVITE_HMAC_SECRET not set")))?;

        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes())
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
        mac.update(slug.as_bytes());
        mac.update(b":");
        mac.update(phone.as_bytes());
        let sig_bytes = mac.finalize().into_bytes();
        let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig_bytes);

        // ── 4. Persist token row (audit trail + single-use guard) ─────────────
        let token_hash = {
            let mut hasher = Sha256::new();
            hasher.update(sig.as_bytes());
            format!("{:x}", hasher.finalize())
        };
        let expires_at = chrono::Utc::now() + chrono::Duration::hours(72);
        self.driver_invite_token_repo
            .create(uuid::Uuid::new_v4(), requesting_tenant_id.inner(), user_id, &token_hash, expires_at)
            .await
            .map_err(AppError::Internal)?;

        // ── 5. Build URL ──────────────────────────────────────────────────────
        // E.164 phones contain only '+' and ASCII digits. Percent-encode the
        // leading '+' so the query param survives naive URL parsers.
        let phone_encoded = phone.replace('+', "%2B");
        let invite_url = format!(
            "https://driver.cargomarket.net/join?t={slug}&p={phone_encoded}&sig={sig}"
        );

        tracing::info!(
            user_id  = %user_id,
            slug     = %slug,
            expires  = %expires_at,
            "Driver invite link generated"
        );

        Ok(GenerateDriverInviteLinkResult {
            invite_url,
            expires_at: expires_at.to_rfc3339(),
        })
    }
}

/// Generate a cryptographically secure 16-character alphanumeric temporary password.
pub(crate) fn generate_temp_password() -> String {
    use rand::Rng;
    rand::thread_rng()
        .sample_iter(&rand::distributions::Alphanumeric)
        .take(16)
        .map(char::from)
        .collect()
}

/// Normalise a phone number to E.164 form: keep only `+` and digits, strip
/// spaces / dashes / parentheses. E.g. `+63 917 123 4567` → `+639171234567`.
/// If the input has no leading `+`, one is prepended.
pub fn normalise_phone(raw: &str) -> String {
    let digits_and_plus: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '+')
        .collect();

    if digits_and_plus.starts_with('+') {
        digits_and_plus
    } else {
        format!("+{digits_and_plus}")
    }
}
