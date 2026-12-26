use std::sync::Arc;
use super::invitation_service::InvitationService;
use super::tenant_service::{company_taking_vendors, generate_temp_password, publish_user_created};
use std::fmt::Write;
use std::time::Duration;
use logisticos_auth::{jwt::JwtService, password::{hash_password, verify_password}, claims::Claims, rbac::default_permissions_for_role};
use logisticos_errors::{AppError, AppResult};
use logisticos_events::{envelope::Event, topics, producer::KafkaProducer, payloads::OtpRequested};
use crate::{
    application::commands::{
        LoginCommand, LoginResult, LogoutCommand, RefreshTokenCommand, OtpSendCommand, OtpVerifyCommand, OtpVerifyResult,
        ExchangeFirebaseCommand, ExchangeFirebaseResult, ExchangedUser,
    },
    domain::{
        entities::{is_store_user, portal_allows, AuthIdentity, AuthProvider, Tenant, User, STAFF_ROLES, VENDOR_ROLE},
        repositories::{
            AcceptOutcome, AuthIdentityRepository, PartnerBinding, PartnerMembershipRepository,
            PricingFeatureRepository, TenantRepository, UserRepository, VendorOutcome,
        },
    },
    infrastructure::db::user_repo::{PgPasswordResetTokenRepository, PgEmailVerificationTokenRepository},
    infrastructure::db::push_token_repo::PgPushTokenRepository,
    infrastructure::cache::RedisCache,
    infrastructure::external::EmailAdapter,
};

/// Permissions granted to a draft-tenant owner during lazy onboarding.
/// Intentionally narrow: they can only finalize the tenant and set up billing;
/// Domains for addresses minted from a phone number for OTP-only sign-in.
///
/// Not mailboxes: nothing can ever be delivered to `<digits>@customer…` or
/// `<digits>@driver…`, so "verify your email" is unsatisfiable for these
/// accounts. Their phone was the thing verified.
const SYNTHESIZED_EMAIL_DOMAINS: &[&str] =
    &["@customer.logisticos.app", "@driver.logisticos.app"];

/// Was this address minted from a phone number rather than supplied by a person?
fn is_synthesized_login_email(email: &str) -> bool {
    SYNTHESIZED_EMAIL_DOMAINS.iter().any(|d| email.ends_with(d))
}

/// How long refresh and logout wait for Redis. A refresh asks twice.
const SESSION_STORE_TIMEOUT: Duration = Duration::from_millis(500);

/// The longest push token the table can hold: its unique index refuses entries
/// much past this, so a longer one was never registered.
const MAX_PUSH_TOKEN_BYTES: usize = 2704;

/// Password attempts per address before it must wait out the window.
const MAX_LOGIN_ATTEMPTS: u32 = 5;

/// Phone accounts were once created with a password built from the number. Those
/// hashes are still stored, and follow the account if its email changes, so the
/// pattern itself is refused.
fn is_phone_derived_password(password: &str) -> bool {
    password
        .strip_prefix("Cust")
        .or_else(|| password.strip_prefix("Drv"))
        .and_then(|rest| rest.strip_suffix("!Lgx"))
        .is_some_and(|digits| digits.chars().all(|c| c.is_ascii_digit()))
}

/// Is the fixed development OTP (`123456`) accepted, and may generated codes be
/// written to the log?
///
/// **Fails closed.** This used to be `std::env::var("APP__ENV") != "production"`,
/// which is open by default twice over: `unwrap_or_default()` yields `""` when
/// the variable is unset, and `""` is not `"production"`. The internet-facing
/// VPS also runs with `APP__ENV=development`, so on 2026-08-14 anyone could
/// POST /v1/auth/otp/verify with `123456` for any phone number and receive a
/// working customer token — verified against the live host. Every OTP was also
/// being written to the container log in plaintext.
///
/// Now both require `AUTH__ALLOW_DEV_OTP` to be set explicitly, *and* the
/// environment not to be production. A missing or misspelt variable disables
/// the shortcut rather than enabling it.
fn dev_otp_enabled() -> bool {
    let explicitly_allowed = matches!(
        std::env::var("AUTH__ALLOW_DEV_OTP").as_deref(),
        Ok("true") | Ok("1")
    );
    let is_production = std::env::var("APP__ENV").as_deref() == Ok("production");
    explicitly_allowed && !is_production
}

/// New vendors a company takes in an hour.
const VENDOR_SIGNUPS_PER_HOUR: i64 = 20;

fn refused(reason: &str) -> AppError {
    AppError::Forbidden { resource: reason.into() }
}

/// Accounts a one-time code may open. An allow-list, so a role added later is
/// refused until someone decides otherwise. Everyone else signs in with a
/// password or Firebase.
fn otp_may_open(roles: &[String]) -> bool {
    !roles.is_empty()
        && roles.iter().all(|r| matches!(r.as_str(), "customer" | "driver" | "hub_scanner"))
}

/// The role a new number registers with. The caller chooses it, so it can only
/// be one that carries no office authority.
fn otp_registration_role(role: Option<&str>) -> AppResult<&str> {
    match role.unwrap_or("driver") {
        r @ ("customer" | "driver") => Ok(r),
        _ => Err(AppError::Validation("role must be customer or driver".into())),
    }
}

/// every other API call returns 403 `onboarding_required` until
/// `POST /v1/tenants/me/finalize` promotes the tenant to `active`.
const ONBOARDING_PERMISSIONS: &[&str] = &[
    logisticos_auth::rbac::permissions::TENANT_UPDATE_SELF,
    logisticos_auth::rbac::permissions::BILLING_SETUP,
];

pub struct AuthService {
    tenant_repo: Arc<dyn TenantRepository>,
    user_repo: Arc<dyn UserRepository>,
    auth_identity_repo: Arc<dyn AuthIdentityRepository>,
    pricing_feature_repo: Arc<dyn PricingFeatureRepository>,
    partner_membership_repo: Arc<dyn PartnerMembershipRepository>,
    jwt: Arc<JwtService>,
    reset_token_repo: Arc<PgPasswordResetTokenRepository>,
    email_verification_token_repo: Arc<PgEmailVerificationTokenRepository>,
    redis_cache: Arc<RedisCache>,
    email: Arc<dyn EmailAdapter>,
    app_base_url: String,
    kafka: Arc<KafkaProducer>,
    invitations: Arc<InvitationService>,
}

impl AuthService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tenant_repo: Arc<dyn TenantRepository>,
        user_repo: Arc<dyn UserRepository>,
        auth_identity_repo: Arc<dyn AuthIdentityRepository>,
        pricing_feature_repo: Arc<dyn PricingFeatureRepository>,
        partner_membership_repo: Arc<dyn PartnerMembershipRepository>,
        jwt: Arc<JwtService>,
        reset_token_repo: Arc<PgPasswordResetTokenRepository>,
        email_verification_token_repo: Arc<PgEmailVerificationTokenRepository>,
        redis_cache: Arc<RedisCache>,
        email: Arc<dyn EmailAdapter>,
        app_base_url: String,
        kafka: Arc<KafkaProducer>,
        invitations: Arc<InvitationService>,
    ) -> Self {
        Self { tenant_repo, user_repo, auth_identity_repo, pricing_feature_repo, partner_membership_repo, jwt, reset_token_repo, email_verification_token_repo, redis_cache, email, app_base_url, kafka, invitations }
    }

    /// The partner this user acts for, from their active membership, or `None`
    /// for anyone who is not a partner's person.
    ///
    /// A user whose memberships are all suspended gets no token at all
    /// (`PARTNER_MEMBERSHIP_INACTIVE`): a token without a `pid` would be the
    /// tenant-wide token a plain `driver` holds, so a suspension would widen
    /// access instead of removing it. Refresh goes through here too, so a
    /// suspension takes effect at the next refresh.
    ///
    /// A lookup failure fails the login rather than minting a token with no
    /// partner binding, for the same reason.
    ///
    /// A store user gets a token only with an active membership, whatever the
    /// reason there is none.
    async fn partner_id_for(&self, tenant_id: uuid::Uuid, user: &User) -> AppResult<Option<uuid::Uuid>> {
        let binding = self
            .partner_membership_repo
            .binding(tenant_id, user.id.inner())
            .await
            .map_err(AppError::Internal)?;
        if is_store_user(&user.roles) && !matches!(binding, PartnerBinding::Active(_)) {
            return Err(AppError::Forbidden { resource: "store_not_linked".into() });
        }
        pid_from_binding(binding)
    }

    /// The platform roles of a user in a tenant. `None` when the user does not
    /// exist in that tenant (a foreign tenant's user reads as absent).
    pub async fn roles_in_tenant(&self, tenant_id: uuid::Uuid, user_id: uuid::Uuid) -> AppResult<Option<Vec<String>>> {
        let user = self
            .user_repo
            .find_by_id(&logisticos_types::UserId::from_uuid(user_id))
            .await
            .map_err(AppError::Internal)?;
        Ok(user.filter(|u| u.tenant_id.inner() == tenant_id).map(|u| u.roles))
    }

    /// Resolve feature keys enabled for the given tier from the pricing matrix.
    /// Errors are logged and silently swallowed — a missing/failed DB lookup
    /// should never break login; the JWT just won't carry `enabled_features`.
    async fn features_for_tier(&self, tier: &str) -> Vec<String> {
        match self.pricing_feature_repo.list_for_tier(tier).await {
            Ok(features) => features.into_iter().map(|f| f.feature_key).collect(),
            Err(e) => {
                tracing::warn!(tier = %tier, error = %e, "Failed to load pricing features for tier; JWT will omit enabled_features");
                Vec::new()
            }
        }
    }

    pub async fn login(&self, cmd: LoginCommand) -> AppResult<LoginResult> {
        // Counted before the password is looked at, so parallel guesses cannot
        // slip past the limit. Without Redis sign-in still works, uncounted.
        let attempt_id = cmd.email.trim().to_lowercase();
        match self.redis_cache.increment_login_attempts(&cmd.tenant_slug, &attempt_id).await {
            Ok(n) if n > MAX_LOGIN_ATTEMPTS => {
                return Err(AppError::BusinessRule(
                    "Too many sign-in attempts. Please try again in 15 minutes.".into(),
                ));
            }
            Ok(_) => {}
            Err(e) => tracing::error!(err = %e, "could not count a sign-in attempt"),
        }

        // Phone accounts sign in with a one-time code only.
        if is_synthesized_login_email(&attempt_id) || is_phone_derived_password(&cmd.password) {
            return Err(AppError::Unauthorized("Invalid credentials".into()));
        }

        let tenant = self.tenant_repo
            .find_by_slug(&cmd.tenant_slug).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Tenant", id: cmd.tenant_slug.clone() })?;

        if !tenant.is_active {
            return Err(AppError::BusinessRule("Tenant account is suspended".into()));
        }

        let user = self.user_repo
            .find_by_email(&tenant.id, &cmd.email).await
            .map_err(AppError::Internal)?
            .ok_or(AppError::Unauthorized("Invalid credentials".into()))?;

        if !user.can_login() {
            return Err(AppError::Unauthorized("Account inactive or email not verified".into()));
        }

        verify_password(&cmd.password, &user.password_hash)
            .map_err(|_| AppError::Unauthorized("Invalid credentials".into()))?;

        let permissions: Vec<String> = user.roles.iter()
            .flat_map(|r| default_permissions_for_role(r))
            .map(|p| p.to_owned())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        let tier_str = format!("{:?}", tenant.subscription_tier).to_lowercase();
        let enabled_features = self.features_for_tier(&tier_str).await;
        let pid = self.partner_id_for(tenant.id.inner(), &user).await?;
        let claims = Claims::new(
            user.id.inner(), tenant.id.inner(),
            tenant.slug.clone(),
            tier_str,
            user.email.clone(), user.roles.clone(), permissions,
            self.jwt.access_expiry_seconds(),
        )
        .with_features(enabled_features)
        .with_phone(user.phone_number.clone())
        .with_currency(tenant.currency.clone())
        .with_partner(pid);
        let refresh_claims = logisticos_auth::claims::RefreshClaims::new(
            user.id.inner(), tenant.id.inner(), self.jwt.refresh_expiry_seconds(),
        );

        let access_token  = self.jwt.issue_access_token(claims).map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
        let refresh_token = self.jwt.issue_refresh_token(refresh_claims).map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;

        // Fails if the password was changed since it was checked. Stays after the
        // claims: a change this does not see is then later than their `iat`.
        let recorded = self.user_repo
            .record_login(&user.id, &user.password_hash, chrono::Utc::now())
            .await
            .map_err(AppError::Internal)?;
        if !recorded {
            return Err(AppError::Unauthorized("Invalid credentials".into()));
        }
        if let Err(e) = self.redis_cache.reset_login_attempts(&cmd.tenant_slug, &attempt_id).await {
            tracing::warn!(err = %e, "could not clear the sign-in attempt count");
        }
        tracing::info!(user_id = %user.id, tenant_id = %tenant.id, "User logged in");

        Ok(LoginResult { access_token, refresh_token, expires_in: self.jwt.access_expiry_seconds(), token_type: "Bearer".into() })
    }

    pub async fn refresh(&self, cmd: RefreshTokenCommand) -> AppResult<LoginResult> {
        let data = self.jwt.validate_refresh_token(&cmd.refresh_token)
            .map_err(|e| AppError::Unauthorized(e.to_string()))?;

        self.refuse_ended_session(data.claims.session_id()).await?;

        let tenant_id = logisticos_types::TenantId::from_uuid(data.claims.tenant_id);
        let user_id   = logisticos_types::UserId::from_uuid(
            data.claims.sub.parse().map_err(|_| AppError::Unauthorized("Malformed token".into()))?
        );

        let tenant = self.tenant_repo.find_by_id(&tenant_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::Unauthorized("Tenant not found".into()))?;
        let user = self.user_repo.find_by_id(&user_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::Unauthorized("User not found".into()))?;

        if !user.can_login() || !tenant.is_active {
            return Err(AppError::Unauthorized("Account inactive".into()));
        }

        // Draft tenants retain the narrow onboarding permission set across
        // refreshes — only a successful `finalize_self` call (which flips the
        // tenant to `active`) upgrades the user to their full role-based perms
        // on the next refresh.
        let onboarding_required = tenant.is_draft();
        let permissions: Vec<String> = if onboarding_required {
            ONBOARDING_PERMISSIONS.iter().map(|p| (*p).to_owned()).collect()
        } else {
            user.roles.iter()
                .flat_map(|r| default_permissions_for_role(r))
                .map(|p| p.to_owned())
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect()
        };

        let tier_str = format!("{:?}", tenant.subscription_tier).to_lowercase();
        let enabled_features = if onboarding_required {
            Vec::new()
        } else {
            self.features_for_tier(&tier_str).await
        };
        let pid = self.partner_id_for(tenant.id.inner(), &user).await?;
        let claims = Claims::new(user.id.inner(), tenant.id.inner(), tenant.slug.clone(),
            tier_str,
            user.email.clone(), user.roles.clone(), permissions, self.jwt.access_expiry_seconds())
            .with_onboarding(onboarding_required)
            .with_features(enabled_features)
            .with_phone(user.phone_number.clone())
            .with_currency(tenant.currency.clone())
        .with_partner(pid);
        let mut refresh_claims = logisticos_auth::claims::RefreshClaims::continuing(&data.claims, self.jwt.refresh_expiry_seconds());

        // Asked again so a sign-out that landed while we worked wins.
        if !self.refuse_ended_session(data.claims.session_id()).await? {
            refresh_claims.exp = data.claims.exp;
        }

        // Read after the new token's `iat` is fixed. A reset takes its time only
        // once it holds the user's row, and this read waits for it: either the
        // reset is seen here, or it is later than that `iat` and the next refresh
        // refuses the new token.
        let valid_from = self.user_repo.sessions_valid_from(&user.id).await.map_err(AppError::Internal)?;
        if valid_from.is_some_and(|from| chrono::DateTime::from_timestamp(data.claims.iat, 0) < Some(from)) {
            return Err(AppError::Unauthorized("Session ended".into()));
        }

        Ok(LoginResult {
            access_token:  self.jwt.issue_access_token(claims).map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?,
            refresh_token: self.jwt.issue_refresh_token(refresh_claims).map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?,
            expires_in: self.jwt.access_expiry_seconds(),
            token_type: "Bearer".into(),
        })
    }

    /// Refuse a refresh whose sign-in was ended. If Redis cannot answer, the
    /// refresh goes ahead: an outage must not sign out drivers in the field.
    /// `false` means nothing was checked; the caller then keeps the old expiry,
    /// so an ended sign-in cannot outlive the record that it ended.
    async fn refuse_ended_session(&self, sid: &str) -> AppResult<bool> {
        match tokio::time::timeout(SESSION_STORE_TIMEOUT, self.redis_cache.is_session_revoked(sid)).await {
            Ok(Ok(true)) => return Err(AppError::Unauthorized("Session ended".into())),
            Ok(Ok(false)) => return Ok(true),
            Ok(Err(e)) => tracing::warn!(err = %e, "could not check for a sign-out; allowing the refresh"),
            Err(_) => tracing::warn!("timed out checking for a sign-out; allowing the refresh"),
        }
        Ok(false)
    }

    /// End the sign-in a refresh token belongs to; other sign-ins of the user
    /// carry on. A push token sent with it is removed, if it is still this
    /// user's. A refresh token that is no good has nothing to end and is not an
    /// error. Failing to do either is, so the caller knows to try again.
    pub async fn logout(&self, cmd: LogoutCommand, push_tokens: &PgPushTokenRepository) -> AppResult<()> {
        let Ok(data) = self.jwt.validate_refresh_token(&cmd.refresh_token) else {
            return Ok(());
        };
        // Not this token's remaining life: a later one of the sign-in lives longer.
        let ttl = self.jwt.refresh_expiry_seconds().unsigned_abs() + JwtService::CLOCK_SKEW_LEEWAY_SECS;
        let revoke = tokio::time::timeout(
            SESSION_STORE_TIMEOUT,
            self.redis_cache.revoke_session(data.claims.session_id(), ttl),
        );
        let push_token = cmd.push_token.as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty() && t.len() <= MAX_PUSH_TOKEN_BYTES);
        let unregister = async {
            // Tenant and user come from the signed claims, never from the request.
            match (push_token, data.claims.sub.parse::<uuid::Uuid>()) {
                (Some(token), Ok(user_id)) => push_tokens.delete(data.claims.tenant_id, user_id, token).await,
                _ => Ok(()),
            }
        };
        // Both are attempted: one store being down must not spare the other.
        let (revoked, unregistered) = tokio::join!(revoke, unregister);

        let revoked = match revoked {
            Ok(Ok(())) => true,
            Ok(Err(e)) => {
                tracing::warn!(err = %e, "could not record a sign-out");
                false
            }
            Err(_) => {
                tracing::warn!("timed out recording a sign-out");
                false
            }
        };
        if let Err(e) = &unregistered {
            tracing::warn!(err = %e, user_id = %data.claims.sub, "could not remove a push token at sign-out");
        }
        if !revoked || unregistered.is_err() {
            return Err(AppError::ServiceUnavailable("Sign-out was not recorded; try again".into()));
        }
        tracing::info!(user_id = %data.claims.sub, tenant_id = %data.claims.tenant_id, "User signed out");
        Ok(())
    }

    pub async fn forgot_password(&self, cmd: crate::application::commands::ForgotPasswordCommand) -> AppResult<()> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        let tenant = match self.tenant_repo.find_by_slug(&cmd.tenant_slug).await
            .map_err(AppError::Internal)?
        {
            Some(t) => t,
            None => return Ok(()),  // Don't reveal tenant existence
        };

        let user = self.user_repo.find_by_email(&tenant.id, &cmd.email).await
            .map_err(AppError::Internal)?;

        if let Some(user) = user {
            let raw_token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
            let token_hash = sha2_hash(raw_token.as_bytes());

            self.reset_token_repo
                .create_reset_token(user.id.inner(), tenant.id.inner(), &token_hash)
                .await
                .map_err(AppError::Internal)?;

            let reset_link = format!("{}/reset-password?token={raw_token}", self.app_base_url);
            let html = format!(
                "<p>Hi {},</p><p>Click the link below to reset your password. It expires in 1 hour.</p><p><a href=\"{reset_link}\">{reset_link}</a></p><p>If you did not request this, ignore this email.</p>",
                user.first_name
            );
            if let Err(e) = self.email.send(&user.email, "Reset your LogisticOS password", &html).await {
                tracing::warn!(error = %e, user_id = %user.id, "Failed to send password reset email");
            }
        }
        Ok(()) // Always return Ok to avoid email enumeration
    }

    pub async fn reset_password(&self, cmd: crate::application::commands::ResetPasswordCommand) -> AppResult<()> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        let token_hash = sha2_hash(cmd.token.as_bytes());

        let (user_id, _tenant_id) = self.reset_token_repo
            .claim_token(&token_hash).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::Unauthorized("Invalid or expired reset token".into()))?;

        let user_id_typed = logisticos_types::UserId::from_uuid(user_id);
        self.user_repo.find_by_id(&user_id_typed).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "User", id: user_id.to_string() })?;

        let new_hash = logisticos_auth::password::hash_password(&cmd.new_password)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
        // Also ends every earlier sign-in: whoever had one must use the new password.
        self.user_repo.set_password(&user_id_typed, &new_hash)
            .await
            .map_err(AppError::Internal)?;

        tracing::info!(user_id = %user_id, "Password reset completed");
        Ok(())
    }

    pub async fn send_verification_email(&self, cmd: crate::application::commands::SendVerificationEmailCommand) -> AppResult<()> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        let tenant = match self.tenant_repo.find_by_slug(&cmd.tenant_slug).await
            .map_err(AppError::Internal)?
        {
            Some(t) => t,
            None => return Ok(()),  // Don't reveal tenant existence
        };

        let user = self.user_repo.find_by_email(&tenant.id, &cmd.email).await
            .map_err(AppError::Internal)?;

        if let Some(user) = user {
            if user.email_verified {
                return Ok(());
            }
            let raw_token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
            let token_hash = sha2_hash(raw_token.as_bytes());

            self.email_verification_token_repo
                .create(user.id.inner(), tenant.id.inner(), &token_hash)
                .await
                .map_err(AppError::Internal)?;

            let verify_link = format!("{}/verify-email?token={raw_token}", self.app_base_url);
            let html = format!(
                "<p>Hi {},</p><p>Click the link below to verify your email address.</p><p><a href=\"{verify_link}\">{verify_link}</a></p>",
                user.first_name
            );
            if let Err(e) = self.email.send(&user.email, "Verify your LogisticOS email", &html).await {
                tracing::warn!(error = %e, user_id = %user.id, "Failed to send verification email");
            }
        }
        Ok(())
    }

    pub async fn register(&self, cmd: crate::application::commands::RegisterCommand) -> AppResult<()> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        // The phone-derived namespace is not claimable with a password.
        //
        // `<digits>@customer.logisticos.app` / `@driver…` are minted by the OTP
        // path from a verified phone number. This endpoint is public, so
        // without this check someone could register one of those addresses
        // with a password of their choosing and take the identity that phone
        // number resolves to within the tenant. Nobody owns these addresses —
        // no mail is deliverable to them — so there is no legitimate reason to
        // register one.
        if is_synthesized_login_email(&cmd.email) {
            return Err(AppError::Validation(
                "That email domain is reserved for phone sign-in. Use the OTP flow instead.".into(),
            ));
        }

        let tenant = self.tenant_repo.find_by_slug(&cmd.tenant_slug).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Tenant", id: cmd.tenant_slug.clone() })?;

        // Check if email already registered for this tenant.
        let existing = self.user_repo.find_by_email(&tenant.id, &cmd.email).await
            .map_err(AppError::Internal)?;
        if existing.is_some() {
            return Err(AppError::Conflict("Email already registered".into()));
        }

        let password_hash = logisticos_auth::password::hash_password(&cmd.password)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;

        // Assign role based on email convention:
        // - *@customer.logisticos.app → customer
        // - everything else defaults to driver (invite flow assigns explicit roles)
        let role = if cmd.email.ends_with("@customer.logisticos.app") {
            "customer"
        } else {
            "driver"
        };
        let user = crate::domain::entities::User::new(
            tenant.id.clone(),
            cmd.email.clone(),
            password_hash,
            cmd.first_name,
            cmd.last_name,
            vec![role.to_owned()],
        );

        // Deliberately no auto-verification here. The OTP sign-in path creates
        // its own users and sets email_verified itself ("OTP-verified phone =
        // verified identity"); nothing phone-derived reaches this function.

        self.user_repo.save(&user).await.map_err(AppError::Internal)?;

        // Send verification email (skipped in dev for customer accounts).
        if !user.email_verified {
            self.send_verification_email(crate::application::commands::SendVerificationEmailCommand {
                tenant_slug: cmd.tenant_slug,
                email: cmd.email,
            }).await?;
        }

        tracing::info!(user_id = %user.id, tenant_id = %tenant.id, "User registered");
        Ok(())
    }

    pub async fn verify_email(&self, cmd: crate::application::commands::VerifyEmailCommand) -> AppResult<()> {
        let token_hash = sha2_hash(cmd.token.as_bytes());

        let (user_id, _tenant_id) = self.email_verification_token_repo
            .claim_token(&token_hash).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::Unauthorized("Invalid or expired verification token".into()))?;

        let user_id_typed = logisticos_types::UserId::from_uuid(user_id);
        let mut user = self.user_repo.find_by_id(&user_id_typed).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "User", id: user_id.to_string() })?;

        user.email_verified = true;
        user.updated_at = chrono::Utc::now();
        self.user_repo.save(&user).await.map_err(AppError::Internal)?;

        tracing::info!(user_id = %user_id, "Email verified");
        Ok(())
    }

    // ─── OTP-based authentication (driver app + customer app) ────────────────

    pub async fn otp_send(&self, cmd: OtpSendCommand) -> AppResult<()> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        let (Some(key_id), Some(identifier)) = (cmd.otp_key_id(), cmd.identifier()) else {
            return Err(AppError::Validation("exactly one of phone_number or email is required".into()));
        };
        otp_registration_role(cmd.role.as_deref())?;

        // Generate a 6-digit OTP
        use rand::Rng;
        let otp: String = format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32));

        let stored = self.redis_cache.store_otp(&key_id, &otp).await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Redis: {e}")))?;
        if !stored {
            // AppError has no 429 variant.
            return Err(AppError::BusinessRule(
                "Too many codes requested. Please try again in a few minutes.".into(),
            ));
        }

        if cmd.email.is_some() {
            // Email-based OTP — publish to engagement engine for delivery.
            let event = Event::new(
                "identity",
                topics::OTP_REQUESTED,
                uuid::Uuid::nil(), // tenant unknown before verify; engagement ignores this for OTP
                OtpRequested { email: identifier.to_owned(), otp_code: otp.clone(), phone_number: String::new() },
            );
            match self.kafka.publish_event(topics::OTP_REQUESTED, &event).await {
                Ok(_) => tracing::info!(identifier = %identifier, "OTP_REQUESTED published to engagement engine"),
                Err(e) => {
                    tracing::warn!(identifier = %identifier, error = %e,
                        "Failed to publish OTP_REQUESTED — falling back to direct email");
                    let html = format!(
                        "<p>Your one-time verification code is: <strong>{otp}</strong></p>\
                         <p>This code expires in 5 minutes. Do not share it with anyone.</p>",
                    );
                    if let Err(mail_err) = self.email.send(identifier, "Your CargoMarket verification code", &html).await {
                        tracing::error!(identifier = %identifier, error = %mail_err,
                            "Kafka and direct email both failed — OTP not delivered");
                    }
                }
            }
        } else {
            // Phone-based OTP — publish to engagement engine for SMS delivery.
            let event = Event::new(
                "identity",
                topics::OTP_REQUESTED,
                uuid::Uuid::nil(),
                OtpRequested { email: String::new(), otp_code: otp.clone(), phone_number: identifier.to_owned() },
            );
            match self.kafka.publish_event(topics::OTP_REQUESTED, &event).await {
                Ok(_) => tracing::info!(identifier = %identifier, "OTP_REQUESTED (phone) published to engagement engine"),
                Err(e) => {
                    tracing::error!(identifier = %identifier, error = %e,
                        "Failed to publish phone OTP_REQUESTED — SMS not delivered");
                }
            }
        }

        // The code itself is a credential. Logged only when the development
        // shortcut is explicitly enabled — never merely because APP__ENV is
        // something other than "production".
        if dev_otp_enabled() {
            tracing::info!(identifier = %identifier, otp = %otp, "OTP generated (123456 also accepted)");
        }

        Ok(())
    }


    pub async fn otp_verify(&self, cmd: OtpVerifyCommand) -> AppResult<OtpVerifyResult> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        let (Some(key_id), Some(identifier)) = (cmd.otp_key_id(), cmd.identifier()) else {
            return Err(AppError::Validation("exactly one of phone_number or email is required".into()));
        };
        let role = otp_registration_role(cmd.role.as_deref())?;

        let tenant_slug = cmd.tenant_slug.as_deref().unwrap_or("demo");

        // Opt-in only — see dev_otp_enabled().
        let otp_valid = if dev_otp_enabled() && cmd.otp_code == "123456" {
            true
        } else {
            self.redis_cache.verify_otp(&key_id, &cmd.otp_code).await
                .map_err(|e| AppError::Internal(anyhow::anyhow!("Redis: {e}")))?
        };

        if !otp_valid {
            return Err(AppError::Unauthorized("Invalid or expired OTP".into()));
        }

        // Resolve tenant
        let tenant = self.tenant_repo
            .find_by_slug(tenant_slug).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Tenant", id: tenant_slug.to_owned() })?;

        if !tenant.is_active {
            return Err(AppError::Unauthorized("Invalid or expired OTP".into()));
        }

        // ── Email-based OTP: look up directly by email ───────────────────────
        // Short-circuit the phone-based lookup path for email logins (customer app,
        // ops portal). The OTP was keyed on the email address in otp_send.
        let user = if let Some(ref email_addr) = cmd.email {
            self.user_repo
                .find_by_email(&tenant.id, email_addr).await
                .map_err(AppError::Internal)?
                .ok_or_else(|| AppError::NotFound { resource: "User", id: email_addr.clone() })?
        } else {
            // ── Phone-based OTP ───────────────────────────────────────────────
            // Normalise the phone number to E.164 before any lookup.
            let normalised_phone = crate::application::services::tenant_service::normalise_phone(
                cmd.phone_number.as_deref().unwrap_or_default()
            );

            // ── Step 1: try to find a pre-registered user by phone ───────────────
            // Partner portal admin registers drivers with a real email + phone.
            // The phone is stored on identity.users so the Driver App can log in
            // without the driver ever knowing their email address.
            if let Some(pre_registered) = self.user_repo
                .find_by_phone(&tenant.id, &normalised_phone)
                .await
                .map_err(AppError::Internal)?
            {
                tracing::info!(
                    user_id = %pre_registered.id,
                    phone = %normalised_phone,
                    "OTP login: resolved pre-registered user by phone"
                );
                pre_registered
            } else {
                // ── Step 2: fall back to synthetic-email find-or-create ──────────
                // Handles self-registering customers and dev/test drivers that were
                // never pre-registered through the Partner portal.
                //
                // For `role=driver`, hitting this branch is almost always a bug:
                // it means a partner-onboarded driver couldn't be resolved by phone
                // (most often because their `users.phone_number` is NULL or stored
                // in a non-E.164 format). The fallback then creates a *shadow*
                // identity user, and driver-ops `find_or_create_driver` keeps
                // creating "Driver" stub rows — the real onboarded driver row
                // stays offline forever. Surface it loudly in production logs so
                // ops can spot the data drift instead of staring at a healthy app
                // that's silently invisible to dispatch.
                if role == "driver" {
                    tracing::warn!(
                        phone = %normalised_phone,
                        tenant_id = %tenant.id,
                        "OTP login: no pre-registered driver found by phone — falling through to synthetic-email auto-create. This produces a shadow user; the partner-onboarded driver row will not be touched. Backfill identity.users.phone_number for this driver."
                    );
                }
                let digits: String = normalised_phone.chars().filter(|c| c.is_ascii_digit()).collect();
                let (email, first_name) = match role {
                    "customer" => (format!("{digits}@customer.logisticos.app"), "Customer".to_owned()),
                    _ => (format!("{digits}@driver.logisticos.app"), "Driver".to_owned()),
                };

                match self.user_repo.find_by_email(&tenant.id, &email).await.map_err(AppError::Internal)? {
                    Some(u) => u,
                    None => {
                        // Nobody is told this password: the account signs in by code.
                        let password = format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
                        let password_hash = logisticos_auth::password::hash_password(&password)
                            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
                        let mut new_user = crate::domain::entities::User::new(
                            tenant.id.clone(),
                            email.clone(),
                            password_hash,
                            first_name,
                            digits.clone(),
                            vec![role.to_owned()],
                        );
                        new_user.email_verified = true; // OTP-verified phone = verified identity
                        new_user.phone_number = Some(normalised_phone.clone());
                        self.user_repo.save(&new_user).await.map_err(AppError::Internal)?;
                        tracing::info!(user_id = %new_user.id, phone = %normalised_phone, role = %role, "Auto-registered user via OTP");
                        new_user
                    }
                }
            }
        };

        if !user.is_active {
            tracing::warn!(user_id = %user.id, tenant_id = %tenant.id,
                "one-time code refused: the account is deactivated");
            return Err(AppError::Unauthorized("Invalid or expired OTP".into()));
        }
        if !otp_may_open(&user.roles) {
            tracing::warn!(user_id = %user.id, tenant_id = %tenant.id,
                "one-time code refused: the account holds a staff role");
            // Worded like a wrong code, so it does not point out staff accounts.
            return Err(AppError::Unauthorized("Invalid or expired OTP".into()));
        }

        // Issue tokens
        let permissions: Vec<String> = user.roles.iter()
            .flat_map(|r| default_permissions_for_role(r))
            .map(|p| p.to_owned())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        let tier_str = format!("{:?}", tenant.subscription_tier).to_lowercase();
        let enabled_features = self.features_for_tier(&tier_str).await;
        let pid = self.partner_id_for(tenant.id.inner(), &user).await?;
        let claims = Claims::new(
            user.id.inner(), tenant.id.inner(),
            tenant.slug.clone(),
            tier_str,
            user.email.clone(), user.roles.clone(), permissions,
            self.jwt.access_expiry_seconds(),
        )
        .with_features(enabled_features)
        .with_phone(user.phone_number.clone())
        .with_currency(tenant.currency.clone())
        .with_partner(pid);
        let refresh_claims = logisticos_auth::claims::RefreshClaims::new(
            user.id.inner(), tenant.id.inner(), self.jwt.refresh_expiry_seconds(),
        );

        let access_token = self.jwt.issue_access_token(claims)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
        let refresh_token = self.jwt.issue_refresh_token(refresh_claims)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;

        tracing::info!(user_id = %user.id, tenant_id = %tenant.id, identifier = %identifier, "OTP login successful");

        Ok(OtpVerifyResult {
            access_token,
            refresh_token,
            driver_id: user.id.inner().to_string(),
            tenant_id: tenant.id.inner().to_string(),
            expires_in: self.jwt.access_expiry_seconds(),
            token_type: "Bearer".into(),
        })
    }

    // ─── Firebase → LogisticOS JWT exchange ──────────────────────────────────
    //
    // Called by the landing app (server-side) after it has verified the
    // Firebase ID token. Mints a LogisticOS access + refresh JWT bound to the
    // user's tenant, provisioning a draft tenant on first merchant sign-in and
    // auto-linking customers via signed white-label partner context.

    pub async fn exchange_firebase(&self, cmd: ExchangeFirebaseCommand) -> AppResult<ExchangeFirebaseResult> {
        use validator::Validate;
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        // 1. Existing identity → mint directly for the linked user.
        if let Some(identity) = self
            .auth_identity_repo
            .find_by_provider_subject(AuthProvider::Firebase, &cmd.firebase_uid)
            .await
            .map_err(AppError::Internal)?
        {
            if let Some(slug) = cmd.vendor_company.as_deref() {
                self.require_vendor_of(&identity.user_id, slug).await?;
            }
            return self.mint_for_existing_user(identity.user_id, &cmd.role).await;
        }

        // A first link, invitation, application or new account needs a proven address.
        if !cmd.email_verified {
            return Err(AppError::Unauthorized("Firebase email not verified".into()));
        }

        // 2. A store login that has signed in owns its address: nothing else is
        //    linked or provisioned on it. A pending invite changes nothing here.
        if cmd.role != "partner" {
            if let Some(store) = self.user_repo.find_store_user_by_email(&cmd.email).await.map_err(AppError::Internal)? {
                if self.has_signed_in(&store).await? {
                    return Err(AppError::Forbidden { resource: "role_mismatch".into() });
                }
            }
        }

        if let Some(invitation_id) = cmd.accept_invitation_id {
            return self.join_by_invitation(&cmd, invitation_id).await;
        }

        // Someone invited is asked to join before anything is created for them.
        if matches!(cmd.role.as_str(), "merchant" | "admin" | "partner" | "tenant_admin")
            && !self.user_repo.email_is_held(&cmd.email).await.map_err(AppError::Internal)?
            && !self.invitations.for_email(&cmd.email).await?.is_empty()
        {
            return Err(refused("invitation_pending"));
        }

        if let Some(slug) = cmd.vendor_company.as_deref() {
            return self.sign_up_vendor(&cmd, slug).await;
        }

        // 3. No identity yet → lazy onboarding by role.
        match cmd.role.as_str() {
            "merchant" => self.provision_draft_merchant(&cmd).await,
            "customer" => self.provision_partner_customer(&cmd).await,
            // Invited admins and partners already have an identity row created by
            // `invite_user`. On first Firebase sign-in they have no auth_identity
            // link yet. Find their row by email (cross-tenant), validate the role
            // matches, create the link, then mint tokens normally.
            "admin" | "partner" | "tenant_admin" => self.link_invited_user(&cmd).await,
            other => Err(AppError::Validation(format!("unknown role: {other}"))),
        }
    }

    async fn require_vendor_of(&self, user_id: &logisticos_types::UserId, slug: &str) -> AppResult<()> {
        let user = self.user_repo.find_by_id(user_id).await.map_err(AppError::Internal)?;
        let company = self.tenant_repo.find_by_slug(slug).await.map_err(AppError::Internal)?;
        match (user, company) {
            (Some(u), Some(c)) if u.tenant_id == c.id && u.roles.iter().any(|r| r == VENDOR_ROLE) => Ok(()),
            _ => Err(refused("email_in_use")),
        }
    }

    async fn join_by_invitation(
        &self,
        cmd: &ExchangeFirebaseCommand,
        invitation_id: uuid::Uuid,
    ) -> AppResult<ExchangeFirebaseResult> {
        let outcome = self
            .invitations
            .accept(invitation_id, &cmd.email, AuthProvider::Firebase, &cmd.firebase_uid)
            .await?;
        match outcome {
            AcceptOutcome::Joined(user) => {
                publish_user_created(&self.kafka, &user).await;
                self.mint_for_existing_user(user.id.clone(), &cmd.role).await
            }
            AcceptOutcome::Gone => Err(refused("invitation_gone")),
            AcceptOutcome::EmailTaken => Err(refused("email_in_use")),
        }
    }

    async fn sign_up_vendor(
        &self,
        cmd: &ExchangeFirebaseCommand,
        slug: &str,
    ) -> AppResult<ExchangeFirebaseResult> {
        let tenant = company_taking_vendors(self.tenant_repo.as_ref(), slug)
            .await?
            .ok_or_else(|| refused("signup_closed"))?;
        let roles = vec![VENDOR_ROLE.to_owned()];
        if !portal_allows(&roles, &cmd.role) {
            return Err(refused("role_mismatch"));
        }

        let email = cmd.email.trim().to_lowercase();
        let name = cmd.display_name.as_deref().map(str::trim).unwrap_or_default();
        let (first_name, last_name) = name.split_once(' ').unwrap_or((name, ""));
        // As for any invited user: a password nobody knows.
        let password_hash = hash_password(&generate_temp_password())
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
        let mut user = User::new(
            tenant.id.clone(),
            email.clone(),
            password_hash,
            first_name.to_owned(),
            last_name.trim().to_owned(),
            roles,
        );
        user.email_verified = true;
        let identity = AuthIdentity::new(user.id.clone(), AuthProvider::Firebase, cmd.firebase_uid.clone(), email);

        let outcome = self
            .user_repo
            .insert_vendor(&user, &identity, VENDOR_SIGNUPS_PER_HOUR)
            .await
            .map_err(AppError::Internal)?;
        match outcome {
            VendorOutcome::Joined(joined) => {
                publish_user_created(&self.kafka, &joined).await;
                tracing::info!(tenant_id = %tenant.id, user_id = %joined.id, "Vendor signed up");
                self.mint_for_existing_user(joined.id.clone(), &cmd.role).await
            }
            VendorOutcome::Busy => Err(refused("signup_busy")),
            VendorOutcome::EmailTaken => Err(refused("email_in_use")),
        }
    }

    async fn has_signed_in(&self, user: &User) -> AppResult<bool> {
        let identities = self.auth_identity_repo.list_for_user(&user.id).await.map_err(AppError::Internal)?;
        Ok(!identities.is_empty())
    }

    async fn link_invited_user(
        &self,
        cmd: &ExchangeFirebaseCommand,
    ) -> AppResult<ExchangeFirebaseResult> {
        // A store login that has signed in keeps its address whatever is added
        // later. A pending one is used only through the partner option, and
        // only when no other account is on the address.
        let store = self.user_repo.find_store_user_by_email(&cmd.email).await.map_err(AppError::Internal)?;
        let claimed = match &store {
            Some(s) => self.has_signed_in(s).await?,
            None => false,
        };
        let user = match store {
            Some(s) if claimed => Some(s),
            pending => self
                .user_repo
                .find_non_store_user_by_email(&cmd.email)
                .await
                .map_err(AppError::Internal)?
                .or_else(|| pending.filter(|_| cmd.role == "partner")),
        }
        .ok_or_else(|| AppError::Forbidden { resource: "user_not_invited".into() })?;

        if !user.is_active {
            return Err(AppError::Unauthorized("Account inactive".into()));
        }

        // Ensure the user actually holds the role the portal is requesting.
        let requested_role = &cmd.role;
        let holds = match requested_role.as_str() {
            _ if is_store_user(&user.roles) => true,
            "admin" | "tenant_admin" => user.roles.iter().any(|r| STAFF_ROLES.contains(&r.as_str())),
            other => user.roles.iter().any(|r| r == other),
        };
        if !holds || !portal_allows(&user.roles, requested_role) {
            return Err(AppError::Forbidden { resource: "role_mismatch".into() });
        }

        let tenant = self
            .tenant_repo
            .find_by_id(&user.tenant_id)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("invited user points to missing tenant")))?;

        if !tenant.is_active {
            return Err(AppError::BusinessRule("Tenant account is suspended".into()));
        }

        let identity = AuthIdentity::new(
            user.id.clone(),
            AuthProvider::Firebase,
            cmd.firebase_uid.clone(),
            cmd.email.clone(),
        );
        if is_store_user(&user.roles) && !claimed {
            if !self.auth_identity_repo.insert_claiming_address(&identity, &cmd.email).await.map_err(AppError::Internal)? {
                return Err(AppError::BusinessRule("Please try signing in again.".into()));
            }
        } else {
            self.auth_identity_repo.insert(&identity).await.map_err(AppError::Internal)?;
        }

        tracing::info!(
            user_id = %user.id,
            tenant_id = %tenant.id,
            firebase_uid = %cmd.firebase_uid,
            role = %requested_role,
            "Linked Firebase UID to invited user"
        );

        let onboarding_required = tenant.is_draft();
        let permissions: Vec<String> = if onboarding_required {
            ONBOARDING_PERMISSIONS.iter().map(|p| (*p).to_owned()).collect()
        } else {
            user.roles.iter()
                .flat_map(|r| default_permissions_for_role(r))
                .map(|p| p.to_owned())
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect()
        };

        self.build_exchange_result(&tenant, &user, permissions, onboarding_required).await
    }

    async fn mint_for_existing_user(
        &self,
        user_id: logisticos_types::UserId,
        requested_role: &str,
    ) -> AppResult<ExchangeFirebaseResult> {
        let user = self
            .user_repo
            .find_by_id(&user_id)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("auth_identity points to missing user {user_id}")))?;

        if !user.is_active {
            return Err(AppError::Unauthorized("Account inactive".into()));
        }

        if !portal_allows(&user.roles, requested_role) {
            return Err(refused("role_mismatch"));
        }

        let tenant = self
            .tenant_repo
            .find_by_id(&user.tenant_id)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("user {user_id} points to missing tenant")))?;

        if !tenant.is_active {
            return Err(AppError::BusinessRule("Tenant account is suspended".into()));
        }

        let onboarding_required = tenant.is_draft();
        let permissions = if onboarding_required {
            ONBOARDING_PERMISSIONS.iter().map(|p| (*p).to_owned()).collect()
        } else {
            user.roles.iter()
                .flat_map(|r| default_permissions_for_role(r))
                .map(|p| p.to_owned())
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect()
        };

        self.build_exchange_result(&tenant, &user, permissions, onboarding_required).await
    }

    async fn provision_draft_merchant(
        &self,
        cmd: &ExchangeFirebaseCommand,
    ) -> AppResult<ExchangeFirebaseResult> {
        // Slug: draft-<first 8 chars of firebase uid>. Firebase UIDs are 28
        // chars of alphanumerics, already RFC-safe for a slug.
        let uid_prefix: String = cmd
            .firebase_uid
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase();
        if uid_prefix.len() < 4 {
            return Err(AppError::Validation("firebase_uid too short for draft slug".into()));
        }
        let slug = format!("draft-{uid_prefix}");

        let tenant = Tenant::new_draft(slug.clone(), cmd.email.clone());
        self.tenant_repo.save(&tenant).await.map_err(AppError::Internal)?;

        let (first_name, last_name) = split_display_name(cmd.display_name.as_deref(), &cmd.email);
        let mut user = crate::domain::entities::User::new(
            tenant.id.clone(),
            cmd.email.clone(),
            String::new(), // no password — Firebase is the sole credential
            first_name,
            last_name,
            // Alone in a tenant of their own, so its billing is theirs to read.
            vec!["merchant".to_owned(), "merchant_owner".to_owned()],
        );
        user.email_verified = true; // Firebase already verified the email
        self.user_repo.save(&user).await.map_err(AppError::Internal)?;

        let identity = AuthIdentity::new(
            user.id.clone(),
            AuthProvider::Firebase,
            cmd.firebase_uid.clone(),
            cmd.email.clone(),
        );
        self.auth_identity_repo.insert(&identity).await.map_err(AppError::Internal)?;

        tracing::info!(
            tenant_id = %tenant.id,
            user_id = %user.id,
            firebase_uid = %cmd.firebase_uid,
            "Provisioned draft merchant tenant via Firebase exchange"
        );

        let permissions = ONBOARDING_PERMISSIONS.iter().map(|p| (*p).to_owned()).collect();
        self.build_exchange_result(&tenant, &user, permissions, true).await
    }

    async fn provision_partner_customer(
        &self,
        cmd: &ExchangeFirebaseCommand,
    ) -> AppResult<ExchangeFirebaseResult> {
        let partner_slug = cmd.partner_slug.as_deref().ok_or_else(|| AppError::Forbidden {
            resource: "tenant_required".into(),
        })?;
        let partner_sig = cmd.partner_sig.as_deref().ok_or_else(|| AppError::Forbidden {
            resource: "tenant_required".into(),
        })?;

        verify_partner_signature(partner_slug, &cmd.firebase_uid, partner_sig)?;

        let tenant = self
            .tenant_repo
            .find_by_slug(partner_slug)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::Forbidden { resource: "tenant_required".into() })?;

        if !tenant.is_active || tenant.is_draft() {
            return Err(AppError::Forbidden { resource: "tenant_required".into() });
        }

        // Find-or-create user in the partner tenant.
        let user = match self
            .user_repo
            .find_by_email(&tenant.id, &cmd.email)
            .await
            .map_err(AppError::Internal)?
        {
            // This company's own pending store invite: never made a customer.
            Some(u) if is_store_user(&u.roles) => {
                return Err(AppError::Forbidden { resource: "role_mismatch".into() });
            }
            Some(u) if !u.is_active => return Err(AppError::Unauthorized("Account inactive".into())),
            Some(u) if !portal_allows(&u.roles, &cmd.role) => return Err(refused("role_mismatch")),
            Some(u) => u,
            None => {
                let (first_name, last_name) = split_display_name(cmd.display_name.as_deref(), &cmd.email);
                let mut new_user = crate::domain::entities::User::new(
                    tenant.id.clone(),
                    cmd.email.clone(),
                    String::new(),
                    first_name,
                    last_name,
                    vec!["customer".to_owned()],
                );
                new_user.email_verified = true;
                self.user_repo.save(&new_user).await.map_err(AppError::Internal)?;
                new_user
            }
        };

        let identity = AuthIdentity::new(
            user.id.clone(),
            AuthProvider::Firebase,
            cmd.firebase_uid.clone(),
            cmd.email.clone(),
        );
        self.auth_identity_repo.insert(&identity).await.map_err(AppError::Internal)?;

        tracing::info!(
            tenant_id = %tenant.id,
            user_id = %user.id,
            partner_slug = %partner_slug,
            "Linked Firebase customer to partner tenant"
        );

        let permissions: Vec<String> = user.roles.iter()
            .flat_map(|r| default_permissions_for_role(r))
            .map(|p| p.to_owned())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        self.build_exchange_result(&tenant, &user, permissions, false).await
    }

    async fn build_exchange_result(
        &self,
        tenant: &Tenant,
        user: &crate::domain::entities::User,
        permissions: Vec<String>,
        onboarding_required: bool,
    ) -> AppResult<ExchangeFirebaseResult> {
        if !user.is_active {
            return Err(AppError::Unauthorized("Account inactive".into()));
        }
        let tier_str = format!("{:?}", tenant.subscription_tier).to_lowercase();
        let enabled_features = if onboarding_required {
            Vec::new()
        } else {
            self.features_for_tier(&tier_str).await
        };
        let pid = self.partner_id_for(tenant.id.inner(), user).await?;
        let claims = Claims::new(
            user.id.inner(),
            tenant.id.inner(),
            tenant.slug.clone(),
            tier_str,
            user.email.clone(),
            user.roles.clone(),
            permissions,
            self.jwt.access_expiry_seconds(),
        )
        .with_onboarding(onboarding_required)
        .with_features(enabled_features)
        .with_phone(user.phone_number.clone())
        .with_currency(tenant.currency.clone())
        .with_partner(pid);
        let refresh_claims = logisticos_auth::claims::RefreshClaims::new(
            user.id.inner(),
            tenant.id.inner(),
            self.jwt.refresh_expiry_seconds(),
        );

        let access_token = self.jwt.issue_access_token(claims)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
        let refresh_token = self.jwt.issue_refresh_token(refresh_claims)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;

        if let Err(e) = self.user_repo.record_login(&user.id, &user.password_hash, chrono::Utc::now()).await {
            tracing::warn!(err = %e, user_id = %user.id, "could not record the sign-in time");
        }

        Ok(ExchangeFirebaseResult {
            access_token,
            refresh_token,
            expires_in: self.jwt.access_expiry_seconds(),
            token_type: "Bearer".into(),
            user: ExchangedUser {
                id:                  user.id.inner().to_string(),
                tenant_id:            tenant.id.inner().to_string(),
                tenant_slug:          tenant.slug.clone(),
                email:                user.email.clone(),
                roles:                user.roles.clone(),
                onboarding_required,
            },
        })
    }
}

/// Turn a membership state into the `pid` a token carries, or refuse.
fn pid_from_binding(binding: PartnerBinding) -> AppResult<Option<uuid::Uuid>> {
    match binding {
        PartnerBinding::Active(carrier_id) => Ok(Some(carrier_id)),
        PartnerBinding::Unbound => Ok(None),
        PartnerBinding::SuspendedOnly => Err(AppError::PartnerMembershipInactive),
    }
}

/// Verify the HMAC-SHA256 signature a white-label partner includes when
/// deep-linking a customer into their tenant:
///
/// Fenced as `text`. A four-space indent is Markdown's *other* code-block
/// syntax, and rustdoc compiles those as Rust too — so this pseudocode was
/// failing identity's doc-test job just as surely as an untagged fence would.
///
/// ```text
/// mac = HMAC-SHA256(LOGISTICOS_PARTNER_HMAC_SECRET, "<partner_slug>:<firebase_uid>")
/// sig = base64url(mac)
/// ```
fn verify_partner_signature(partner_slug: &str, firebase_uid: &str, sig_b64: &str) -> AppResult<()> {
    use base64::Engine;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let secret = std::env::var("LOGISTICOS_PARTNER_HMAC_SECRET")
        .map_err(|_| AppError::Internal(anyhow::anyhow!("LOGISTICOS_PARTNER_HMAC_SECRET not set")))?;

    let provided = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(sig_b64.as_bytes())
        .map_err(|_| AppError::Forbidden { resource: "tenant_required".into() })?;

    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes())
        .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
    mac.update(partner_slug.as_bytes());
    mac.update(b":");
    mac.update(firebase_uid.as_bytes());

    mac.verify_slice(&provided)
        .map_err(|_| AppError::Forbidden { resource: "tenant_required".into() })?;
    Ok(())
}

fn split_display_name(display_name: Option<&str>, email: &str) -> (String, String) {
    if let Some(name) = display_name.filter(|s| !s.trim().is_empty()) {
        let mut parts = name.trim().splitn(2, ' ');
        let first = parts.next().unwrap_or("").to_owned();
        let last = parts.next().unwrap_or("").to_owned();
        return (first, last);
    }
    let local = email.split('@').next().unwrap_or(email);
    (local.to_owned(), String::new())
}

pub(crate) fn sha2_hash(data: &[u8]) -> String {
    use sha2::{Sha256, Digest};
    let mut hasher = Sha256::new();
    hasher.update(data);
    let result = hasher.finalize();
    result.iter().fold(String::new(), |mut s, b| { write!(s, "{b:02x}").ok(); s })
}

#[cfg(test)]
mod dev_otp_gate_tests {
    use super::dev_otp_enabled;

    /// These mutate process-wide env, so they run in one test to keep the
    /// ordering deterministic — separate #[test] fns race each other.
    #[test]
    fn the_development_otp_shortcut_fails_closed() {
        // SAFETY: single-threaded within this test; no other test reads these.
        unsafe {
            std::env::remove_var("AUTH__ALLOW_DEV_OTP");
            std::env::remove_var("APP__ENV");
        }
        assert!(!dev_otp_enabled(), "unset must mean OFF — this was the bug: an \
             absent APP__ENV read as non-production and enabled the bypass");

        unsafe { std::env::set_var("APP__ENV", "development") }
        assert!(
            !dev_otp_enabled(),
            "a development environment alone must NOT enable it — the live VPS \
             runs APP__ENV=development and was accepting 123456 from the internet"
        );

        unsafe { std::env::set_var("AUTH__ALLOW_DEV_OTP", "true") }
        assert!(dev_otp_enabled(), "explicit opt-in in a dev environment enables it");

        // Production wins over the opt-in, so shipping the flag by accident is
        // still not enough to open it.
        unsafe { std::env::set_var("APP__ENV", "production") }
        assert!(!dev_otp_enabled(), "production must refuse even when opted in");

        unsafe {
            std::env::set_var("APP__ENV", "development");
            std::env::set_var("AUTH__ALLOW_DEV_OTP", "yes");
        }
        assert!(!dev_otp_enabled(), "only 'true'/'1' count — a typo means OFF");

        unsafe {
            std::env::remove_var("AUTH__ALLOW_DEV_OTP");
            std::env::remove_var("APP__ENV");
        }
    }
}

#[cfg(test)]
mod synthesized_email_tests {
    use super::is_synthesized_login_email;

    /// These belong to the OTP path, which mints them from a verified phone
    /// number. `register()` refuses them so the namespace cannot be claimed
    /// with a password.
    #[test]
    fn phone_derived_addresses_are_recognised() {
        assert!(is_synthesized_login_email("639170000123@customer.logisticos.app"));
        assert!(is_synthesized_login_email("971553604321@driver.logisticos.app"));
    }

    /// A real address registers normally.
    #[test]
    fn real_addresses_are_not() {
        assert!(!is_synthesized_login_email("eduard@example.com"));
        assert!(!is_synthesized_login_email("admin@demo.com"));
        // Near-misses: the suffix has to be the actual domain, not a prefix of
        // some other host that merely starts the same way.
        assert!(!is_synthesized_login_email("x@customer.logisticos.app.evil.com"));
        assert!(!is_synthesized_login_email("x@notcustomer.logisticos.app.co"));
    }
}

#[cfg(test)]
mod partner_binding_tests {
    use super::*;
    use crate::domain::repositories::PartnerBinding;

    #[test]
    fn active_membership_still_issues_pid() {
        let c = uuid::Uuid::new_v4();
        assert_eq!(pid_from_binding(PartnerBinding::Active(c)).unwrap(), Some(c));
    }

    #[test]
    fn no_membership_unchanged() {
        assert_eq!(pid_from_binding(PartnerBinding::Unbound).unwrap(), None);
    }

    #[test]
    fn suspended_only_membership_refuses_token() {
        let err = pid_from_binding(PartnerBinding::SuspendedOnly).unwrap_err();
        assert!(matches!(err, AppError::PartnerMembershipInactive), "{err:?}");
    }

    /// All four token sites must resolve the partner through the one helper that
    /// refuses, never straight from the repository.
    #[test]
    fn token_sites_resolve_partner_through_the_refusing_helper() {
        let src = include_str!("auth_service.rs");
        let production = src.split("#[cfg(test)]").next().expect("production part");
        assert_eq!(production.matches("self.partner_id_for(").count(), 4);
        assert_eq!(production.matches("find_active(").count(), 0, "token code must use binding()");
    }
}

#[cfg(test)]
mod partner_context_tests {
    /// Every place that mints an access token must bind it to the user's partner.
    /// A fifth token site added without `.with_partner(` would hand a store user
    /// an unscoped token. Counts only production code: this module's own text
    /// would otherwise match the patterns it searches for.
    #[test]
    fn every_token_site_sets_partner_context() {
        let src = include_str!("auth_service.rs");
        let production = src.split("#[cfg(test)]").next().expect("source has a production part");
        let sites = production.matches("let claims = Claims::new(").count();
        let bound = production.matches(".with_partner(").count();
        assert!(sites >= 4, "expected the four known token sites, found {sites}");
        assert_eq!(sites, bound, "{sites} token sites but {bound} bind a partner");
    }
}
