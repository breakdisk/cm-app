//! Which accounts a one-time code can open, against a real database and Redis.
//!
//! Needs Postgres with identity's migrations applied, and Redis. Skipped locally
//! when either URL is unset; fatal in CI.

use std::sync::Arc;

use logisticos_auth::jwt::JwtService;
use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::application::commands::{OtpSendCommand, OtpVerifyCommand};
use logisticos_identity::application::services::auth_service::AuthService;
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use sqlx::PgPool;
use uuid::Uuid;

const CODE: &str = "482913";

struct World {
    svc:    AuthService,
    cache:  Arc<RedisCache>,
    pool:   PgPool,
    tenant: Uuid,
    slug:   String,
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
    let svc = AuthService::new(
        Arc::new(PgTenantRepository::new(pool.clone())),
        Arc::new(PgUserRepository::new(pool.clone())),
        Arc::new(PgAuthIdentityRepository::new(pool.clone())),
        Arc::new(PgPricingFeatureRepository::new(pool.clone())),
        Arc::new(PgPartnerMembershipRepository::new(pool.clone())),
        Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400)),
        Arc::new(PgPasswordResetTokenRepository::new(pool.clone())),
        Arc::new(PgEmailVerificationTokenRepository::new(pool.clone())),
        cache.clone(),
        Arc::new(LogEmailAdapter),
        "http://localhost".into(),
        // Never reached: a refused send stops before publishing.
        Arc::new(KafkaProducer::new("localhost:1").expect("producer")),
        Arc::new(logisticos_identity::application::services::InvitationService::new(
            Arc::new(PgInvitationRepository::new(pool.clone())),
            Arc::new(PgTenantRepository::new(pool.clone())),
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
    );
    let tenant = Uuid::new_v4();
    let slug = format!("t-{}", tenant.simple());
    sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'T', $2, 'o@test.invalid')")
        .bind(tenant).bind(&slug).execute(&pool).await.expect("tenant");
    Some(World { svc, cache, pool, tenant, slug })
}

impl World {
    /// An account whose number, if any, is confirmed.
    async fn user(&self, roles: &[&str], phone: Option<&str>) -> String {
        let id = Uuid::new_v4();
        let email = format!("{}@test.invalid", id.simple());
        sqlx::query(
            "INSERT INTO identity.users
                 (id, tenant_id, email, password_hash, first_name, last_name, roles, phone_number, phone_confirmed)
             VALUES ($1, $2, $3, 'x', 'F', 'L', $4, $5, $5::text IS NOT NULL)",
        )
        .bind(id).bind(self.tenant).bind(&email)
        .bind(roles.iter().map(|r| r.to_string()).collect::<Vec<_>>())
        .bind(phone)
        .execute(&self.pool).await.expect("user");
        email
    }

    async fn users(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM identity.users WHERE tenant_id = $1")
            .bind(self.tenant).fetch_one(&self.pool).await.expect("count")
    }

    /// Verify with a code that is genuinely valid for the identifier.
    async fn verify(&self, phone: Option<&str>, email: Option<&str>, role: Option<&str>) -> Result<(), AppError> {
        let cmd = OtpVerifyCommand {
            phone_number: phone.map(Into::into),
            email:        email.map(Into::into),
            otp_code:     CODE.into(),
            tenant_slug:  Some(self.slug.clone()),
            role:         role.map(Into::into),
        };
        let id = cmd.otp_key_id().expect("one identifier");
        assert!(self.cache.store_otp(&id, CODE).await.expect("store"));
        self.svc.otp_verify(cmd).await.map(|_| ())
    }
}

/// A number no other test run has used.
fn phone() -> String {
    format!("+639{:09}", Uuid::new_v4().as_u128() % 1_000_000_000)
}

#[tokio::test]
async fn a_valid_code_does_not_open_a_staff_account() {
    let Some(w) = world().await else { return };
    let staff: [&[&str]; 10] = [
        &["admin"], &["tenant_admin"], &["merchant"], &["partner"], &["dispatcher"], &["finance"],
        &["readonly"], &["store_manager"], &["driver", "admin"], &["some_future_role"],
    ];
    for roles in staff {
        let p = phone();
        let email = w.user(roles, Some(&p)).await;
        for (ph, em) in [(Some(p.as_str()), None), (None, Some(email.as_str()))] {
            let r = w.verify(ph, em, None).await;
            assert!(matches!(r, Err(AppError::Unauthorized(_))), "{roles:?}: {r:?}");
        }
    }
    assert_eq!(w.users().await, staff.len() as i64, "no account may be left behind");
}

#[tokio::test]
async fn customers_drivers_and_hub_staff_still_sign_in() {
    let Some(w) = world().await else { return };
    for roles in [&["customer"][..], &["driver"], &["driver", "hub_scanner"], &["customer", "driver"]] {
        let p = phone();
        let email = w.user(roles, Some(&p)).await;
        w.verify(Some(&p), None, None).await.unwrap_or_else(|e| panic!("{roles:?} by phone: {e:?}"));
        w.verify(None, Some(&email), None).await.unwrap_or_else(|e| panic!("{roles:?} by email: {e:?}"));
    }
    assert_eq!(w.users().await, 4, "each opened its own account, not a new one");
}

#[tokio::test]
async fn a_new_number_registers_only_as_customer_or_driver() {
    let Some(w) = world().await else { return };
    for role in ["admin", "tenant_admin", "merchant", "hub_scanner", "Admin", ""] {
        let r = w.verify(Some(&phone()), None, Some(role)).await;
        assert!(matches!(r, Err(AppError::Validation(_))), "{role}: {r:?}");
    }
    assert_eq!(w.users().await, 0, "no account may be left behind");

    for role in [Some("customer"), Some("driver"), None] {
        w.verify(Some(&phone()), None, role).await.unwrap_or_else(|e| panic!("{role:?}: {e:?}"));
    }
    assert_eq!(w.users().await, 3);
}

#[tokio::test]
async fn a_code_is_not_sent_for_a_role_it_cannot_open() {
    let Some(w) = world().await else { return };
    let r = w.svc.otp_send(OtpSendCommand {
        phone_number: Some(phone()),
        email:        None,
        tenant_slug:  Some(w.slug.clone()),
        role:         Some("admin".into()),
    }).await;
    assert!(matches!(r, Err(AppError::Validation(_))), "{r:?}");
}
