//! Signing out removes the phone's push token, against a real database and
//! Redis. Skipped locally when either URL is unset; fatal in CI.

use std::sync::Arc;

use axum::{body::Body, http::Request, Router};
use logisticos_auth::{claims::{Claims, RefreshClaims}, jwt::JwtService};
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::api::http::{router, AppState};
use logisticos_identity::application::services::InvitationService;
use logisticos_identity::application::services::{
    api_key_service::ApiKeyService, auth_service::AuthService, profile_service::ProfileService,
    tenant_service::TenantService,
};
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const SIGNING_KEY: &str = "test-only-signing-key-0123456789abcdef";
/// Nothing listens here.
const NO_REDIS: &str = "redis://127.0.0.1:9999";

fn url(name: &str) -> Option<String> {
    let v = std::env::var(name).ok();
    assert!(
        v.is_some() || std::env::var("CI").is_err(),
        "{name} is unset while CI is set; these tests must not be skipped here."
    );
    if v.is_none() {
        eprintln!("skipping: {name} not set (this is fatal when CI is set)");
    }
    v
}

fn jwt() -> Arc<JwtService> {
    Arc::new(JwtService::new(SIGNING_KEY, 3600, 86_400))
}

/// The service as `bootstrap` wires it. `push_pool` is the push tokens' own, so
/// a test can take that one table away.
fn app(pool: &PgPool, push_pool: PgPool, redis: &str) -> Router {
    let tenants = Arc::new(PgTenantRepository::new(pool.clone()));
    let users = Arc::new(PgUserRepository::new(pool.clone()));
    let memberships = Arc::new(PgPartnerMembershipRepository::new(pool.clone()));
    let pricing = Arc::new(PgPricingFeatureRepository::new(pool.clone()));
    let reset_token_repo = Arc::new(PgPasswordResetTokenRepository::new(pool.clone()));
    let verification_repo = Arc::new(PgEmailVerificationTokenRepository::new(pool.clone()));
    let kafka = Arc::new(KafkaProducer::new("localhost:1").expect("producer"));

    let auth_service = Arc::new(AuthService::new(
        tenants.clone(),
        users.clone(),
        Arc::new(PgAuthIdentityRepository::new(pool.clone())),
        pricing.clone(),
        memberships.clone(),
        jwt(),
        reset_token_repo.clone(),
        verification_repo.clone(),
        Arc::new(RedisCache::new(redis).expect("redis url")),
        Arc::new(LogEmailAdapter),
        "http://localhost".into(),
        kafka.clone(),
        Arc::new(InvitationService::new(
            Arc::new(PgInvitationRepository::new(pool.clone())),
            Arc::new(PgTenantRepository::new(pool.clone())),
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
    ));

    router(Arc::new(AppState {
        auth_service,
        profile_service: Arc::new(ProfileService::new(
            users.clone(),
            Arc::new(RedisCache::new(redis).expect("redis url")),
            kafka.clone(),
        )),
        tenant_service: Arc::new(TenantService::new(
            tenants,
            users.clone(),
            kafka.clone(),
            Arc::new(PgDriverInviteTokenRepository::new(pool.clone())),
        )),
        invitation_service: Arc::new(logisticos_identity::application::services::InvitationService::new(
            Arc::new(PgInvitationRepository::new(pool.clone())),
            Arc::new(PgTenantRepository::new(pool.clone())),
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
        api_key_service: Arc::new(ApiKeyService::new(Arc::new(PgApiKeyRepository::new(pool.clone())))),
        platform_service: Arc::new(logisticos_identity::application::services::PlatformService::new(
            Arc::new(PlatformRepo::new(pool.clone())),
            Arc::new(KafkaProducer::new("localhost:1").expect("producer")),
            Arc::new(logisticos_identity::infrastructure::cache::company_blocks::CompanyBlocks::new(
                Arc::new(PlatformRepo::new(pool.clone())),
                "redis://127.0.0.1:9999",
            ).expect("redis url")),
        )),
        platform_auth: Arc::new(logisticos_identity::application::services::PlatformAuthService::new(
            Arc::new(PgPlatformStaffRepository::new(pool.clone())),
            jwt(),
        )),
        jwt: jwt(),
        reset_token_repo,
        email_verification_token_repo: verification_repo,
        push_token_repo: Arc::new(PgPushTokenRepository::new(push_pool)),
        audit_log: Arc::new(PgAuditLogRepository::new(pool.clone())),
        address_repo: Arc::new(PgPickupAddressRepository::new(pool.clone())),
        branding_repo: Arc::new(PgBrandingRepository::new(pool.clone())),
        pricing_feature_repo: pricing,
        partner_membership_repo: memberships,
    }))
}

struct World {
    pool:  PgPool,
    redis: String,
    app:   Router,
}

async fn world() -> Option<World> {
    let (db, redis) = (url("DATABASE_URL")?, url("REDIS_URL")?);
    let pool = PgPool::connect(&db).await.expect("connect");
    let app = app(&pool, pool.clone(), &redis);
    Some(World { pool, redis, app })
}

#[derive(Clone, Copy)]
struct Person {
    tenant: Uuid,
    user:   Uuid,
}

impl World {
    async fn tenant(&self) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'T', $2, 'o@test.invalid')")
            .bind(id).bind(format!("t-{}", id.simple()))
            .execute(&self.pool).await.expect("tenant");
        id
    }

    async fn person(&self, tenant: Uuid) -> Person {
        let user = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO identity.users (id, tenant_id, email, password_hash, first_name, last_name, roles)
             VALUES ($1, $2, $3, 'x', 'F', 'L', '{customer}')",
        )
        .bind(user).bind(tenant).bind(format!("{}@test.invalid", user.simple()))
        .execute(&self.pool).await.expect("user");
        Person { tenant, user }
    }

    async fn register(&self, who: Person, token: &str) {
        PgPushTokenRepository::new(self.pool.clone())
            .upsert(who.tenant, who.user, token, "android", "customer", None)
            .await.expect("register");
    }

    async fn owners(&self, token: &str) -> Vec<Uuid> {
        let rows: Vec<(Uuid,)> =
            sqlx::query_as("SELECT user_id FROM identity.push_tokens WHERE token = $1 ORDER BY user_id")
                .bind(token).fetch_all(&self.pool).await.expect("rows");
        rows.into_iter().map(|(u,)| u).collect()
    }

    async fn signed_out(&self, refresh_token: &str) -> bool {
        let data = jwt().validate_refresh_token(refresh_token).expect("refresh token");
        RedisCache::new(&self.redis).expect("redis url")
            .is_session_revoked(data.claims.session_id()).await.expect("redis")
    }
}

fn refresh_token(who: Person) -> String {
    jwt().issue_refresh_token(RefreshClaims::new(who.user, who.tenant, 3600)).expect("token")
}

fn access_token(who: Person) -> String {
    let claims = Claims::new(
        who.user, who.tenant, "t".into(), "starter".into(), "c@test.invalid".into(),
        vec!["customer".into()], vec![], 3600,
    );
    jwt().issue_access_token(claims).expect("token")
}

async fn send(app: &Router, method: &str, uri: &str, bearer: Option<&str>, body: Value) -> u16 {
    let mut request = Request::builder().method(method).uri(uri).header("content-type", "application/json");
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request.body(Body::from(body.to_string())).expect("request");
    app.clone().oneshot(request).await.expect("response").status().as_u16()
}

async fn logout(app: &Router, body: Value) -> u16 {
    send(app, "POST", "/v1/auth/logout", None, body).await
}

fn push_token() -> String {
    format!("ExponentPushToken[{}]", Uuid::new_v4().simple())
}

#[tokio::test]
async fn logout_removes_the_push_token_and_ends_the_sign_in() {
    let Some(w) = world().await else { return };
    let who = w.person(w.tenant().await).await;
    let (phone, tablet) = (push_token(), push_token());
    w.register(who, &phone).await;
    w.register(who, &tablet).await;
    let refresh = refresh_token(who);

    let body = json!({ "refresh_token": refresh, "push_token": format!("  {phone}\n") });
    assert_eq!(logout(&w.app, body.clone()).await, 204);

    assert!(w.owners(&phone).await.is_empty());
    assert_eq!(w.owners(&tablet).await, [who.user], "another device keeps its token");
    assert!(w.signed_out(&refresh).await);
    assert_eq!(logout(&w.app, body).await, 204, "repeating it is harmless");
}

#[tokio::test]
async fn a_row_that_moved_to_the_next_user_survives() {
    let Some(w) = world().await else { return };
    let tenant = w.tenant().await;
    let (first, next) = (w.person(tenant).await, w.person(tenant).await);
    let phone = push_token();
    w.register(first, &phone).await;
    w.register(next, &phone).await;

    let body = json!({ "refresh_token": refresh_token(first), "push_token": phone });
    assert_eq!(logout(&w.app, body).await, 204);

    assert_eq!(w.owners(&phone).await, [next.user]);
}

#[tokio::test]
async fn another_tenants_row_for_the_same_phone_survives() {
    let Some(w) = world().await else { return };
    let here = w.person(w.tenant().await).await;
    let there = w.person(w.tenant().await).await;
    let phone = push_token();
    w.register(here, &phone).await;
    w.register(there, &phone).await;

    let body = json!({ "refresh_token": refresh_token(here), "push_token": phone });
    assert_eq!(logout(&w.app, body).await, 204);

    assert_eq!(w.owners(&phone).await, [there.user]);
}

#[tokio::test]
async fn nothing_is_removed_without_a_usable_token_of_both_kinds() {
    let Some(w) = world().await else { return };
    let who = w.person(w.tenant().await).await;
    let phone = push_token();
    w.register(who, &phone).await;

    for body in [
        json!({ "refresh_token": refresh_token(who) }),
        json!({ "refresh_token": refresh_token(who), "push_token": null }),
        json!({ "refresh_token": refresh_token(who), "push_token": "   " }),
        json!({ "refresh_token": refresh_token(who), "push_token": "x".repeat(10_000) }),
        json!({ "refresh_token": "not.a.token", "push_token": phone }),
        // An access token is not a refresh token.
        json!({ "refresh_token": access_token(who), "push_token": phone }),
    ] {
        assert_eq!(logout(&w.app, body.clone()).await, 204, "{body}");
    }

    assert_eq!(w.owners(&phone).await, [who.user]);
}

#[tokio::test]
async fn without_redis_the_push_token_still_goes() {
    let Some(w) = world().await else { return };
    let who = w.person(w.tenant().await).await;
    let phone = push_token();
    w.register(who, &phone).await;
    let no_redis = app(&w.pool, w.pool.clone(), NO_REDIS);
    let body = json!({ "refresh_token": refresh_token(who), "push_token": phone });

    assert_eq!(logout(&no_redis, body.clone()).await, 503);
    assert!(w.owners(&phone).await.is_empty());
    assert_eq!(logout(&no_redis, body.clone()).await, 503, "repeating it is harmless");
    assert_eq!(logout(&w.app, body).await, 204);
}

#[tokio::test]
async fn a_failed_removal_says_so_and_still_ends_the_sign_in() {
    let Some(w) = world().await else { return };
    let who = w.person(w.tenant().await).await;
    let phone = push_token();
    w.register(who, &phone).await;
    let gone = w.pool.connect_options().as_ref().clone().database("no_such_database");
    let broken = app(&w.pool, PgPool::connect_lazy_with(gone), &w.redis);
    let refresh = refresh_token(who);

    let body = json!({ "refresh_token": refresh, "push_token": phone });
    assert_eq!(logout(&broken, body).await, 503);

    assert!(w.signed_out(&refresh).await);
    assert_eq!(w.owners(&phone).await, [who.user]);
}

#[tokio::test]
async fn deleting_a_push_token_takes_only_your_own() {
    let Some(w) = world().await else { return };
    let tenant = w.tenant().await;
    let (owner, other) = (w.person(tenant).await, w.person(tenant).await);
    let phone = push_token();
    w.register(owner, &phone).await;
    let delete = |who: Person| {
        let (app, body) = (w.app.clone(), json!({ "token": phone }));
        async move { send(&app, "DELETE", "/v1/push-tokens", Some(&access_token(who)), body).await }
    };

    assert_eq!(delete(other).await, 200);
    assert_eq!(w.owners(&phone).await, [owner.user]);

    assert_eq!(delete(owner).await, 200);
    assert!(w.owners(&phone).await.is_empty());
}
