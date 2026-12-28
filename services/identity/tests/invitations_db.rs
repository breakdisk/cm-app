//! Invitations against a real database: who may be invited, and who can join.
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::sync::Arc;

use chrono::{Duration, Utc};
use logisticos_auth::{jwt::JwtService, rbac::default_permissions_for_role};
use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::application::commands::{
    CreateInvitationCommand, ExchangeFirebaseCommand, ExchangeFirebaseResult,
};
use logisticos_identity::application::services::{auth_service::AuthService, InvitationService};
use logisticos_identity::domain::entities::{AuthProvider, Invitation, InvitationState, INVITABLE_ROLES};
use logisticos_identity::domain::repositories::{AcceptOutcome, InvitationRepository, TenantRepository};
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use logisticos_types::TenantId;
use sqlx::PgPool;
use uuid::Uuid;

struct World {
    service: InvitationService,
    repo:    Arc<PgInvitationRepository>,
    tenants: PgTenantRepository,
    pool:    PgPool,
}

async fn world() -> Option<World> {
    let Ok(db) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set; these tests must not be skipped here.");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = PgPool::connect(&db).await.expect("connect");
    let repo = Arc::new(PgInvitationRepository::new(pool.clone()));
    let service = InvitationService::new(
        repo.clone(),
        Arc::new(PgTenantRepository::new(pool.clone())),
        Arc::new(PgAuditLogRepository::new(pool.clone())),
    );
    let tenants = PgTenantRepository::new(pool.clone());
    Some(World { service, repo, tenants, pool })
}

fn email() -> String {
    format!("i-{}@test.invalid", Uuid::new_v4().simple())
}

fn uid() -> String {
    Uuid::new_v4().simple().to_string()
}

impl World {
    async fn tenant(&self) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'Acme', $2, 'o@test.invalid')")
            .bind(id).bind(format!("t-{}", id.simple())).execute(&self.pool).await.expect("tenant");
        id
    }

    async fn invite(&self, tenant: Uuid, email: &str, role: &str) -> Result<(Invitation, String), AppError> {
        self.service.create(tenant, Uuid::new_v4(), CreateInvitationCommand {
            email: email.into(),
            role: role.into(),
            first_name: "F".into(),
            last_name: "L".into(),
            phone: Some("+63 917 000 0000".into()),
            store_name: Some("Shop".into()),
        }).await
    }

    async fn accept(&self, id: Uuid, email: &str, uid: &str) -> AcceptOutcome {
        self.service.accept(id, email, AuthProvider::Firebase, uid).await.expect("accept")
    }

    async fn expire(&self, id: Uuid) {
        sqlx::query("UPDATE identity.invitations SET expires_at = now() - interval '1 minute' WHERE id = $1")
            .bind(id).execute(&self.pool).await.expect("expire");
    }

    async fn other_account(&self, tenant: Uuid, email: &str) {
        sqlx::query(
            "INSERT INTO identity.users (id, tenant_id, email, password_hash, first_name, last_name, roles, email_verified)
             VALUES ($1, $2, $3, 'x', 'F', 'L', '{merchant}', TRUE)",
        )
        .bind(Uuid::new_v4()).bind(tenant).bind(email).execute(&self.pool).await.expect("user");
    }

    async fn by_platform(&self, id: Uuid) {
        sqlx::query("UPDATE identity.invitations SET by_platform = TRUE WHERE id = $1")
            .bind(id).execute(&self.pool).await.expect("by platform");
    }

    async fn admin(&self, tenant: Uuid, role: &str) {
        sqlx::query(
            "INSERT INTO identity.users (id, tenant_id, email, password_hash, first_name, last_name, roles, email_verified)
             VALUES ($1, $2, $3, 'x', 'F', 'L', ARRAY[$4], TRUE)",
        )
        .bind(Uuid::new_v4()).bind(tenant).bind(email()).bind(role).execute(&self.pool).await.expect("admin");
    }

    async fn users_with(&self, email: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM identity.users WHERE lower(email) = lower($1)")
            .bind(email).fetch_one(&self.pool).await.expect("count")
    }
}

fn assert_conflict<T: std::fmt::Debug>(r: Result<T, AppError>, words: &str) {
    match r {
        Err(AppError::Conflict(m)) => assert!(m.contains(words), "{m}"),
        other => panic!("expected a conflict, got {other:?}"),
    }
}

#[tokio::test]
async fn an_invitation_lasts_seven_days_on_a_lower_case_address() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    let e = email();
    let (inv, token) = w.invite(t, &e.to_uppercase(), "vendor").await.expect("invited");
    assert_eq!((inv.email.as_str(), inv.state(Utc::now())), (e.as_str(), InvitationState::Open));
    let left = inv.expires_at - Utc::now();
    assert!(left > Duration::days(6) && left <= Duration::days(7), "{left}");
    let found = w.service.preview(&token).await.expect("preview");
    assert_eq!((found.id, found.store_name.as_deref()), (inv.id, Some("Shop")));
    let listed = w.service.list(t, true).await.expect("list");
    assert_eq!(listed.iter().map(|i| i.id).collect::<Vec<_>>(), [inv.id]);
    assert!(w.service.list(t, false).await.expect("list").is_empty());
}

#[tokio::test]
async fn an_address_held_by_any_account_cannot_be_invited() {
    let Some(w) = world().await else { return };
    let (a, b) = (w.tenant().await, w.tenant().await);
    let e = email();
    w.other_account(a, &e.to_uppercase()).await;
    for t in [a, b] {
        assert_conflict(w.invite(t, &e, "finance").await, "This email address is already in use. Use a different one.");
    }
}

#[tokio::test]
async fn one_company_invites_an_address_once_until_it_expires() {
    let Some(w) = world().await else { return };
    let (a, b) = (w.tenant().await, w.tenant().await);
    let e = email();
    let (first, token) = w.invite(a, &e, "finance").await.expect("first");
    assert_conflict(w.invite(a, &e, "readonly").await, "already invited");
    w.invite(b, &e, "readonly").await.expect("another company");

    w.expire(first.id).await;
    assert_eq!(w.service.list(a, false).await.expect("list").len(), 1, "an expired one is still listed");
    let (second, _) = w.invite(a, &e, "readonly").await.expect("replaced");
    let listed = w.service.list(a, false).await.expect("list");
    assert_eq!(listed.iter().map(|i| i.id).collect::<Vec<_>>(), [second.id]);
    assert_eq!(w.service.preview(&token).await.expect("old").state, InvitationState::Cancelled);
}

#[tokio::test]
async fn another_companys_invitation_cannot_be_renewed_or_cancelled() {
    let Some(w) = world().await else { return };
    let (a, b) = (w.tenant().await, w.tenant().await);
    let (inv, token) = w.invite(a, &email(), "finance").await.expect("invited");
    assert!(matches!(w.service.renew(b, inv.id).await, Err(AppError::NotFound { .. })));
    assert!(matches!(w.service.cancel(b, inv.id).await, Err(AppError::NotFound { .. })));
    assert!(w.repo.renew(b, inv.id, "other", Utc::now()).await.expect("renew").is_none());
    assert!(!w.repo.cancel(b, inv.id).await.expect("cancel"));

    w.expire(inv.id).await;
    let (renewed, new) = w.service.renew(a, inv.id).await.expect("renew");
    assert_eq!(renewed.state(Utc::now()), InvitationState::Open);
    assert!(matches!(w.service.preview(&token).await, Err(AppError::NotFound { .. })));
    assert_eq!(w.service.preview(&new).await.expect("new").id, inv.id);
}

#[tokio::test]
async fn joining_creates_one_account_with_the_invited_company_and_role() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    let (e, who) = (email(), uid());
    let (inv, _) = w.invite(t, &e, "dispatcher").await.expect("invited");
    let AcceptOutcome::Joined(user) = w.accept(inv.id, &e.to_uppercase(), &who).await else { panic!("not joined") };
    assert_eq!((user.tenant_id.inner(), user.email.as_str(), user.roles.clone()), (t, e.as_str(), vec!["dispatcher".to_owned()]));
    assert!(user.can_login());
    assert_eq!(user.phone_number.as_deref(), Some("+639170000000"));

    // The same sign-in again is answered the same way; another one is not.
    let AcceptOutcome::Joined(again) = w.accept(inv.id, &e, &who).await else { panic!("replay") };
    assert_eq!(again.id, user.id);
    assert!(matches!(w.accept(inv.id, &e, &uid()).await, AcceptOutcome::Gone));
    assert_eq!(w.users_with(&e).await, 1);
    assert!(w.service.list(t, false).await.expect("list").is_empty());

    let audit: Vec<(String, String)> = sqlx::query_as(
        "SELECT action, resource FROM identity.tenant_audit_log WHERE tenant_id = $1",
    )
    .bind(t).fetch_all(&w.pool).await.expect("audit");
    assert_eq!(audit, [("invitation.accepted".to_owned(), format!("dispatcher {}", inv.id))]);
}

#[tokio::test]
async fn a_phone_number_already_used_in_the_company_is_left_off() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    for expected in [Some("+639170000000"), None] {
        let e = email();
        let (inv, _) = w.invite(t, &e, "readonly").await.expect("invited");
        let AcceptOutcome::Joined(user) = w.accept(inv.id, &e, &uid()).await else { panic!("not joined") };
        assert_eq!(user.phone_number.as_deref(), expected);
    }
}

#[tokio::test]
async fn two_joins_at_once_give_one_account() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    for _ in 0..5 {
        let (e, who) = (email(), uid());
        let (inv, _) = w.invite(t, &e, "readonly").await.expect("invited");
        let (x, y) = tokio::join!(w.accept(inv.id, &e, &who), w.accept(inv.id, &e, &who));
        let (AcceptOutcome::Joined(x), AcceptOutcome::Joined(y)) = (x, y) else { panic!("both clicks must join") };
        assert_eq!(x.id, y.id);
        assert_eq!(w.users_with(&e).await, 1);

        let e = email();
        let (inv, _) = w.invite(t, &e, "readonly").await.expect("invited");
        let (x, y) = (uid(), uid());
        let (x, y) = tokio::join!(w.accept(inv.id, &e, &x), w.accept(inv.id, &e, &y));
        assert!(matches!(x, AcceptOutcome::Joined(_)) != matches!(y, AcceptOutcome::Joined(_)), "{x:?} / {y:?}");
        assert_eq!(w.users_with(&e).await, 1);
    }
}

#[tokio::test]
async fn after_joining_one_company_the_other_invitation_is_refused() {
    let Some(w) = world().await else { return };
    let (a, b) = (w.tenant().await, w.tenant().await);
    let (e, who) = (email(), uid());
    let (one, _) = w.invite(a, &e, "finance").await.expect("a");
    let (two, _) = w.invite(b, &e, "vendor").await.expect("b");
    assert!(matches!(w.accept(one.id, &e, &who).await, AcceptOutcome::Joined(_)));
    assert!(matches!(w.accept(two.id, &e, &who).await, AcceptOutcome::EmailTaken));
    assert_eq!(w.users_with(&e).await, 1);
}

#[tokio::test]
async fn an_invitation_that_is_not_open_for_this_address_is_gone() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    let e = email();
    let (inv, _) = w.invite(t, &e, "finance").await.expect("invited");
    assert!(matches!(w.accept(inv.id, &email(), &uid()).await, AcceptOutcome::Gone), "another address");
    assert!(matches!(w.accept(Uuid::new_v4(), &e, &uid()).await, AcceptOutcome::Gone), "unknown");
    w.expire(inv.id).await;
    assert!(matches!(w.accept(inv.id, &e, &uid()).await, AcceptOutcome::Gone), "expired");

    let (inv, _) = w.invite(t, &e, "finance").await.expect("again");
    w.service.cancel(t, inv.id).await.expect("cancel");
    assert!(matches!(w.accept(inv.id, &e, &uid()).await, AcceptOutcome::Gone), "cancelled");

    let (inv, _) = w.invite(t, &e, "finance").await.expect("again");
    sqlx::query("UPDATE identity.tenants SET is_active = FALSE WHERE id = $1")
        .bind(t).execute(&w.pool).await.expect("suspend");
    assert!(matches!(w.accept(inv.id, &e, &uid()).await, AcceptOutcome::Gone), "suspended company");

    sqlx::query("UPDATE identity.tenants SET is_active = TRUE, status = 'suspended' WHERE id = $1")
        .bind(t).execute(&w.pool).await.expect("suspend by status");
    assert!(matches!(w.accept(inv.id, &e, &uid()).await, AcceptOutcome::Gone), "suspended by status");
    assert_eq!(w.users_with(&e).await, 0);
}

#[tokio::test]
async fn an_address_taken_in_the_meantime_cannot_join() {
    let Some(w) = world().await else { return };
    let (a, b) = (w.tenant().await, w.tenant().await);
    let e = email();
    let (inv, _) = w.invite(a, &e, "finance").await.expect("invited");
    w.other_account(b, &e).await;
    assert!(matches!(w.accept(inv.id, &e, &uid()).await, AcceptOutcome::EmailTaken));
    assert_eq!(w.users_with(&e).await, 1);
}

#[tokio::test]
async fn open_invitations_by_address_leave_out_the_expired() {
    let Some(w) = world().await else { return };
    let (a, b) = (w.tenant().await, w.tenant().await);
    let e = email();
    let (old, _) = w.invite(a, &e, "finance").await.expect("a");
    w.invite(b, &e, "vendor").await.expect("b");
    w.expire(old.id).await;
    let open = w.service.for_email(&e.to_uppercase()).await.expect("open");
    assert_eq!(open.iter().map(|o| o.role.as_str()).collect::<Vec<_>>(), ["vendor"]);
}

#[tokio::test]
async fn vendor_sign_up_is_off_until_switched_on() {
    let Some(w) = world().await else { return };
    let t = TenantId::from_uuid(w.tenant().await);
    assert!(!w.tenants.vendor_signup_enabled(&t).await.expect("read"));
    w.tenants.set_vendor_signup_enabled(&t, true).await.expect("write");
    assert!(w.tenants.vendor_signup_enabled(&t).await.expect("read"));
    // Saving the company leaves the switch alone.
    let tenant = w.tenants.find_by_id(&t).await.expect("find").expect("tenant");
    w.tenants.save(&tenant).await.expect("save");
    assert!(w.tenants.vendor_signup_enabled(&t).await.expect("read"));
}

// ── Invitations the platform sent ────────────────────────────────────────────

#[tokio::test]
async fn a_platform_invitation_ends_when_the_company_has_an_admin() {
    let Some(w) = world().await else { return };
    for role in ["admin", "tenant_admin"] {
        let t = w.tenant().await;
        let e = email();
        let (inv, token) = w.invite(t, &e, "tenant_admin").await.expect("invited");
        w.by_platform(inv.id).await;
        assert_eq!(w.service.preview(&token).await.expect("preview").state, InvitationState::Open);
        w.admin(t, role).await;
        assert_eq!(w.service.preview(&token).await.expect("preview").state, InvitationState::Cancelled, "{role}");
        assert!(w.service.for_email(&e).await.expect("open").is_empty(), "{role}");
        assert!(matches!(w.accept(inv.id, &e, &uid()).await, AcceptOutcome::Gone), "{role}");
        assert_eq!(w.users_with(&e).await, 0, "{role}");
    }
}

#[tokio::test]
async fn an_admin_who_is_switched_off_does_not_count() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    let e = email();
    let (inv, _) = w.invite(t, &e, "tenant_admin").await.expect("invited");
    w.by_platform(inv.id).await;
    w.admin(t, "tenant_admin").await;
    sqlx::query("UPDATE identity.users SET is_active = FALSE WHERE tenant_id = $1")
        .bind(t).execute(&w.pool).await.expect("off");
    let AcceptOutcome::Joined(user) = w.accept(inv.id, &e, &uid()).await else { panic!("not joined") };
    assert_eq!(user.roles, ["tenant_admin"]);
}

#[tokio::test]
async fn a_platform_invitation_ends_when_its_address_joins_the_platform() {
    let Some(w) = world().await else { return };
    for active in [true, false] {
        let t = w.tenant().await;
        let e = email();
        let (inv, _) = w.invite(t, &e, "tenant_admin").await.expect("invited");
        w.by_platform(inv.id).await;
        sqlx::query("INSERT INTO identity.platform_staff (email, level, active) VALUES ($1, 'reviewer', $2)")
            .bind(&e).bind(active).execute(&w.pool).await.expect("staff");
        let outcome = w.accept(inv.id, &e, &uid()).await;
        if active {
            assert!(matches!(outcome, AcceptOutcome::Gone), "{outcome:?}");
        } else {
            assert!(matches!(outcome, AcceptOutcome::Joined(_)), "{outcome:?}");
        }
    }
}

#[tokio::test]
async fn an_ordinary_invitation_is_not_affected() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    w.admin(t, "tenant_admin").await;
    let e = email();
    let (inv, _) = w.invite(t, &e, "tenant_admin").await.expect("invited");
    assert!(matches!(w.accept(inv.id, &e, &uid()).await, AcceptOutcome::Joined(_)));
}

#[tokio::test]
async fn two_platform_invitations_accepted_at_once_give_one_admin() {
    let Some(w) = world().await else { return };
    for _ in 0..10 {
        let t = w.tenant().await;
        let (a, b) = (email(), email());
        let (one, _) = w.invite(t, &a, "tenant_admin").await.expect("a");
        let (two, _) = w.invite(t, &b, "tenant_admin").await.expect("b");
        w.by_platform(one.id).await;
        w.by_platform(two.id).await;
        let (x, y) = (uid(), uid());
        let (x, y) = tokio::join!(w.accept(one.id, &a, &x), w.accept(two.id, &b, &y));
        assert!(matches!(x, AcceptOutcome::Joined(_)) != matches!(y, AcceptOutcome::Joined(_)), "{x:?} / {y:?}");
        assert_eq!(w.users_with(&a).await + w.users_with(&b).await, 1);
    }
}

#[tokio::test]
async fn the_company_does_not_see_or_change_a_platform_invitation() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    let (inv, token) = w.invite(t, &email(), "tenant_admin").await.expect("invited");
    w.by_platform(inv.id).await;
    assert!(w.service.list(t, false).await.expect("list").is_empty());
    assert!(matches!(w.service.find(t, inv.id).await, Err(AppError::NotFound { .. })));
    assert!(matches!(w.service.renew(t, inv.id).await, Err(AppError::NotFound { .. })));
    assert!(matches!(w.service.cancel(t, inv.id).await, Err(AppError::NotFound { .. })));
    assert_eq!(w.service.preview(&token).await.expect("untouched").state, InvitationState::Open);
}

#[tokio::test]
async fn the_company_can_invite_an_address_the_platform_had_invited() {
    let Some(w) = world().await else { return };
    let t = w.tenant().await;
    let e = email();
    let (theirs, _) = w.invite(t, &e, "tenant_admin").await.expect("invited");
    w.by_platform(theirs.id).await;
    w.admin(t, "tenant_admin").await;
    let (own, _) = w.invite(t, &e, "finance").await.expect("own");
    let theirs = w.repo.find_by_id(theirs.id).await.expect("read").expect("kept");
    assert!(theirs.by_platform && theirs.cancelled_at.is_some());
    let listed = w.service.list(t, false).await.expect("list");
    assert_eq!(listed.iter().map(|i| i.id).collect::<Vec<_>>(), [own.id]);
}

// ── Signing in ───────────────────────────────────────────────────────────────

fn auth(pool: &PgPool) -> (AuthService, Arc<JwtService>) {
    let jwt = Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400));
    let tenants = Arc::new(PgTenantRepository::new(pool.clone()));
    let auth = AuthService::new(
        tenants.clone(),
        Arc::new(PgUserRepository::new(pool.clone())),
        Arc::new(PgAuthIdentityRepository::new(pool.clone())),
        Arc::new(PgPricingFeatureRepository::new(pool.clone())),
        Arc::new(PgPartnerMembershipRepository::new(pool.clone())),
        jwt.clone(),
        Arc::new(PgPasswordResetTokenRepository::new(pool.clone())),
        Arc::new(PgEmailVerificationTokenRepository::new(pool.clone())),
        // Connects on first use, and these sign-ins never use it.
        Arc::new(RedisCache::new("redis://127.0.0.1:9999").expect("redis url")),
        Arc::new(LogEmailAdapter),
        "http://localhost".into(),
        // No broker: a publish fails, which a sign-in survives.
        Arc::new(KafkaProducer::new("localhost:1").expect("producer")),
        Arc::new(InvitationService::new(
            Arc::new(PgInvitationRepository::new(pool.clone())),
            tenants,
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
    );
    (auth, jwt)
}

fn sign_in(uid: &str, email: &str, role: &str) -> ExchangeFirebaseCommand {
    ExchangeFirebaseCommand {
        firebase_uid: uid.into(),
        email: email.into(),
        email_verified: true,
        role: role.into(),
        display_name: None,
        partner_slug: None,
        partner_sig: None,
        accept_invitation_id: None,
        vendor_company: None,
    }
}

fn refused(r: Result<ExchangeFirebaseResult, AppError>, reason: &str) {
    match r {
        Err(AppError::Forbidden { resource }) => assert_eq!(resource, reason),
        other => panic!("expected Forbidden {reason}, got {:?}", other.map(|r| r.user.roles)),
    }
}

impl World {
    async fn open_to_vendors(&self, tenant: Uuid) -> String {
        self.tenants.set_vendor_signup_enabled(&TenantId::from_uuid(tenant), true).await.expect("open");
        sqlx::query_scalar("SELECT slug FROM identity.tenants WHERE id = $1")
            .bind(tenant).fetch_one(&self.pool).await.expect("slug")
    }

    async fn vendors(&self, tenant: Uuid, count: i32, age: &str) {
        sqlx::query(
            "INSERT INTO identity.users
                 (id, tenant_id, email, password_hash, first_name, last_name, roles, created_at)
             SELECT gen_random_uuid(), $1, 'v-' || gen_random_uuid() || '@test.invalid', 'x', 'F', 'L',
                    '{vendor}', now() - $3::interval
             FROM generate_series(1, $2)",
        )
        .bind(tenant).bind(count).bind(age).execute(&self.pool).await.expect("vendors");
    }
}

fn apply(uid: &str, email: &str, slug: &str) -> ExchangeFirebaseCommand {
    ExchangeFirebaseCommand { vendor_company: Some(slug.into()), ..sign_in(uid, email, "merchant") }
}

#[tokio::test]
async fn each_invited_role_joins_with_exactly_its_own_permissions() {
    let Some(w) = world().await else { return };
    let (auth, jwt) = auth(&w.pool);
    let t = w.tenant().await;
    for role in INVITABLE_ROLES {
        let (e, who) = (email(), uid());
        let (inv, _) = w.invite(t, &e, role).await.expect("invited");
        let portal = if *role == "vendor" { "merchant" } else { "admin" };
        let join = || ExchangeFirebaseCommand { accept_invitation_id: Some(inv.id), ..sign_in(&who, &e, portal) };
        let r = auth.exchange_firebase(join()).await.expect(role);
        let claims = jwt.validate_access_token(&r.access_token).expect("claims").claims;
        assert_eq!((claims.tenant_id, claims.roles.clone()), (t, vec![(*role).to_owned()]));
        let mut got = claims.permissions.clone();
        got.sort();
        let mut own: Vec<String> = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
        own.sort();
        assert_eq!(got, own, "{role}");
        let signed_in: bool = sqlx::query_scalar("SELECT last_login_at IS NOT NULL FROM identity.users WHERE email = $1")
            .bind(&e).fetch_one(&w.pool).await.expect("user");
        assert!(signed_in, "{role}");

        // Linked now: the same request signs in as before, and switching off ends that.
        auth.exchange_firebase(join()).await.expect("again");
        sqlx::query("UPDATE identity.users SET is_active = FALSE WHERE email = $1")
            .bind(&e).execute(&w.pool).await.expect("off");
        assert!(matches!(auth.exchange_firebase(join()).await, Err(AppError::Unauthorized(_))), "{role}");
    }
}

#[tokio::test]
async fn an_invited_address_signing_in_is_asked_to_join_and_nothing_is_created() {
    let Some(w) = world().await else { return };
    let (auth, _) = auth(&w.pool);
    let t = w.tenant().await;
    let e = email();
    let (inv, _) = w.invite(t, &e, "finance").await.expect("invited");
    for role in ["merchant", "admin", "partner"] {
        refused(auth.exchange_firebase(sign_in(&uid(), &e.to_uppercase(), role)).await, "invitation_pending");
    }
    let companies: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM identity.tenants WHERE lower(owner_email) = $1")
        .bind(&e).fetch_one(&w.pool).await.expect("count");
    assert_eq!((companies, w.users_with(&e).await), (0, 0));

    let wrong = ExchangeFirebaseCommand { accept_invitation_id: Some(inv.id), ..sign_in(&uid(), &email(), "admin") };
    refused(auth.exchange_firebase(wrong).await, "invitation_gone");
}

#[tokio::test]
async fn a_company_takes_vendors_only_while_it_is_open() {
    let Some(w) = world().await else { return };
    let (auth, jwt) = auth(&w.pool);
    let t = w.tenant().await;
    let slug: String = sqlx::query_scalar("SELECT slug FROM identity.tenants WHERE id = $1")
        .bind(t).fetch_one(&w.pool).await.expect("slug");
    let (e, who) = (email(), uid());
    refused(auth.exchange_firebase(apply(&who, &e, &slug)).await, "signup_closed");
    w.open_to_vendors(t).await;
    for (off, on) in [("is_active = FALSE", "is_active = TRUE"), ("status = 'draft'", "status = 'active'")] {
        sqlx::query(&format!("UPDATE identity.tenants SET {off} WHERE id = $1"))
            .bind(t).execute(&w.pool).await.expect("off");
        refused(auth.exchange_firebase(apply(&who, &e, &slug)).await, "signup_closed");
        sqlx::query(&format!("UPDATE identity.tenants SET {on} WHERE id = $1"))
            .bind(t).execute(&w.pool).await.expect("on");
    }
    assert_eq!(w.users_with(&e).await, 0);

    let r = auth.exchange_firebase(apply(&who, &e, &slug)).await.expect("vendor");
    let claims = jwt.validate_access_token(&r.access_token).expect("claims").claims;
    assert_eq!((claims.tenant_id, claims.roles), (t, vec!["vendor".to_owned()]));
    refused(auth.exchange_firebase(sign_in(&who, &e, "admin")).await, "role_mismatch");
    refused(auth.exchange_firebase(apply(&uid(), &e, &slug)).await, "email_in_use");
}

#[tokio::test]
async fn the_twenty_first_vendor_in_an_hour_is_refused_even_two_at_once() {
    let Some(w) = world().await else { return };
    let (auth, _) = auth(&w.pool);
    for _ in 0..3 {
        let t = w.tenant().await;
        let slug = w.open_to_vendors(t).await;
        w.vendors(t, 5, "2 hours").await;
        w.vendors(t, 19, "1 minute").await;
        let (a, b) = (apply(&uid(), &email(), &slug), apply(&uid(), &email(), &slug));
        let (x, y) = tokio::join!(auth.exchange_firebase(a), auth.exchange_firebase(b));
        assert!(x.is_ok() != y.is_ok(), "exactly one takes the last place");
        refused(if x.is_ok() { y } else { x }, "signup_busy");
        refused(auth.exchange_firebase(apply(&uid(), &email(), &slug)).await, "signup_busy");
    }
}

#[tokio::test]
async fn two_applications_from_one_sign_in_at_once_give_one_vendor() {
    let Some(w) = world().await else { return };
    let (auth, _) = auth(&w.pool);
    let t = w.tenant().await;
    let slug = w.open_to_vendors(t).await;
    for _ in 0..5 {
        let (e, who) = (email(), uid());
        let (x, y) = tokio::join!(
            auth.exchange_firebase(apply(&who, &e, &slug)),
            auth.exchange_firebase(apply(&who, &e, &slug)),
        );
        assert_eq!(x.expect("one click").user.id, y.expect("the other").user.id);
        assert_eq!(w.users_with(&e).await, 1);
    }
}
