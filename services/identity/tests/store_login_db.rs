//! Store sign-in against a real database: who may be invited, which role mixes
//! are refused, and that no token is issued to a store user without a
//! membership. Skipped locally when DATABASE_URL or REDIS_URL is unset; fatal
//! in CI.

use std::sync::Arc;

use logisticos_auth::{claims::Claims, jwt::JwtService, password::hash_password};
use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::application::services::InvitationService;
use logisticos_identity::application::commands::{
    ExchangeFirebaseCommand, InviteUserCommand, LoginCommand, OtpVerifyCommand, RefreshTokenCommand,
};
use logisticos_identity::application::services::{auth_service::AuthService, tenant_service::TenantService};
use logisticos_identity::domain::entities::{NewPartnerMembership, User};
use logisticos_identity::domain::repositories::PartnerMembershipRepository;
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use sqlx::PgPool;
use uuid::Uuid;

const PASSWORD: &str = "Correct-Horse-9!";

struct World {
    auth:        AuthService,
    tenants:     TenantService,
    memberships: PgPartnerMembershipRepository,
    cache:       Arc<RedisCache>,
    jwt:         Arc<JwtService>,
    pool:        PgPool,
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
    let auth = AuthService::new(
        Arc::new(PgTenantRepository::new(pool.clone())),
        Arc::new(PgUserRepository::new(pool.clone())),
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
            Arc::new(PgTenantRepository::new(pool.clone())),
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
    );
    let tenants = TenantService::new(
        Arc::new(PgTenantRepository::new(pool.clone())),
        Arc::new(PgUserRepository::new(pool.clone())),
        kafka,
        Arc::new(PgDriverInviteTokenRepository::new(pool.clone())),
    );
    let memberships = PgPartnerMembershipRepository::new(pool.clone());
    Some(World { auth, tenants, memberships, cache, jwt, pool })
}

fn email() -> String {
    format!("s-{}@test.invalid", Uuid::new_v4().simple())
}

fn roles(r: &[&str]) -> Vec<String> {
    r.iter().map(|s| (*s).to_owned()).collect()
}

impl World {
    async fn tenant(&self) -> (Uuid, String) {
        let id = Uuid::new_v4();
        let slug = format!("t-{}", id.simple());
        sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'Acme Secret Name', $2, 'o@test.invalid')")
            .bind(id).bind(&slug).execute(&self.pool).await.expect("tenant");
        (id, slug)
    }

    async fn invite(&self, tenant: Uuid, email: &str, r: &[&str]) -> Result<User, AppError> {
        self.tenants.invite_user(&logisticos_types::TenantId::from_uuid(tenant), InviteUserCommand {
            email: email.into(),
            first_name: "F".into(),
            last_name: "L".into(),
            roles: roles(r),
            phone_number: r.contains(&"driver").then(|| "+639170000000".into()),
        }).await
    }

    async fn change_role(&self, tenant: Uuid, user: Uuid, role: &str, assign: bool) -> Result<User, AppError> {
        self.tenants.change_user_role(&logisticos_types::TenantId::from_uuid(tenant), user, role, assign).await
    }

    async fn link(&self, tenant: Uuid, user: Uuid) -> Uuid {
        let carrier = Uuid::new_v4();
        self.memberships.upsert_active(&NewPartnerMembership {
            tenant_id: tenant, user_id: user, carrier_id: carrier, role: "store_manager".into(),
        }).await.expect("membership");
        carrier
    }

    async fn suspend(&self, user: Uuid) {
        sqlx::query("UPDATE identity.partner_memberships SET status = 'suspended' WHERE user_id = $1")
            .bind(user).execute(&self.pool).await.expect("suspend");
    }

    async fn exchange(&self, uid: &str, email: &str, role: &str) -> Result<Claims, AppError> {
        let r = self.auth.exchange_firebase(ExchangeFirebaseCommand {
            firebase_uid: uid.into(),
            email: email.into(),
            email_verified: true,
            role: role.into(),
            display_name: None,
            partner_slug: None,
            partner_sig: None,
            accept_invitation_id: None,
            vendor_company: None,
        }).await?;
        Ok(self.claims(&r.access_token))
    }

    fn claims(&self, token: &str) -> Claims {
        self.jwt.validate_access_token(token).expect("access token").claims
    }

    fn refresh_token(&self, user: Uuid, tenant: Uuid) -> RefreshTokenCommand {
        let c = logisticos_auth::claims::RefreshClaims::new(user, tenant, 3600);
        RefreshTokenCommand { refresh_token: self.jwt.issue_refresh_token(c).expect("refresh token") }
    }

    async fn set_password(&self, user: Uuid) {
        sqlx::query("UPDATE identity.users SET password_hash = $2 WHERE id = $1")
            .bind(user).bind(hash_password(PASSWORD).expect("hash"))
            .execute(&self.pool).await.expect("password");
    }

    async fn users_with(&self, email: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM identity.users WHERE lower(email) = lower($1)")
            .bind(email).fetch_one(&self.pool).await.expect("count")
    }
}

fn uid() -> String {
    Uuid::new_v4().simple().to_string()
}

fn assert_refused<T: std::fmt::Debug>(r: Result<T, AppError>, reason: &str) {
    match r {
        Err(AppError::Forbidden { resource }) => assert_eq!(resource, reason),
        other => panic!("expected Forbidden {reason}, got {other:?}"),
    }
}

// ── Invites ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_store_user_is_invited_with_one_or_both_store_roles() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    for r in [&["store_manager"][..], &["store_clerk"], &["store_manager", "store_clerk"]] {
        let u = w.invite(t, &email(), r).await.expect("invited");
        assert_eq!(u.roles, roles(r));
        assert!(u.can_login());
    }
}

#[tokio::test]
async fn an_invite_mixing_store_and_other_roles_is_refused() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    for store in ["store_manager", "store_clerk"] {
        for other in ["partner", "merchant", "admin", "tenant_admin", "dispatcher", "driver",
                      "finance", "readonly", "customer", "hub_scanner", "made_up"] {
            let e = email();
            let r = w.invite(t, &e, &[store, other]).await;
            assert!(matches!(r, Err(AppError::Validation(_))), "{store}+{other}: {r:?}");
            assert_eq!(w.users_with(&e).await, 0);
        }
    }
}

#[tokio::test]
async fn a_store_email_must_be_new_to_the_whole_platform() {
    let Some(w) = world().await else { return };
    let (a, _) = w.tenant().await;
    let (b, _) = w.tenant().await;
    let e = email();
    w.invite(a, &e, &["merchant"]).await.expect("merchant");
    for (tenant, address) in [(b, e.clone()), (b, e.to_uppercase())] {
        let err = w.invite(tenant, &address, &["store_clerk"]).await.expect_err("taken");
        let AppError::Conflict(msg) = &err else { panic!("{err:?}") };
        assert!(msg.contains("already in use"), "{msg}");
        assert!(!msg.contains("Acme") && !msg.contains(&a.to_string()), "{msg}");
    }
    assert_eq!(w.users_with(&e).await, 1);
}

#[tokio::test]
async fn a_signed_in_store_email_cannot_be_taken_by_a_later_invite() {
    let Some(w) = world().await else { return };
    let (a, _) = w.tenant().await;
    let (b, _) = w.tenant().await;
    let e = email();
    let u = w.invite(a, &e, &["store_manager"]).await.expect("store");
    w.link(a, u.id.inner()).await;
    w.exchange(&uid(), &e, "partner").await.expect("first sign-in");
    for r in ["partner", "admin", "merchant", "store_manager"] {
        let got = w.invite(b, &e, &[r]).await;
        assert!(matches!(got, Err(AppError::Conflict(_))), "{r}: {got:?}");
    }
    assert_eq!(w.users_with(&e).await, 1);
}

#[tokio::test]
async fn a_pending_store_invite_refuses_nobody_else() {
    let Some(w) = world().await else { return };
    let (a, _) = w.tenant().await;
    let (b, _) = w.tenant().await;
    for r in ["partner", "admin", "merchant"] {
        let e = email();
        w.invite(a, &e, &["store_manager"]).await.expect("store");
        w.invite(b, &e, &[r]).await.unwrap_or_else(|err| panic!("{r}: {err:?}"));
        assert_eq!(w.users_with(&e).await, 2);
    }
}

#[tokio::test]
async fn a_pending_store_invite_does_not_change_another_portals_onboarding() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;

    let e = email();
    w.invite(t, &e, &["store_clerk"]).await.expect("store");
    let c = w.exchange(&uid(), &e, "merchant").await.expect("merchant onboarding");
    // Alone in a new tenant, so also its owner.
    assert_eq!(c.roles, roles(&["merchant", "merchant_owner"]));
    assert_ne!(c.tenant_id, t);

    let e = email();
    w.invite(t, &e, &["store_clerk"]).await.expect("store");
    for role in ["admin", "tenant_admin"] {
        assert_refused(w.exchange(&uid(), &e, role).await, "user_not_invited");
    }
    assert_refused(w.exchange(&uid(), &e, "customer").await, "tenant_required");
    assert_eq!(w.users_with(&e).await, 1);
}

/// The inviting company's own signed customer link must not land on the invite.
#[tokio::test]
async fn a_customer_link_of_the_inviting_company_does_not_take_the_pending_invite() {
    use base64::Engine;
    use hmac::{Hmac, Mac};

    let Some(w) = world().await else { return };
    let (t, slug) = w.tenant().await;
    let (e, uid) = (email(), uid());
    let u = w.invite(t, &e, &["store_clerk"]).await.expect("store");

    let secret = "test-only-partner-secret";
    std::env::set_var("LOGISTICOS_PARTNER_HMAC_SECRET", secret);
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("key");
    mac.update(format!("{slug}:{uid}").as_bytes());
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());

    let got = w.auth.exchange_firebase(ExchangeFirebaseCommand {
        firebase_uid: uid,
        email: e,
        email_verified: true,
        role: "customer".into(),
        display_name: None,
        partner_slug: Some(slug),
        partner_sig: Some(sig),
        accept_invitation_id: None,
        vendor_company: None,
    }).await;
    assert_refused(got, "role_mismatch");
    let linked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM identity.auth_identities WHERE user_id = $1")
        .bind(u.id.inner()).fetch_one(&w.pool).await.expect("count");
    assert_eq!(linked, 0);
}

#[tokio::test]
async fn another_account_on_the_address_wins_over_a_pending_invite() {
    let Some(w) = world().await else { return };
    let (a, _) = w.tenant().await;
    let (b, _) = w.tenant().await;
    let e = email();
    let store = w.invite(a, &e, &["store_clerk"]).await.expect("store");
    w.link(a, store.id.inner()).await;
    w.invite(b, &e, &["partner"]).await.expect("partner elsewhere");
    let c = w.exchange(&uid(), &e, "partner").await.expect("partner sign-in");
    assert_eq!((c.tenant_id, c.roles), (b, roles(&["partner"])));
}

#[tokio::test]
async fn a_suspended_company_links_nobody() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    for r in ["partner", "store_clerk"] {
        let e = email();
        let u = w.invite(t, &e, &[r]).await.expect("user");
        sqlx::query("UPDATE identity.tenants SET is_active = FALSE WHERE id = $1")
            .bind(t).execute(&w.pool).await.expect("suspend");
        let got = w.exchange(&uid(), &e, "partner").await;
        assert!(
            matches!(&got, Err(AppError::Forbidden { resource }) if resource == "company_closed"),
            "{r}: {got:?}"
        );
        let linked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM identity.auth_identities WHERE user_id = $1")
            .bind(u.id.inner()).fetch_one(&w.pool).await.expect("count");
        assert_eq!(linked, 0, "{r}");
        sqlx::query("UPDATE identity.tenants SET is_active = TRUE WHERE id = $1")
            .bind(t).execute(&w.pool).await.expect("restore");
    }
}

#[tokio::test]
async fn a_store_email_is_stored_as_the_sign_in_will_send_it() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    let e = email();
    let u = w.invite(t, &format!(" {} ", e.to_uppercase()), &["store_clerk"]).await.expect("store");
    assert_eq!(u.email, e);
    let again = w.invite(t, &e.to_uppercase(), &["store_clerk"]).await.expect("same invite again");
    assert_eq!(again.id, u.id);
}

#[tokio::test]
async fn two_companies_inviting_one_email_at_once_create_one_user() {
    let Some(w) = world().await else { return };
    let (a, _) = w.tenant().await;
    let (b, _) = w.tenant().await;
    for _ in 0..5 {
        let e = email();
        let (x, y) = tokio::join!(w.invite(a, &e, &["store_clerk"]), w.invite(b, &e, &["store_manager"]));
        assert!(x.is_ok() != y.is_ok(), "{x:?} / {y:?}");
        assert_eq!(w.users_with(&e).await, 1);
    }
}

// ── Role changes ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_role_change_cannot_mix_store_and_other_roles() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    for other in ["partner", "merchant", "admin", "driver", "dispatcher", "readonly"] {
        let u = w.invite(t, &email(), &[other]).await.expect("user");
        let r = w.change_role(t, u.id.inner(), "store_clerk", true).await;
        assert!(matches!(r, Err(AppError::Conflict(_))), "store onto {other}: {r:?}");
    }
    let s = w.invite(t, &email(), &["store_manager"]).await.expect("store");
    for other in ["hub_scanner", "driver", "readonly", "dispatcher"] {
        let r = w.change_role(t, s.id.inner(), other, true).await;
        assert!(matches!(r, Err(AppError::Conflict(_))), "{other} onto store: {r:?}");
    }
    let s = w.change_role(t, s.id.inner(), "store_clerk", true).await.expect("second store role");
    assert_eq!(s.roles, roles(&["store_manager", "store_clerk"]));
    let s = w.change_role(t, s.id.inner(), "store_manager", false).await.expect("revoke");
    assert_eq!(s.roles, roles(&["store_clerk"]));
}

/// A user saved with a mix before the rule existed can still be cleaned up.
#[tokio::test]
async fn a_mixed_user_can_have_a_role_taken_away() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    let u = w.invite(t, &email(), &["driver"]).await.expect("user");
    sqlx::query("UPDATE identity.users SET roles = '{driver,store_clerk}' WHERE id = $1")
        .bind(u.id.inner()).execute(&w.pool).await.expect("mix");
    let u = w.change_role(t, u.id.inner(), "driver", false).await.expect("revoke");
    assert_eq!(u.roles, roles(&["store_clerk"]));
}

#[tokio::test]
async fn a_shared_email_cannot_be_turned_into_a_store_login() {
    let Some(w) = world().await else { return };
    let (a, _) = w.tenant().await;
    let (b, _) = w.tenant().await;
    let e = email();
    w.invite(a, &e, &["merchant"]).await.expect("a");
    let u = w.invite(b, &e, &["dispatcher"]).await.expect("b");
    w.change_role(b, u.id.inner(), "dispatcher", false).await.expect("revoke");
    let r = w.change_role(b, u.id.inner(), "store_clerk", true).await;
    assert!(matches!(r, Err(AppError::Conflict(_))), "{r:?}");
}

#[tokio::test]
async fn another_companys_user_cannot_be_changed() {
    let Some(w) = world().await else { return };
    let (a, _) = w.tenant().await;
    let (b, _) = w.tenant().await;
    let u = w.invite(a, &email(), &["store_clerk"]).await.expect("user");
    let r = w.change_role(b, u.id.inner(), "store_manager", true).await;
    assert!(matches!(r, Err(AppError::NotFound { .. })), "{r:?}");
}

// ── Sign-in ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_linked_store_user_signs_in_through_the_partner_option() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    let (e, uid) = (email(), uid());
    let u = w.invite(t, &e, &["store_manager", "store_clerk"]).await.expect("store");
    let carrier = w.link(t, u.id.inner()).await;
    for attempt in ["first", "later"] {
        let c = w.exchange(&uid, &e, "partner").await.expect(attempt);
        assert_eq!(c.pid, Some(carrier), "{attempt}");
        assert_eq!(c.roles, roles(&["store_manager", "store_clerk"]), "{attempt}");
        assert!(c.permissions.iter().any(|p| p == "totes:release"), "{attempt}");
        assert!(!c.permissions.iter().any(|p| p.starts_with("carriers:") || p.starts_with("shipments:")), "{attempt}");
    }
    let r = w.auth.refresh(w.refresh_token(u.id.inner(), t)).await.expect("refresh");
    assert_eq!(w.claims(&r.access_token).pid, Some(carrier));
}

#[tokio::test]
async fn a_store_user_asking_for_another_portal_is_refused() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    let (e, uid) = (email(), uid());
    let u = w.invite(t, &e, &["store_manager"]).await.expect("store");
    w.link(t, u.id.inner()).await;
    w.exchange(&uid, &e, "partner").await.expect("linked");
    for role in ["admin", "tenant_admin", "merchant", "customer"] {
        assert_refused(w.exchange(&uid, &e, role).await, "role_mismatch");
        // Nor with another identity on the same address.
        assert_refused(w.exchange(&self::uid(), &e, role).await, "role_mismatch");
    }
    assert_eq!(w.users_with(&e).await, 1, "no merchant account may be provisioned");
}

#[tokio::test]
async fn an_unlinked_store_user_is_refused_at_every_token_site() {
    let Some(w) = world().await else { return };
    let (t, slug) = w.tenant().await;
    let (e, uid) = (email(), uid());
    let u = w.invite(t, &e, &["store_clerk"]).await.expect("store");
    let id = u.id.inner();
    w.set_password(id).await;
    let login = || LoginCommand { tenant_slug: slug.clone(), email: e.clone(), password: PASSWORD.into() };

    // First sign-in, then a later one through the linked identity.
    assert_refused(w.exchange(&uid, &e, "partner").await, "store_not_linked");
    assert_refused(w.exchange(&uid, &e, "partner").await, "store_not_linked");
    assert_refused(w.auth.login(login()).await, "store_not_linked");
    assert_refused(w.auth.refresh(w.refresh_token(id, t)).await, "store_not_linked");

    // Linked: every site answers. Suspended: every site refuses again.
    w.link(t, id).await;
    w.exchange(&uid, &e, "partner").await.expect("linked exchange");
    w.auth.login(login()).await.expect("linked login");
    w.auth.refresh(w.refresh_token(id, t)).await.expect("linked refresh");
    w.suspend(id).await;
    assert_refused(w.exchange(&uid, &e, "partner").await, "store_not_linked");
    assert_refused(w.auth.login(login()).await, "store_not_linked");
    assert_refused(w.auth.refresh(w.refresh_token(id, t)).await, "store_not_linked");
}

/// The fourth token site is the one-time code, which a store user never gets.
#[tokio::test]
async fn a_one_time_code_does_not_open_a_store_account() {
    let Some(w) = world().await else { return };
    let (t, slug) = w.tenant().await;
    let e = email();
    let u = w.invite(t, &e, &["store_clerk"]).await.expect("store");
    w.link(t, u.id.inner()).await;
    let cmd = OtpVerifyCommand {
        phone_number: None,
        email: Some(e.clone()),
        otp_code: "482913".into(),
        tenant_slug: Some(slug),
        role: Some("customer".into()),
    };
    assert!(w.cache.store_otp(&cmd.otp_key_id().expect("id"), "482913").await.expect("store"));
    let r = w.auth.otp_verify(cmd).await;
    assert!(r.is_err(), "{r:?}");
}

#[tokio::test]
async fn a_membership_in_another_company_does_not_count() {
    let Some(w) = world().await else { return };
    let (a, _) = w.tenant().await;
    let (b, _) = w.tenant().await;
    let e = email();
    let u = w.invite(a, &e, &["store_clerk"]).await.expect("store");
    w.link(b, u.id.inner()).await;
    assert_refused(w.exchange(&uid(), &e, "partner").await, "store_not_linked");
}

#[tokio::test]
async fn an_inactive_store_user_is_refused() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    let (e, uid) = (email(), uid());
    let u = w.invite(t, &e, &["store_clerk"]).await.expect("store");
    w.link(t, u.id.inner()).await;
    w.exchange(&uid, &e, "partner").await.expect("active");
    sqlx::query("UPDATE identity.users SET is_active = FALSE WHERE id = $1")
        .bind(u.id.inner()).execute(&w.pool).await.expect("deactivate");
    let r = w.exchange(&uid, &e, "partner").await;
    assert!(matches!(r, Err(AppError::Unauthorized(_))), "{r:?}");
    let r = w.auth.refresh(w.refresh_token(u.id.inner(), t)).await;
    assert!(matches!(r, Err(AppError::Unauthorized(_))), "{r:?}");
}

/// Self-registration can create a second account on the address later. It must
/// not take over the store's sign-in.
#[tokio::test]
async fn a_newer_account_on_the_same_email_does_not_take_over_the_store_sign_in() {
    let Some(w) = world().await else { return };
    let (a, _) = w.tenant().await;
    let (b, _) = w.tenant().await;
    let e = email();
    let u = w.invite(a, &e, &["store_clerk"]).await.expect("store");
    let carrier = w.link(a, u.id.inner()).await;
    w.exchange(&uid(), &e, "partner").await.expect("first sign-in");
    sqlx::query(
        "INSERT INTO identity.users (id, tenant_id, email, password_hash, first_name, last_name, roles, email_verified)
         VALUES ($1, $2, $3, 'x', 'F', 'L', '{driver}', TRUE)",
    )
    .bind(Uuid::new_v4()).bind(b).bind(&e).execute(&w.pool).await.expect("shadow");
    let c = w.exchange(&uid(), &e, "partner").await.expect("store sign-in");
    assert_eq!((c.tenant_id, c.pid), (a, Some(carrier)));
}

#[tokio::test]
async fn a_partner_user_signs_in_as_before() {
    let Some(w) = world().await else { return };
    let (t, _) = w.tenant().await;
    let (e, uid) = (email(), uid());
    let u = w.invite(t, &e, &["partner"]).await.expect("partner");
    let c = w.exchange(&uid, &e, "partner").await.expect("unbound partner still gets a token");
    assert_eq!(c.pid, None);
    w.link(t, u.id.inner()).await;
    w.suspend(u.id.inner()).await;
    let r = w.exchange(&uid, &e, "partner").await;
    assert!(matches!(r, Err(AppError::PartnerMembershipInactive)), "{r:?}");
}
