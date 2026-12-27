//! Password sign-in limits, deactivated accounts and password resets, against a
//! real database and Redis. Skipped locally when either URL is unset; fatal in CI.

use std::sync::Arc;
use std::time::Duration;

use logisticos_auth::{claims::RefreshClaims, jwt::JwtService, password::hash_password};
use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::application::services::InvitationService;
use logisticos_identity::application::commands::{
    LoginCommand, OtpVerifyCommand, RefreshTokenCommand, ResetPasswordCommand,
};
use logisticos_identity::application::services::auth_service::AuthService;
use logisticos_identity::domain::{entities::User, repositories::UserRepository};
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use logisticos_types::TenantId;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const PASSWORD: &str = "Correct-Horse-9!";
const SIGNING_KEY: &str = "test-only-signing-key-0123456789abcdef";

struct World {
    svc:    Arc<AuthService>,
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
        Arc::new(JwtService::new(SIGNING_KEY, 3600, 86_400)),
        Arc::new(PgPasswordResetTokenRepository::new(pool.clone())),
        Arc::new(PgEmailVerificationTokenRepository::new(pool.clone())),
        cache.clone(),
        Arc::new(LogEmailAdapter),
        "http://localhost".into(),
        Arc::new(KafkaProducer::new("localhost:1").expect("producer")),
        Arc::new(InvitationService::new(
            Arc::new(PgInvitationRepository::new(pool.clone())),
            Arc::new(PgTenantRepository::new(pool.clone())),
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
    );
    let tenant = Uuid::new_v4();
    let slug = format!("t-{}", tenant.simple());
    sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'T', $2, 'o@test.invalid')")
        .bind(tenant).bind(&slug).execute(&pool).await.expect("tenant");
    Some(World { svc: Arc::new(svc), cache, pool, tenant, slug })
}

impl World {
    async fn refresh(&self, token: &str) -> Result<(), AppError> {
        self.svc.refresh(RefreshTokenCommand { refresh_token: token.into() }).await.map(|_| ())
    }

    /// An account whose number, if any, is confirmed.
    async fn user(&self, email: &str, phone: Option<&str>, active: bool) {
        sqlx::query(
            "INSERT INTO identity.users
                 (id, tenant_id, email, password_hash, first_name, last_name, roles,
                  phone_number, phone_confirmed, is_active, email_verified)
             VALUES ($1, $2, $3, $4, 'F', 'L', '{customer}', $5, $5::text IS NOT NULL, $6, TRUE)",
        )
        .bind(Uuid::new_v4()).bind(self.tenant).bind(email)
        .bind(hash_password(PASSWORD).expect("hash")).bind(phone).bind(active)
        .execute(&self.pool).await.expect("user");
    }

    async fn login(&self, email: &str, password: &str) -> Result<(), AppError> {
        self.svc.login(LoginCommand {
            tenant_slug: self.slug.clone(),
            email:       email.into(),
            password:    password.into(),
        }).await.map(|_| ())
    }

    async fn code_sign_in(&self, phone: &str) -> Result<(), AppError> {
        let cmd = OtpVerifyCommand {
            phone_number: Some(phone.into()),
            email:        None,
            otp_code:     "482913".into(),
            tenant_slug:  Some(self.slug.clone()),
            role:         Some("customer".into()),
        };
        assert!(self.cache.store_otp(&cmd.otp_key_id().expect("id"), "482913").await.expect("store"));
        self.svc.otp_verify(cmd).await.map(|_| ())
    }
}

fn phone() -> String {
    format!("+639{:09}", Uuid::new_v4().as_u128() % 1_000_000_000)
}

#[tokio::test]
async fn five_wrong_passwords_pause_the_account() {
    let Some(w) = world().await else { return };
    w.user("a@test.invalid", None, true).await;
    w.user("b@test.invalid", None, true).await;
    for _ in 0..5 {
        assert!(matches!(w.login("a@test.invalid", "wrong").await, Err(AppError::Unauthorized(_))));
    }
    let r = w.login("a@test.invalid", PASSWORD).await;
    assert!(matches!(r, Err(AppError::BusinessRule(_))), "the right password must wait too: {r:?}");
    w.login("b@test.invalid", PASSWORD).await.expect("another account is unaffected");
}

#[tokio::test]
async fn a_good_sign_in_clears_earlier_mistakes() {
    let Some(w) = world().await else { return };
    w.user("a@test.invalid", None, true).await;
    for _ in 0..2 {
        for _ in 0..4 {
            assert!(w.login("a@test.invalid", "wrong").await.is_err());
        }
        w.login("a@test.invalid", PASSWORD).await.expect("four mistakes are allowed");
    }
}

#[tokio::test]
async fn an_unknown_address_is_paused_like_a_known_one() {
    let Some(w) = world().await else { return };
    for _ in 0..5 {
        assert!(matches!(w.login("nobody@test.invalid", "x").await, Err(AppError::Unauthorized(_))));
    }
    assert!(matches!(w.login("nobody@test.invalid", "x").await, Err(AppError::BusinessRule(_))));
}

#[tokio::test]
async fn phone_accounts_have_no_password_sign_in() {
    let Some(w) = world().await else { return };
    for email in ["639170000123@customer.logisticos.app", "639170000123@driver.logisticos.app"] {
        w.user(email, None, true).await;
        let r = w.login(email, PASSWORD).await;
        assert!(matches!(r, Err(AppError::Unauthorized(_))), "{email}: {r:?}");
    }
}

#[tokio::test]
async fn a_registered_phone_account_gets_an_unguessable_password() {
    let Some(w) = world().await else { return };
    let p = phone();
    w.code_sign_in(&p).await.expect("registers");
    let digits: String = p.chars().filter(char::is_ascii_digit).collect();
    let hash: String = sqlx::query_scalar("SELECT password_hash FROM identity.users WHERE tenant_id = $1")
        .bind(w.tenant).fetch_one(&w.pool).await.expect("hash");
    assert!(logisticos_auth::password::verify_password(&format!("Cust{digits}!Lgx"), &hash).is_err());
}

#[tokio::test]
async fn a_deactivated_account_cannot_sign_in_with_a_code() {
    let Some(w) = world().await else { return };
    let (on, off) = (phone(), phone());
    w.user("on@test.invalid", Some(&on), true).await;
    w.user("off@test.invalid", Some(&off), false).await;
    w.code_sign_in(&on).await.expect("active");
    let r = w.code_sign_in(&off).await;
    assert!(matches!(r, Err(AppError::Unauthorized(_))), "{r:?}");
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM identity.users WHERE tenant_id = $1")
        .bind(w.tenant).fetch_one(&w.pool).await.expect("count");
    assert_eq!(users, 2, "neither sign-in made a new account");
}

#[tokio::test]
async fn a_suspended_company_gets_no_code_sign_in_and_no_new_accounts() {
    let Some(w) = world().await else { return };
    let p = phone();
    w.user("on@test.invalid", Some(&p), true).await;
    sqlx::query("UPDATE identity.tenants SET is_active = FALSE WHERE id = $1")
        .bind(w.tenant).execute(&w.pool).await.expect("suspend");
    for number in [p, phone()] {
        let r = w.code_sign_in(&number).await;
        assert!(matches!(r, Err(AppError::Unauthorized(_))), "{r:?}");
    }
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM identity.users WHERE tenant_id = $1")
        .bind(w.tenant).fetch_one(&w.pool).await.expect("count");
    assert_eq!(users, 1);
}

/// An older phone account that later took a real email still has the old hash.
#[tokio::test]
async fn an_old_phone_derived_password_is_refused_under_any_address() {
    let Some(w) = world().await else { return };
    w.user("a@test.invalid", None, true).await;
    for old in ["Cust639170000123!Lgx", "Drv639170000123!Lgx"] {
        sqlx::query("UPDATE identity.users SET password_hash = $2 WHERE tenant_id = $1")
            .bind(w.tenant).bind(hash_password(old).expect("hash"))
            .execute(&w.pool).await.expect("old hash");
        let r = w.login("a@test.invalid", old).await;
        assert!(matches!(r, Err(AppError::Unauthorized(_))), "{r:?}");
    }
}

/// The reset itself, and that the general save cannot take it back.
#[tokio::test]
async fn a_password_reset_ends_earlier_sign_ins() {
    let Some(w) = world().await else { return };
    w.user("a@test.invalid", None, true).await;
    let users = PgUserRepository::new(w.pool.clone());
    let before = users
        .find_by_email(&TenantId::from_uuid(w.tenant), "a@test.invalid")
        .await.expect("query").expect("user");

    // Issued a minute ago: `iat` has whole seconds.
    let mut claims = RefreshClaims::new(before.id.inner(), w.tenant, 3600);
    claims.iat -= 60;
    let old = JwtService::new(SIGNING_KEY, 3600, 86_400)
        .issue_refresh_token(claims).expect("token");
    w.refresh(&old).await.expect("nothing is set yet");

    let raw = Uuid::new_v4().to_string();
    PgPasswordResetTokenRepository::new(w.pool.clone())
        .create_reset_token(before.id.inner(), w.tenant, &format!("{:x}", Sha256::digest(raw.as_bytes())))
        .await.expect("reset token");
    let new_password = "Another-Horse-10!";
    w.svc.reset_password(ResetPasswordCommand { token: raw, new_password: new_password.into() })
        .await.expect("reset");

    let r = w.refresh(&old).await;
    assert!(matches!(r, Err(AppError::Unauthorized(_))), "{r:?}");

    // A sign-in in the same second as the reset would be refused, so date the
    // reset back rather than wait.
    sqlx::query(
        "UPDATE identity.users SET sessions_valid_from = sessions_valid_from - INTERVAL '5 seconds'
         WHERE id = $1",
    )
    .bind(before.id.inner()).execute(&w.pool).await.expect("date back");
    let signed_in = w.svc.login(LoginCommand {
        tenant_slug: w.slug.clone(),
        email:       "a@test.invalid".into(),
        password:    new_password.into(),
    }).await.expect("the new password");
    w.refresh(&signed_in.refresh_token).await.expect("a sign-in after the reset");

    users.save(&before).await.expect("save a copy read before the reset");
    let r = w.refresh(&old).await;
    assert!(matches!(r, Err(AppError::Unauthorized(_))), "{r:?}");
    let r = w.login("a@test.invalid", PASSWORD).await;
    assert!(matches!(r, Err(AppError::Unauthorized(_))), "the old password is back: {r:?}");
    w.login("a@test.invalid", new_password).await.expect("the new password still works");
}

/// Returns once another connection is waiting for a lock that `holder` has.
async fn wait_until_blocked_by(pool: &PgPool, holder: i32) {
    let blocked = async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
            )
            .bind(holder).fetch_one(pool).await.expect("activity");
            if waiting > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), blocked).await.expect("nothing waited for the lock");
}

/// A transaction that has changed the user's row and not yet committed, with
/// the id of its connection.
async fn uncommitted_change<'a>(w: &'a World, sql: &str, user: &User) -> (Transaction<'a, Postgres>, i32) {
    let mut tx = w.pool.begin().await.expect("begin");
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *tx).await.expect("pid");
    sqlx::query(sql).bind(user.id.inner()).execute(&mut *tx).await.expect("change");
    (tx, pid)
}

#[tokio::test]
async fn a_refresh_during_a_reset_waits_for_it() {
    let Some(w) = world().await else { return };
    w.user("a@test.invalid", None, true).await;
    let user = PgUserRepository::new(w.pool.clone())
        .find_by_email(&TenantId::from_uuid(w.tenant), "a@test.invalid")
        .await.expect("query").expect("user");
    let mut claims = RefreshClaims::new(user.id.inner(), w.tenant, 3600);
    claims.iat -= 60;
    let old = JwtService::new(SIGNING_KEY, 3600, 86_400)
        .issue_refresh_token(claims).expect("token");

    let (reset, pid) = uncommitted_change(
        &w, "UPDATE identity.users SET sessions_valid_from = NOW() WHERE id = $1", &user,
    ).await;
    let svc = w.svc.clone();
    let refresh = tokio::spawn(async move {
        svc.refresh(RefreshTokenCommand { refresh_token: old }).await.map(|_| ())
    });

    wait_until_blocked_by(&w.pool, pid).await;
    assert!(!refresh.is_finished(), "the refresh did not wait");
    reset.commit().await.expect("commit");

    let r = tokio::time::timeout(Duration::from_secs(30), refresh).await.expect("hung").expect("task");
    assert!(matches!(r, Err(AppError::Unauthorized(_))), "{r:?}");
}

#[tokio::test]
async fn a_sign_in_overtaken_by_a_password_change_gets_no_tokens() {
    let Some(w) = world().await else { return };
    w.user("a@test.invalid", None, true).await;
    let users = PgUserRepository::new(w.pool.clone());
    let user = users
        .find_by_email(&TenantId::from_uuid(w.tenant), "a@test.invalid")
        .await.expect("query").expect("user");
    let now = chrono::Utc::now();
    assert!(!users.record_login(&user.id, "an outdated hash", now).await.expect("record"));
    assert!(users.record_login(&user.id, &user.password_hash, now).await.expect("record"));

    // The sign-in still reads and checks the old password, then has to wait.
    let (change, pid) = uncommitted_change(
        &w, "UPDATE identity.users SET password_hash = 'changed' WHERE id = $1", &user,
    ).await;
    let svc = w.svc.clone();
    let tenant_slug = w.slug.clone();
    let sign_in = tokio::spawn(async move {
        let cmd = LoginCommand { tenant_slug, email: "a@test.invalid".into(), password: PASSWORD.into() };
        svc.login(cmd).await.map(|_| ())
    });

    wait_until_blocked_by(&w.pool, pid).await;
    assert!(!sign_in.is_finished(), "the sign-in did not wait");
    change.commit().await.expect("commit");

    let r = tokio::time::timeout(Duration::from_secs(30), sign_in).await.expect("hung").expect("task");
    assert!(matches!(r, Err(AppError::Unauthorized(_))), "{r:?}");
}
