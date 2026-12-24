pub mod addresses;
pub mod auth;
pub mod branding;
pub mod partner_memberships;
pub mod pricing_features;
pub mod tenants;
pub mod users;
pub mod api_keys;
pub mod audit_log;
pub mod health;
pub mod push_tokens;

use axum::{Router, routing::{delete, get, patch, post, put}};
use std::sync::Arc;
use crate::application::services::{auth_service::AuthService, tenant_service::TenantService, api_key_service::ApiKeyService};

pub struct AppState {
    pub auth_service: Arc<AuthService>,
    pub tenant_service: Arc<TenantService>,
    pub api_key_service: Arc<ApiKeyService>,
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
        .route("/v1/auth/register",                 post(auth::register))
        .route("/v1/auth/forgot-password",          post(auth::forgot_password))
        .route("/v1/auth/reset-password",           post(auth::reset_password))
        .route("/v1/auth/send-verification-email",  post(auth::send_verification_email))
        .route("/v1/auth/verify-email",             post(auth::verify_email))
        // OTP auth (driver app + customer app)
        .route("/v1/auth/otp/send",                 post(auth::send_otp))
        .route("/v1/auth/otp/verify",               post(auth::verify_otp))
        // Tenant onboarding (public)
        .route("/v1/tenants", post(tenants::create_tenant))
        // White-label brand resolution (public — pre-login screens, subdomain/host routing)
        .route("/v1/public/branding", get(branding::get_public_branding))
        .merge(logisticos_auth::internal::protect(Router::new()
            .route("/internal/push-tokens", get(push_tokens::list_push_tokens_internal))))
        .merge(internal_router())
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
        // Granted by services/payments once a subscription payment is captured.
        // Not the tenant-facing `PUT /v1/tenants/:id/tier`, which requires a
        // permission no role holds -- see `tenants::set_tier_internal`.
        .route("/v1/internal/tenants/:id/tier", put(tenants::set_tier_internal))
        // Created by carrier when it approves a store, and by the backfill.
        .route("/v1/internal/partner-memberships", post(partner_memberships::upsert_internal))
        // Carrier checks a store's manager with this; unlike the POST it never writes.
        .route("/v1/internal/partner-memberships/:user_id", get(partner_memberships::get_internal).delete(partner_memberships::remove_internal)),
        InternalGuard::new(secret(), false))
}

fn protected_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let auth_layer = axum::middleware::from_fn_with_state(
        Arc::clone(&state.jwt),
        logisticos_auth::middleware::require_auth,
    );
    Router::new()
        .route("/users/me",                  get(users::get_me).put(users::update_me))
        .route("/users",                     get(users::list_users).post(users::invite_user))
        .route("/users/lookup",              get(users::lookup_user))
        .route("/users/:id",                 get(users::get_user))
        .route("/users/:id/invite-link",     post(users::generate_invite_link))
        .route("/users/:id/roles",           patch(users::patch_user_roles))
        .route("/pickup-addresses",              get(addresses::list).post(addresses::create))
        .route("/pickup-addresses/:id",          delete(addresses::delete))
        .route("/pickup-addresses/:id/default",  patch(addresses::set_default))
        .route("/api-keys",        get(api_keys::list).post(api_keys::create))
        .route("/api-keys/:id",    delete(api_keys::revoke))
        .route("/push-tokens",     post(push_tokens::register_push_token).delete(push_tokens::delete_push_token))
        // Tenant self-management
        .route("/tenants/me",          get(tenants::get_self))
        .route("/tenants/me/branding", get(branding::get_self_branding).put(branding::put_self_branding))
        .route("/tenants/me/finalize", post(tenants::finalize_self))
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
