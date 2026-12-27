//! Platform staff sign-in against a real database. Skipped locally when
//! DATABASE_URL or REDIS_URL is unset; fatal in CI.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use logisticos_auth::{claims::{Claims, RefreshClaims}, jwt::JwtService};
use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::api::http::{router, AppState};
use logisticos_identity::application::commands::{
    ExchangeFirebaseCommand, ExchangePlatformCommand, LoginResult, LogoutCommand, RefreshTokenCommand,
};
use logisticos_identity::application::services::{
    ApiKeyService, AuthService, InvitationService, PlatformAuthService, ProfileService, TenantService,
};
use logisticos_identity::domain::repositories::PlatformStaffRepository;
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

struct World {
    state: Arc<AppState>,
    staff: PgPlatformStaffRepository,
    jwt:   Arc<JwtService>,
    pool:  PgPool,
}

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

async fn world() -> Option<World> {
    let (db, redis) = (url("DATABASE_URL")?, url("REDIS_URL")?);
    let pool = PgPool::connect(&db).await.expect("connect");
    let cache = Arc::new(RedisCache::new(&redis).expect("redis url"));
    let jwt = Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400));
    let kafka = Arc::new(KafkaProducer::new("localhost:1").expect("producer"));

    let tenants = Arc::new(PgTenantRepository::new(pool.clone()));
    let users = Arc::new(PgUserRepository::new(pool.clone()));
    let members = Arc::new(PgPartnerMembershipRepository::new(pool.clone()));
    let pricing = Arc::new(PgPricingFeatureRepository::new(pool.clone()));
    let reset_tokens = Arc::new(PgPasswordResetTokenRepository::new(pool.clone()));
    let verification_tokens = Arc::new(PgEmailVerificationTokenRepository::new(pool.clone()));
    let audit_log = Arc::new(PgAuditLogRepository::new(pool.clone()));
    let invitations = Arc::new(InvitationService::new(
        Arc::new(PgInvitationRepository::new(pool.clone())),
        tenants.clone(),
        audit_log.clone(),
    ));
    let platform_auth = Arc::new(PlatformAuthService::new(
        Arc::new(PgPlatformStaffRepository::new(pool.clone())),
        jwt.clone(),
    ));
    let auth_service = Arc::new(AuthService::new(
        tenants.clone(),
        users.clone(),
        Arc::new(PgAuthIdentityRepository::new(pool.clone())),
        pricing.clone(),
        members.clone(),
        jwt.clone(),
        reset_tokens.clone(),
        verification_tokens.clone(),
        cache.clone(),
        Arc::new(LogEmailAdapter),
        "http://localhost".into(),
        kafka.clone(),
        invitations.clone(),
    ).with_platform(platform_auth.clone()));

    let state = Arc::new(AppState {
        auth_service,
        tenant_service: Arc::new(TenantService::new(
            tenants,
            users.clone(),
            kafka.clone(),
            Arc::new(PgDriverInviteTokenRepository::new(pool.clone())),
        )),
        profile_service: Arc::new(ProfileService::new(users, cache, kafka)),
        api_key_service: Arc::new(ApiKeyService::new(Arc::new(PgApiKeyRepository::new(pool.clone())))),
        invitation_service: invitations,
        platform_service: Arc::new(logisticos_identity::application::services::PlatformService::new(
            Arc::new(PlatformRepo::new(pool.clone())),
            Arc::new(KafkaProducer::new("localhost:1").expect("producer")),
            Arc::new(logisticos_identity::infrastructure::cache::company_blocks::CompanyBlocks::new(
                Arc::new(PlatformRepo::new(pool.clone())),
                "redis://127.0.0.1:9999",
            ).expect("redis url")),
        )),
        platform_auth,
        jwt: jwt.clone(),
        reset_token_repo: reset_tokens,
        email_verification_token_repo: verification_tokens,
        push_token_repo: Arc::new(PgPushTokenRepository::new(pool.clone())),
        audit_log,
        address_repo: Arc::new(PgPickupAddressRepository::new(pool.clone())),
        branding_repo: Arc::new(PgBrandingRepository::new(pool.clone())),
        pricing_feature_repo: pricing,
        partner_membership_repo: members,
    });
    let staff = PgPlatformStaffRepository::new(pool.clone());
    Some(World { state, staff, jwt, pool })
}

fn email() -> String {
    format!("p-{}@example.test", Uuid::new_v4().simple())
}

fn uid() -> String {
    Uuid::new_v4().simple().to_string()
}

impl World {
    async fn add(&self, email: &str, level: &str) -> Uuid {
        sqlx::query_scalar("INSERT INTO identity.platform_staff (email, level) VALUES ($1, $2) RETURNING id")
            .bind(email).bind(level).fetch_one(&self.pool).await.expect("staff")
    }

    async fn remove(&self, id: Uuid) {
        sqlx::query("UPDATE identity.platform_staff SET active = FALSE WHERE id = $1")
            .bind(id).execute(&self.pool).await.expect("remove");
    }

    async fn exchange(&self, uid: &str, email: &str, verified: bool, provider: &str) -> Result<LoginResult, AppError> {
        self.state.platform_auth.exchange(ExchangePlatformCommand {
            firebase_uid: uid.into(),
            email: email.into(),
            email_verified: verified,
            provider: provider.into(),
        }).await
    }

    async fn sign_in(&self, uid: &str, email: &str) -> LoginResult {
        self.exchange(uid, email, true, "google.com").await.expect("platform sign-in")
    }

    async fn refresh(&self, token: &str) -> Result<LoginResult, AppError> {
        self.state.auth_service.refresh(RefreshTokenCommand { refresh_token: token.into() }).await
    }

    fn access(&self, token: &str) -> Claims {
        self.jwt.validate_any_access_token(token).expect("access token").claims
    }

    fn renewal(&self, token: &str) -> RefreshClaims {
        self.jwt.validate_refresh_token(token).expect("refresh token").claims
    }

    async fn me(&self, token: &str) -> StatusCode {
        let request = Request::builder()
            .uri("/v1/platform/me")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .expect("request");
        router(self.state.clone()).oneshot(request).await.expect("response").status()
    }
}

fn assert_refused(r: Result<LoginResult, AppError>, why: &str) {
    match r {
        Err(AppError::Forbidden { resource }) => assert_eq!(resource, "platform_refused", "{why}"),
        Err(other) => panic!("{why}: {other:?}"),
        Ok(_) => panic!("{why}: tokens were issued"),
    }
}

#[tokio::test]
async fn an_owner_signs_in_with_google() {
    let Some(w) = world().await else { return };
    let address = email();
    let id = w.add(&address, "owner").await;

    let tokens = w.sign_in(&uid(), &address.to_uppercase()).await;

    let claims = w.access(&tokens.access_token);
    assert!(claims.platform && claims.tenant_id.is_nil());
    assert_eq!(claims.user_id, id);
    assert_eq!(w.me(&tokens.access_token).await, StatusCode::OK);
    let signed_in: bool = sqlx::query_scalar(
        "SELECT last_login_at IS NOT NULL AND firebase_uid IS NOT NULL FROM identity.platform_staff WHERE id = $1",
    )
    .bind(id).fetch_one(&w.pool).await.expect("row");
    assert!(signed_in);
}

#[tokio::test]
async fn refused() {
    let Some(w) = world().await else { return };
    let (address, other, gone) = (email(), email(), email());
    w.add(&address, "owner").await;
    w.add(&other, "reviewer").await;
    let gone_id = w.add(&gone, "reviewer").await;
    w.remove(gone_id).await;
    let first = uid();

    for provider in ["facebook.com", "password"] {
        assert_refused(w.exchange(&first, &address, true, provider).await, provider);
    }
    assert_refused(w.exchange(&first, &address, false, "google.com").await, "not verified");
    assert_refused(w.exchange(&first, &email(), true, "google.com").await, "unknown");
    assert_refused(w.exchange(&first, &gone, true, "google.com").await, "inactive");

    w.sign_in(&first, &address).await;
    assert_refused(w.exchange(&uid(), &address, true, "google.com").await, "a second identity");
    assert_refused(w.exchange(&first, &other, true, "google.com").await, "another person's identity");
    w.sign_in(&first, &address).await;
}

#[tokio::test]
async fn of_two_first_sign_ins_one_identity_is_linked() {
    let Some(w) = world().await else { return };
    let id = w.add(&email(), "owner").await;
    let (a, b) = (uid(), uid());

    let (first, second) = tokio::join!(w.staff.bind_sign_in(id, &a), w.staff.bind_sign_in(id, &b));

    assert_ne!(first.expect("bind"), second.expect("bind"));
}

#[tokio::test]
async fn refresh_keeps_the_platform_and_its_end() {
    let Some(w) = world().await else { return };
    let address = email();
    let id = w.add(&address, "owner").await;
    let first = w.sign_in(&uid(), &address).await;
    sqlx::query("UPDATE identity.platform_staff SET level = 'reviewer' WHERE id = $1")
        .bind(id).execute(&w.pool).await.expect("level");

    let next = w.refresh(&first.refresh_token).await.expect("refresh");

    let claims = w.access(&next.access_token);
    assert!(claims.platform);
    assert_eq!(claims.permissions, ["platform:review"]);
    let (old, new) = (w.renewal(&first.refresh_token), w.renewal(&next.refresh_token));
    assert!(new.platform);
    assert_eq!(new.exp, old.exp);
}

#[tokio::test]
async fn a_removed_person_cannot_refresh_or_call() {
    let Some(w) = world().await else { return };
    let address = email();
    let id = w.add(&address, "owner").await;
    let tokens = w.sign_in(&uid(), &address).await;

    w.remove(id).await;

    let r = w.refresh(&tokens.refresh_token).await;
    assert!(matches!(r, Err(AppError::Unauthorized(_))));
    assert_eq!(w.me(&tokens.access_token).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn signing_out_ends_a_platform_sign_in() {
    let Some(w) = world().await else { return };
    let address = email();
    w.add(&address, "owner").await;
    let tokens = w.sign_in(&uid(), &address).await;

    w.state.auth_service
        .logout(
            LogoutCommand { refresh_token: tokens.refresh_token.clone(), push_token: None },
            &w.state.push_token_repo,
        )
        .await
        .expect("sign out");

    let r = w.refresh(&tokens.refresh_token).await;
    assert!(matches!(r, Err(AppError::Unauthorized(_))));
}

#[tokio::test]
async fn the_company_sign_in_of_the_same_person_is_unchanged() {
    let Some(w) = world().await else { return };
    let (address, google) = (email(), uid());
    w.add(&address, "owner").await;
    let tenant = Uuid::new_v4();
    sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'T', $2, $3)")
        .bind(tenant).bind(format!("t-{}", tenant.simple())).bind(&address)
        .execute(&w.pool).await.expect("tenant");
    sqlx::query(
        "INSERT INTO identity.users
             (id, tenant_id, email, password_hash, first_name, last_name, roles, email_verified)
         VALUES ($1, $2, $3, '', 'F', 'L', '{admin}', TRUE)",
    )
    .bind(Uuid::new_v4()).bind(tenant).bind(&address)
    .execute(&w.pool).await.expect("user");
    w.sign_in(&google, &address).await;

    let company = w.state.auth_service.exchange_firebase(ExchangeFirebaseCommand {
        firebase_uid: google,
        email: address,
        email_verified: true,
        role: "admin".into(),
        display_name: None,
        partner_slug: None,
        partner_sig: None,
        accept_invitation_id: None,
        vendor_company: None,
    }).await.expect("company sign-in");

    let claims = w.access(&company.access_token);
    assert!(!claims.platform);
    assert_eq!(claims.tenant_id, tenant);
}
