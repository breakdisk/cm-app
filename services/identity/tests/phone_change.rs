//! Phone changes need a code, and only confirmed numbers stand for a person,
//! against a real database and Redis. Skipped locally when either URL is unset;
//! fatal in CI.

use std::sync::Arc;

use logisticos_auth::jwt::JwtService;
use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::application::commands::{InviteUserCommand, OtpVerifyCommand, UpdateUserSelfCommand};
use logisticos_identity::application::services::profile_service::{PhoneEdit, NOT_SENT};
use logisticos_identity::application::services::{AuthService, InvitationService, ProfileService, TenantService};
use logisticos_identity::domain::{entities::User, repositories::UserRepository};
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use logisticos_types::{TenantId, UserId};
use sqlx::PgPool;
use uuid::Uuid;

const CODE: &str = "482913";

struct World {
    auth:    AuthService,
    profile: ProfileService,
    staff:   TenantService,
    users:   Arc<PgUserRepository>,
    jwt:     Arc<JwtService>,
    cache:   Arc<RedisCache>,
    pool:    PgPool,
    tenant:  Uuid,
    slug:    String,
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
    let users = Arc::new(PgUserRepository::new(pool.clone()));
    let tenants = Arc::new(PgTenantRepository::new(pool.clone()));
    let jwt = Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400));
    // No broker: publishing fails after its timeout.
    let kafka = Arc::new(KafkaProducer::new("localhost:1").expect("producer"));
    let auth = AuthService::new(
        tenants.clone(),
        users.clone(),
        Arc::new(PgAuthIdentityRepository::new(pool.clone())),
        Arc::new(PgPricingFeatureRepository::new(pool.clone())),
        Arc::new(PgPartnerMembershipRepository::new(pool.clone())),
        jwt.clone(),
        Arc::new(PgPasswordResetTokenRepository::new(pool.clone())),
        Arc::new(PgEmailVerificationTokenRepository::new(pool.clone())),
        cache.clone(),
        Arc::new(LogEmailAdapter),
        "http://localhost".into(),
        kafka.clone(),
        Arc::new(InvitationService::new(
            Arc::new(PgInvitationRepository::new(pool.clone())),
            tenants.clone(),
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
    );
    let profile = ProfileService::new(users.clone(), cache.clone(), kafka.clone());
    let staff = TenantService::new(
        tenants, users.clone(), kafka, Arc::new(PgDriverInviteTokenRepository::new(pool.clone())),
    );
    let tenant = Uuid::new_v4();
    let slug = format!("t-{}", tenant.simple());
    sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'T', $2, 'o@test.invalid')")
        .bind(tenant).bind(&slug).execute(&pool).await.expect("tenant");
    Some(World { auth, profile, staff, users, jwt, cache, pool, tenant, slug })
}

impl World {
    async fn account(&self, email: &str, role: &str, phone: Option<&str>, confirmed: bool) -> UserId {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO identity.users
                 (id, tenant_id, email, password_hash, first_name, last_name, roles, phone_number, phone_confirmed)
             VALUES ($1, $2, $3, 'x', 'F', 'L', ARRAY[$4], $5, $6)",
        )
        .bind(id).bind(self.tenant).bind(email).bind(role).bind(phone).bind(confirmed)
        .execute(&self.pool).await.expect("user");
        UserId::from_uuid(id)
    }

    async fn user(&self, role: &str, phone: Option<&str>, confirmed: bool) -> UserId {
        self.account(&format!("{}@test.invalid", Uuid::new_v4().simple()), role, phone, confirmed).await
    }

    async fn stored(&self, id: &UserId) -> User {
        self.users.find_by_id(id).await.expect("read").expect("user")
    }

    /// (number, confirmed)
    async fn phone(&self, id: &UserId) -> (Option<String>, bool) {
        let u = self.stored(id).await;
        (u.phone_number, u.phone_confirmed)
    }

    async fn put(&self, id: &UserId, phone: &str, code: Option<&str>) -> Result<Option<PhoneEdit>, AppError> {
        let cmd = UpdateUserSelfCommand {
            first_name:   None,
            last_name:    None,
            phone_number: Some(phone.into()),
            phone_code:   code.map(Into::into),
        };
        self.profile.update(id, cmd).await.map(|(_, edit)| edit)
    }

    /// Save a number with the code that was sent to it.
    async fn change(&self, id: &UserId, phone: &str) -> Result<Option<PhoneEdit>, AppError> {
        assert!(self.cache.store_phone_code(id.inner(), phone, CODE).await.expect("store"));
        self.put(id, phone, Some(CODE)).await
    }

    /// Sign in by code; the account that opened and the phone on its token.
    async fn sign_in(&self, phone: &str, role: &str) -> (UserId, Option<String>) {
        assert!(self.cache.store_otp(phone, CODE).await.expect("store"));
        let done = self.auth.otp_verify(OtpVerifyCommand {
            phone_number: Some(phone.into()),
            email:        None,
            otp_code:     CODE.into(),
            tenant_slug:  Some(self.slug.clone()),
            role:         Some(role.into()),
        }).await.expect("sign in");
        let claims = self.jwt.validate_access_token(&done.access_token).expect("token").claims;
        (UserId::from_uuid(claims.user_id), claims.phone)
    }
}

/// A number no other test run has used.
fn phone() -> String {
    format!("+639{:09}", Uuid::new_v4().as_u128() % 1_000_000_000)
}

fn refused(r: Result<Option<PhoneEdit>, AppError>) {
    assert!(matches!(r, Err(AppError::Validation(_))), "{r:?}");
}

#[tokio::test]
async fn a_number_is_saved_only_with_its_own_code() {
    let Some(w) = world().await else { return };
    let (old, new) = (phone(), phone());
    let id = w.user("customer", Some(&old), true).await;
    let other = w.user("customer", None, false).await;

    refused(w.put(&id, &new, None).await);
    refused(w.put(&id, &new, Some("123456")).await);
    assert!(w.cache.store_otp(&new, CODE).await.expect("store"));
    refused(w.put(&id, &new, Some(CODE)).await); // a sign-in code
    assert!(w.cache.store_phone_code(other.inner(), &new, CODE).await.expect("store"));
    refused(w.put(&id, &new, Some(CODE)).await); // another account's code
    assert!(w.cache.store_phone_code(id.inner(), &phone(), CODE).await.expect("store"));
    refused(w.put(&id, &new, Some(CODE)).await); // a code for another number
    assert_eq!(w.phone(&id).await, (Some(old), true));

    assert_eq!(w.change(&id, &new).await.expect("change"), Some(PhoneEdit::Changed));
    assert_eq!(w.phone(&id).await, (Some(new.clone()), true));
    refused(w.put(&id, &phone(), Some(CODE)).await); // used once
    assert_eq!(w.put(&id, &new, None).await.expect("same number"), None);
}

#[tokio::test]
async fn removing_a_number_needs_no_code_and_still_lets_the_owner_in() {
    let Some(w) = world().await else { return };
    let p = phone();
    let (id, _) = w.sign_in(&p, "customer").await;
    assert_eq!(w.put(&id, " ", None).await.expect("remove"), Some(PhoneEdit::Removed));
    assert_eq!(w.phone(&id).await, (None, false));
    assert_eq!(w.put(&id, "", None).await.expect("again"), None);
    assert_eq!(w.sign_in(&p, "customer").await, (id, None));
}

#[tokio::test]
async fn an_unconfirmed_number_moves_to_whoever_confirms_it() {
    let Some(w) = world().await else { return };
    let (a, b) = (phone(), phone());
    let holder = w.user("customer", Some(&a), false).await;
    let owner = w.user("customer", None, false).await;
    w.change(&owner, &a).await.expect("change");
    assert_eq!(w.phone(&holder).await, (None, false));
    assert_eq!(w.phone(&owner).await, (Some(a), true));

    // By signing in, too; a merchant's typed number does not stop it.
    let merchant = w.user("merchant", Some(&b), false).await;
    let (new, on_token) = w.sign_in(&b, "customer").await;
    assert_ne!(new, merchant);
    assert_eq!(on_token, Some(b.clone()));
    assert_eq!(w.phone(&merchant).await, (None, false));
    assert_eq!(w.phone(&new).await, (Some(b), true));
}

#[tokio::test]
async fn a_confirmed_number_stays_with_its_account() {
    let Some(w) = world().await else { return };
    let p = phone();
    let owner = w.user("customer", Some(&p), true).await;
    let other = w.user("customer", None, false).await;
    let r = w.change(&other, &p).await;
    assert!(matches!(r, Err(AppError::Conflict(_))), "{r:?}");
    assert_eq!(w.phone(&owner).await, (Some(p), true));
    assert_eq!(w.phone(&other).await, (None, false));
}

#[tokio::test]
async fn two_claims_on_one_number_leave_one_owner() {
    let Some(w) = world().await else { return };
    for _ in 0..5 {
        let p = phone();
        let (a, b) = (w.user("customer", None, false).await, w.user("customer", None, false).await);
        let (x, y) = tokio::join!(w.users.set_phone(&a, Some(&p)), w.users.set_phone(&b, Some(&p)));
        assert_ne!(x.expect("first"), y.expect("second"));
    }
}

#[tokio::test]
async fn after_a_change_the_old_number_opens_a_different_account() {
    let Some(w) = world().await else { return };
    let (old, new) = (phone(), phone());
    let (id, _) = w.sign_in(&old, "customer").await;
    w.change(&id, &new).await.expect("change");

    assert_eq!(w.sign_in(&new, "customer").await, (id.clone(), Some(new)));
    let (stranger, on_token) = w.sign_in(&old, "customer").await;
    assert_ne!(stranger, id);
    assert_eq!(on_token, Some(old.clone()));
    assert_eq!(w.sign_in(&old, "customer").await.0, stranger, "and the same one next time");
}

#[tokio::test]
async fn an_unconfirmed_number_is_not_on_the_token_until_its_owner_signs_in_with_it() {
    let Some(w) = world().await else { return };
    let (p, typed) = (phone(), phone());
    let id = w.account(&format!("{}@customer.logisticos.app", &p[1..]), "customer", Some(&typed), false).await;
    assert_eq!(w.sign_in(&p, "customer").await, (id, None));

    let q = phone();
    let id = w.account(&format!("{}@customer.logisticos.app", &q[1..]), "customer", Some(&q), false).await;
    assert_eq!(w.sign_in(&q, "customer").await, (id, Some(q)));
}

#[tokio::test]
async fn a_driver_invited_by_staff_signs_in_with_that_number() {
    let Some(w) = world().await else { return };
    let p = phone();
    let typed_by = w.user("merchant", Some(&p), false).await;
    let driver = w.staff.invite_user(&TenantId::from_uuid(w.tenant), InviteUserCommand {
        email:        format!("{}@test.invalid", Uuid::new_v4().simple()),
        first_name:   "D".into(),
        last_name:    "R".into(),
        roles:        vec!["driver".into()],
        phone_number: Some(p.clone()),
    }).await.expect("invite");
    assert_eq!(w.phone(&typed_by).await, (None, false));
    assert_eq!(w.sign_in(&p, "driver").await, (driver.id, Some(p)));
}

#[tokio::test]
async fn a_stale_copy_does_not_bring_the_old_number_back() {
    let Some(w) = world().await else { return };
    let (old, new) = (phone(), phone());
    let id = w.user("customer", Some(&old), true).await;
    let stale = w.stored(&id).await;
    w.change(&id, &new).await.expect("change");
    w.users.save(&stale).await.expect("save");
    assert_eq!(w.phone(&id).await, (Some(new), true));
}

#[tokio::test]
async fn push_devices_match_confirmed_numbers_only() {
    let Some(w) = world().await else { return };
    let tokens = PgPushTokenRepository::new(w.pool.clone());
    for (confirmed, found) in [(true, 1), (false, 0)] {
        let p = phone();
        let id = w.user("customer", Some(&p), confirmed).await;
        sqlx::query(
            "INSERT INTO identity.push_tokens (tenant_id, user_id, token, platform, app)
             VALUES ($1, $2, $3, 'android', 'customer')",
        )
        .bind(w.tenant).bind(id.inner()).bind(format!("tok-{}", Uuid::new_v4()))
        .execute(&w.pool).await.expect("token");
        let list = tokens.list_by_contact(w.tenant, "customer", None, &[p]).await.expect("list");
        assert_eq!(list.len(), found);
    }
}

#[tokio::test]
async fn a_code_that_cannot_be_handed_over_is_reported() {
    let Some(w) = world().await else { return };
    let id = w.user("customer", None, false).await;
    let r = w.profile.send_phone_code(&id, &phone()).await;
    assert!(matches!(&r, Err(AppError::ServiceUnavailable(m)) if m == NOT_SENT), "{r:?}");
}

/// The migration's own statement, held to this test's tenant.
#[tokio::test]
async fn stored_numbers_start_confirmed_only_when_a_code_or_staff_set_them() {
    let Some(w) = world().await else { return };
    let sql = include_str!("../migrations/0023_users_phone_confirmed.sql");
    let update = sql[sql.find("UPDATE identity.users").expect("update")..].trim_end().trim_end_matches(';');

    let (own, typed) = (phone(), phone());
    let cases = [
        (w.account(&format!("{}@customer.logisticos.app", &own[1..]), "customer", Some(&own), false).await, true),
        (w.account(&format!("{}@driver.logisticos.app", &phone()[1..]), "driver", Some(&typed), false).await, false),
        (w.user("driver", Some(&phone()), false).await, true),
        (w.user("hub_scanner", Some(&phone()), false).await, true),
        (w.user("customer", Some(&phone()), false).await, false),
        (w.user("merchant", Some(&phone()), false).await, false),
        (w.user("driver", None, false).await, false),
    ];
    sqlx::query(&format!("{update} AND tenant_id = '{}'", w.tenant)).execute(&w.pool).await.expect("backfill");
    for (n, (id, confirmed)) in cases.iter().enumerate() {
        assert_eq!(w.phone(id).await.1, *confirmed, "case {n}");
    }
}
