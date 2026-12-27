//! The `merchant_owner` role: who gets it, who cannot hand it out, and the
//! backfill. Needs Postgres and Redis; skipped locally when either URL is unset.

use std::sync::Arc;

use logisticos_auth::jwt::JwtService;
use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::application::services::InvitationService;
use logisticos_identity::application::commands::{
    ExchangeFirebaseCommand, InviteUserCommand, RefreshTokenCommand,
};
use logisticos_identity::application::services::{auth_service::AuthService, tenant_service::TenantService};
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use logisticos_types::TenantId;
use sqlx::{Executor, PgPool};
use uuid::Uuid;

const SIGNING_KEY: &str = "test-only-signing-key-0123456789abcdef";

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

async fn roles(pool: &PgPool, user: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT roles FROM identity.users WHERE id = $1")
        .bind(user).fetch_one(pool).await.expect("roles")
}

#[tokio::test]
async fn self_signup_owns_its_billing_and_an_invite_cannot_hand_that_out() {
    let (Some(db), Some(redis)) = (url("DATABASE_URL"), url("REDIS_URL")) else { return };
    let pool = PgPool::connect(&db).await.expect("connect");
    let jwt = Arc::new(JwtService::new(SIGNING_KEY, 3600, 86_400));
    let kafka = Arc::new(KafkaProducer::new("localhost:1").expect("producer"));
    let auth = AuthService::new(
        Arc::new(PgTenantRepository::new(pool.clone())),
        Arc::new(PgUserRepository::new(pool.clone())),
        Arc::new(PgAuthIdentityRepository::new(pool.clone())),
        Arc::new(PgPricingFeatureRepository::new(pool.clone())),
        Arc::new(PgPartnerMembershipRepository::new(pool.clone())),
        jwt.clone(),
        Arc::new(PgPasswordResetTokenRepository::new(pool.clone())),
        Arc::new(PgEmailVerificationTokenRepository::new(pool.clone())),
        Arc::new(RedisCache::new(&redis).expect("redis url")),
        Arc::new(LogEmailAdapter),
        "http://localhost".into(),
        kafka.clone(),
        Arc::new(InvitationService::new(
            Arc::new(PgInvitationRepository::new(pool.clone())),
            Arc::new(PgTenantRepository::new(pool.clone())),
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
    );

    let uid = Uuid::new_v4().simple().to_string();
    let signed_up = auth.exchange_firebase(ExchangeFirebaseCommand {
        firebase_uid:   uid.clone(),
        email:          format!("{uid}@test.invalid"),
        email_verified: true,
        role:           "merchant".into(),
        display_name:   None,
        partner_slug:   None,
        partner_sig:    None,
        accept_invitation_id: None,
        vendor_company: None,
    }).await.expect("sign up");
    assert_eq!(signed_up.user.roles, ["merchant", "merchant_owner"]);

    let tenant: Uuid = signed_up.user.tenant_id.parse().expect("tenant id");
    sqlx::query("UPDATE identity.tenants SET status = 'active' WHERE id = $1")
        .bind(tenant).execute(&pool).await.expect("finalize");
    let tokens = auth.refresh(RefreshTokenCommand { refresh_token: signed_up.refresh_token })
        .await.expect("refresh");
    let claims = jwt.validate_access_token(&tokens.access_token).expect("claims").claims;
    assert!(claims.has_permission("billing:view_own"));
    assert!(claims.has_permission("shipments:create"), "the merchant role is kept");
    assert!(!claims.has_permission("payments:read"));

    let tenants = TenantService::new(
        Arc::new(PgTenantRepository::new(pool.clone())),
        Arc::new(PgUserRepository::new(pool.clone())),
        kafka,
        Arc::new(PgDriverInviteTokenRepository::new(pool.clone())),
    );
    for roles in [vec!["merchant_owner"], vec!["merchant", "merchant_owner"]] {
        let r = tenants.invite_user(&TenantId::from_uuid(tenant), InviteUserCommand {
            email:        format!("{}@test.invalid", Uuid::new_v4().simple()),
            first_name:   "F".into(),
            last_name:    "L".into(),
            roles:        roles.iter().map(|r| r.to_string()).collect(),
            phone_number: None,
        }).await;
        assert!(matches!(r, Err(AppError::Validation(_))), "{roles:?}: {:?}", r.map(|u| u.roles));
    }
}

#[tokio::test]
async fn the_backfill_reaches_only_a_merchant_who_is_alone_and_can_run_twice() {
    let Some(db) = url("DATABASE_URL") else { return };
    let pool = PgPool::connect(&db).await.expect("connect");

    let user = |tenant: Uuid, roles: &'static str| {
        let pool = pool.clone();
        async move {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO identity.users
                     (id, tenant_id, email, password_hash, first_name, last_name, roles)
                 VALUES ($1, $2, $3, '', 'F', 'L', $4::text[])",
            )
            .bind(id).bind(tenant).bind(format!("{}@test.invalid", id.simple())).bind(roles)
            .execute(&pool).await.expect("user");
            id
        }
    };
    let tenant = || async {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'T', $2, 'o@test.invalid')")
            .bind(id).bind(format!("t-{}", id.simple())).execute(&pool).await.expect("tenant");
        id
    };

    let solo = user(tenant().await, "{merchant}").await;
    let shared = tenant().await;
    let (invited, colleague) = (user(shared, "{merchant}").await, user(shared, "{driver}").await);
    let mixed = user(tenant().await, "{merchant,finance}").await;
    let admin = user(tenant().await, "{tenant_admin}").await;

    let sql = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations/0021_merchant_owner_role.sql"))
        .expect("migration");
    for _ in 0..2 {
        pool.execute(sql.as_str()).await.expect("backfill");
    }

    assert_eq!(roles(&pool, solo).await, ["merchant", "merchant_owner"]);
    assert_eq!(roles(&pool, invited).await, ["merchant"]);
    assert_eq!(roles(&pool, colleague).await, ["driver"]);
    assert_eq!(roles(&pool, mixed).await, ["merchant", "finance"]);
    assert_eq!(roles(&pool, admin).await, ["tenant_admin"]);
}
