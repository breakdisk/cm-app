pub mod addresses;
pub mod auth;
pub mod branding;
pub mod invitations;
pub mod partner_memberships;
pub mod platform;
pub mod pricing_features;
pub mod team;
pub mod tenants;
pub mod users;
pub mod api_keys;
pub mod audit_log;
pub mod health;
pub mod push_tokens;

use axum::{Router, routing::{delete, get, patch, post, put}};
use std::sync::Arc;
use crate::application::services::{auth_service::AuthService, tenant_service::TenantService, api_key_service::ApiKeyService, invitation_service::InvitationService, profile_service::ProfileService, platform_auth::PlatformAuthService, platform_service::PlatformService};

pub struct AppState {
    pub auth_service: Arc<AuthService>,
    pub tenant_service: Arc<TenantService>,
    pub profile_service: Arc<ProfileService>,
    pub api_key_service: Arc<ApiKeyService>,
    pub invitation_service: Arc<InvitationService>,
    pub platform_auth: Arc<PlatformAuthService>,
    pub platform_service: Arc<PlatformService>,
    pub jwt: Arc<logisticos_auth::jwt::JwtService>,
    pub reset_token_repo: Arc<crate::infrastructure::db::user_repo::PgPasswordResetTokenRepository>,
    pub email_verification_token_repo: Arc<crate::infrastructure::db::user_repo::PgEmailVerificationTokenRepository>,
    pub push_token_repo: Arc<crate::infrastructure::db::push_token_repo::PgPushTokenRepository>,
    pub audit_log: Arc<crate::infrastructure::db::audit_log_repo::PgAuditLogRepository>,
    pub address_repo: Arc<dyn crate::domain::repositories::PickupAddressRepository>,
    pub branding_repo: Arc<dyn crate::domain::repositories::BrandingRepository>,
    pub pricing_feature_repo: Arc<dyn crate::domain::repositories::PricingFeatureRepository>,
    pub partner_membership_repo: Arc<dyn crate::domain::repositories::PartnerMembershipRepository>,
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        // Health
        .route("/health", get(health::health))
        .route("/ready",  get(health::ready))
        .route("/metrics", get(health::metrics))
        // Auth (public — no JWT required)
        .route("/v1/auth/login",                    post(auth::login))
        .route("/v1/auth/refresh",                  post(auth::refresh))
        .route("/v1/auth/logout",                   post(auth::logout))
        .route("/v1/auth/forgot-password",          post(auth::forgot_password))
        .route("/v1/auth/reset-password",           post(auth::reset_password))
        .route("/v1/auth/send-verification-email",  post(auth::send_verification_email))
        .route("/v1/auth/verify-email",             post(auth::verify_email))
        // OTP auth (driver app + customer app)
        .route("/v1/auth/otp/send",                 post(auth::send_otp))
        .route("/v1/auth/otp/verify",               post(auth::verify_otp))
        // White-label brand resolution (public — pre-login screens, subdomain/host routing)
        .route("/v1/public/branding", get(branding::get_public_branding))
        .merge(logisticos_auth::internal::protect(Router::new()
            .route("/internal/push-tokens", get(push_tokens::list_push_tokens_internal))))
        .merge(internal_router())
        .merge(platform_router(&state))
        // Protected routes
        .nest("/v1", protected_router(state.clone()))
        .with_state(state)
}

/// Routes reachable only from the internal network with a shared secret.
/// Used by the landing app's server-side route handler to exchange a
/// verified Firebase ID token for a LogisticOS JWT. The api-gateway must
/// strip `X-Internal-Secret` on ingress so the header can never reach this
/// scope from the public internet.
///
/// Always enforced: these mint sessions and grant tiers, and their callers have
/// always sent the secret, so `INTERNAL_AUTH_MODE=report` must not open them.
fn internal_router() -> Router<Arc<AppState>> {
    use logisticos_auth::internal::{protect_with, secret, InternalGuard};
    protect_with(Router::new()
        .route("/v1/internal/auth/exchange-firebase", post(auth::exchange_firebase))
        // The gateway, for a request that carries an API key.
        .route("/v1/internal/auth/exchange-api-key", post(api_keys::exchange_internal))
        // Platform staff, who belong to no company.
        .route("/v1/internal/platform/lookup", post(platform::lookup_internal))
        .route("/v1/internal/auth/exchange-platform", post(platform::exchange_internal))
        // Granted by services/payments once a subscription payment is captured.
        // Not the tenant-facing `PUT /v1/tenants/:id/tier`, which requires a
        // permission no role holds -- see `tenants::set_tier_internal`.
        .route("/v1/internal/tenants/:id/tier", put(tenants::set_tier_internal))
        // Created by carrier when it approves a store, and by the backfill.
        .route("/v1/internal/partner-memberships", post(partner_memberships::upsert_internal))
        // Carrier checks a store's manager with this; unlike the POST it never writes.
        .route("/v1/internal/partner-memberships/:user_id", get(partner_memberships::get_internal).delete(partner_memberships::remove_internal))
        // The landing app, before and after sign-in.
        .route("/v1/internal/invitations/preview", post(invitations::preview_internal))
        .route("/v1/internal/invitations/for-email", post(invitations::for_email_internal))
        .route("/v1/internal/vendor-signup/:slug", get(tenants::vendor_signup_internal))
        // Asked by services that take orders without a signed-in user.
        .route("/v1/internal/companies/:id/standing", get(tenants::standing_internal)),
        InternalGuard::new(secret(), false))
}

/// Platform staff only: no company token gets in here.
fn platform_router(state: &AppState) -> Router<Arc<AppState>> {
    let auth_layer = axum::middleware::from_fn_with_state(
        Arc::clone(&state.jwt),
        logisticos_auth::middleware::require_platform_auth,
    );
    Router::new()
        .route("/v1/platform/me", get(platform::me))
        .route("/v1/platform/companies", get(platform::companies))
        .route("/v1/platform/companies/:id", get(platform::company))
        .route("/v1/platform/companies/:id/approve", post(platform::approve))
        .route("/v1/platform/companies/:id/reject", post(platform::reject))
        .route("/v1/platform/companies/:id/restrict", post(platform::restrict))
        .route("/v1/platform/companies/:id/close", post(platform::close))
        .route("/v1/platform/companies/:id/reopen", post(platform::reopen))
        .route("/v1/platform/companies/:id/plan", put(platform::set_plan))
        .route(
            "/v1/platform/companies/:id/admin-invitation",
            post(platform::invite_admin).delete(platform::cancel_admin_invitation),
        )
        .route("/v1/platform/companies/:id/admin-invitation/renew", post(platform::renew_admin_invitation))
        .route("/v1/platform/staff", get(platform::staff).post(platform::add_staff))
        .route("/v1/platform/staff/:id", put(platform::change_staff))
        .route("/v1/platform/settings", get(platform::settings).put(platform::set_settings))
        .route_layer(auth_layer)
}

fn protected_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let auth_layer = axum::middleware::from_fn_with_state(
        Arc::clone(&state.jwt),
        logisticos_auth::middleware::require_auth,
    );
    Router::new()
        .route("/users/me",                  get(users::get_me).put(users::update_me))
        .route("/users/me/phone/code",       post(users::send_phone_code))
        .route("/users",                     get(users::list_users).post(users::invite_user))
        .route("/users/lookup",              get(users::lookup_user))
        .route("/users/:id",                 get(users::get_user))
        .route("/users/:id/invite-link",     post(users::generate_invite_link))
        .route("/users/:id/roles",           patch(users::patch_user_roles))
        .route("/pickup-addresses",              get(addresses::list).post(addresses::create))
        .route("/pickup-addresses/:id",          delete(addresses::delete))
        .route("/pickup-addresses/:id/default",  patch(addresses::set_default))
        .route("/team",                  get(team::list))
        .route("/team/:id/role",         put(team::set_role))
        .route("/team/:id/active",       put(team::set_active))
        .route("/invitations",           get(invitations::list).post(invitations::create))
        .route("/invitations/:id",       delete(invitations::cancel))
        .route("/invitations/:id/renew", post(invitations::renew))
        .route("/api-keys",        get(api_keys::list).post(api_keys::create))
        .route("/api-keys/:id",    delete(api_keys::revoke))
        .route("/push-tokens",     post(push_tokens::register_push_token).delete(push_tokens::delete_push_token))
        // Tenant self-management
        .route("/tenants/me",          get(tenants::get_self))
        .route("/tenants/me/branding", get(branding::get_self_branding).put(branding::put_self_branding))
        .route("/tenants/me/finalize", post(tenants::finalize_self))
        .route("/tenants/me/vendor-signup", get(tenants::get_vendor_signup).put(tenants::put_vendor_signup))
        .route("/tenants/:id",         put(tenants::update_tenant))
        .route("/tenants/:id/tier",    put(tenants::upgrade_tier))
        .route("/audit-log",           get(audit_log::list))
        .route("/partner-memberships/me", get(partner_memberships::get_my))
        // Pricing feature matrix — read by any authenticated user, write by admin only
        .route("/pricing/features",            get(pricing_features::list_features))
        .route("/pricing/features/active",     get(pricing_features::list_active_features))
        .route("/pricing/features/:key/tiers", put(pricing_features::set_feature_tiers))
        .layer(auth_layer)
}
