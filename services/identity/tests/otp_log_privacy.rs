//! Signing in with a one-time code leaves no code, phone number or email
//! address in the logs, development shortcut or not.
//!
//! Sending needs Redis; signing in also needs Postgres with identity's
//! migrations. Skipped locally when a URL is unset; fatal in CI.

mod support;

use std::sync::Arc;

use logisticos_auth::jwt::JwtService;
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::application::commands::{OtpSendCommand, OtpVerifyCommand};
use logisticos_identity::application::services::{auth_service::AuthService, InvitationService};
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use sqlx::PgPool;
use support::{capture_logs, lines_with, logs};
use uuid::Uuid;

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

/// Kafka is unreachable, so an email code takes the direct-mail fallback too.
fn service(pool: &PgPool, cache: Arc<RedisCache>) -> AuthService {
    AuthService::new(
        Arc::new(PgTenantRepository::new(pool.clone())),
        Arc::new(PgUserRepository::new(pool.clone())),
        Arc::new(PgAuthIdentityRepository::new(pool.clone())),
        Arc::new(PgPricingFeatureRepository::new(pool.clone())),
        Arc::new(PgPartnerMembershipRepository::new(pool.clone())),
        Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400)),
        Arc::new(PgPasswordResetTokenRepository::new(pool.clone())),
        Arc::new(PgEmailVerificationTokenRepository::new(pool.clone())),
        cache,
        Arc::new(LogEmailAdapter),
        "http://localhost".into(),
        Arc::new(KafkaProducer::new("localhost:1").expect("producer")),
        Arc::new(InvitationService::new(
            Arc::new(PgInvitationRepository::new(pool.clone())),
            Arc::new(PgTenantRepository::new(pool.clone())),
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
    )
}

/// The digits after the country code, unlike any other test run's.
fn digits() -> String {
    format!("9{:09}", Uuid::new_v4().as_u128() % 1_000_000_000)
}

async fn stored_code(redis_url: &str, id: &str) -> String {
    let mut conn = redis::Client::open(redis_url).expect("redis url")
        .get_multiplexed_async_connection().await.expect("redis");
    redis::cmd("GET").arg(format!("identity:otp:{id}")).query_async(&mut conn).await.expect("the code just sent")
}

#[tokio::test]
async fn sending_a_code_logs_neither_the_code_nor_who_it_is_for() {
    let Some(redis_url) = url("REDIS_URL") else { return };
    // With the shortcut on: that is when the code used to be printed.
    std::env::set_var("AUTH__ALLOW_DEV_OTP", "true");
    capture_logs();
    let pool = PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").expect("lazy pool");
    let svc = service(&pool, Arc::new(RedisCache::new(&redis_url).expect("redis url")));
    let (number, name) = (digits(), Uuid::new_v4().simple().to_string());
    let (phone, email) = (format!("+63{number}"), format!("{name}@example.com"));

    let send = |phone: Option<&str>, email: Option<&str>| svc.otp_send(OtpSendCommand {
        phone_number: phone.map(Into::into),
        email:        email.map(Into::into),
        tenant_slug:  None,
        role:         None,
    });
    let (by_phone, by_email) = tokio::join!(send(Some(&phone), None), send(None, Some(&email)));
    by_phone.expect("phone code");
    by_email.expect("email code");

    let masked = format!("***{}", &number[6..]);
    assert!(!lines_with(&masked).is_empty(), "no line about the phone:\n{}", logs());
    assert!(!lines_with("***@example.com").is_empty(), "no line about the email:\n{}", logs());
    for secret in [
        number, name, stored_code(&redis_url, &phone).await, stored_code(&redis_url, &email).await,
    ] {
        // Timestamps have six decimals, so a code is looked for as a whole word.
        let found: Vec<_> = lines_with(&secret).into_iter()
            .filter(|l| l.split(|c: char| !c.is_alphanumeric()).skip(6).any(|w| w.contains(&secret)))
            .collect();
        assert_eq!(found, Vec::<String>::new(), "{secret}");
    }
}

#[tokio::test]
async fn signing_in_with_a_code_does_not_log_who_did() {
    let (Some(db), Some(redis_url)) = (url("DATABASE_URL"), url("REDIS_URL")) else { return };
    capture_logs();
    let pool = PgPool::connect(&db).await.expect("connect");
    let cache = Arc::new(RedisCache::new(&redis_url).expect("redis url"));
    let svc = service(&pool, cache.clone());
    let tenant = Uuid::new_v4();
    let slug = format!("t-{}", tenant.simple());
    sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'T', $2, 'o@test.invalid')")
        .bind(tenant).bind(&slug).execute(&pool).await.expect("tenant");

    let verify = |id: String, phone: Option<String>, email: Option<String>| {
        let (svc, cache, slug) = (&svc, &cache, slug.clone());
        async move {
            assert!(cache.store_otp(&id, "482913").await.expect("store"));
            svc.otp_verify(OtpVerifyCommand {
                phone_number: phone,
                email,
                otp_code:    "482913".into(),
                tenant_slug: Some(slug),
                role:        Some("driver".into()),
            }).await.expect("signed in")
        }
    };
    let (number, name) = (digits(), Uuid::new_v4().simple().to_string());
    let phone = format!("+63{number}");
    // The first makes the account, the second finds it by its number.
    for _ in 0..2 {
        verify(phone.clone(), Some(phone.clone()), None).await;
    }
    let email = format!("{name}@example.com");
    sqlx::query(
        "INSERT INTO identity.users (id, tenant_id, email, password_hash, first_name, last_name, roles)
         VALUES ($1, $2, $3, 'x', 'F', 'L', ARRAY['driver'])",
    )
    .bind(Uuid::new_v4()).bind(tenant).bind(&email).execute(&pool).await.expect("user");
    verify(email.clone(), None, Some(email)).await;

    let logs = logs();
    for line in ["Auto-registered user via OTP", "no pre-registered driver", "resolved pre-registered user", "OTP login successful"] {
        assert!(logs.contains(line), "{line}:\n{logs}");
    }
    for private in [number, name] {
        assert_eq!(lines_with(&private), Vec::<String>::new(), "{private}");
    }
}
