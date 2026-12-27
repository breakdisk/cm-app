//! The platform giving a company its first admin, against a real database.
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::default_permissions_for_role};
use logisticos_errors::AppError;
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::api::http::{router, AppState};
use logisticos_identity::application::commands::CreateInvitationCommand;
use logisticos_identity::application::services::{
    ApiKeyService, AuthService, InvitationService, PlatformAuthService, PlatformService, ProfileService,
    TenantService,
};
use logisticos_identity::domain::entities::{AuthProvider, CompanyState, InvitationState};
use logisticos_identity::domain::repositories::AcceptOutcome;
use logisticos_identity::infrastructure::{
    cache::{company_blocks::CompanyBlocks, RedisCache},
    db::*,
    external::email::LogEmailAdapter,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use CompanyState::{Active, Closed, Draft, Rejected, Restricted, UnderReview};

const STATES: [CompanyState; 6] = [Draft, UnderReview, Rejected, Active, Restricted, Closed];
const REASON: &str = "Asked for by phone";

struct World {
    pool:  PgPool,
    jwt:   Arc<JwtService>,
    state: Arc<AppState>,
    app:   Router,
}

/// A person of the platform, with a session.
struct Staff {
    id:    Uuid,
    email: String,
    token: String,
}

async fn world() -> Option<World> {
    let Ok(db) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set; these tests must not be skipped here.");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = PgPool::connect(&db).await.expect("connect");
    let jwt = Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400));
    let state = app(&pool, jwt.clone());
    let app = router(state.clone());
    Some(World { pool, jwt, state, app })
}

/// The service as it is served. Nothing here reaches Redis or Kafka, so neither
/// has to be running.
fn app(pool: &PgPool, jwt: Arc<JwtService>) -> Arc<AppState> {
    const NO_REDIS: &str = "redis://127.0.0.1:9999";
    let cache = Arc::new(RedisCache::new(NO_REDIS).expect("redis url"));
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
    ));
    let blocks = CompanyBlocks::new(Arc::new(PlatformRepo::new(pool.clone())), NO_REDIS).expect("redis url");
    Arc::new(AppState {
        auth_service,
        tenant_service: Arc::new(TenantService::new(
            tenants,
            users.clone(),
            kafka.clone(),
            Arc::new(PgDriverInviteTokenRepository::new(pool.clone())),
        )),
        profile_service: Arc::new(ProfileService::new(users, cache, kafka.clone())),
        api_key_service: Arc::new(ApiKeyService::new(Arc::new(PgApiKeyRepository::new(pool.clone())))),
        invitation_service: invitations,
        platform_auth,
        platform_service: Arc::new(PlatformService::new(
            Arc::new(PlatformRepo::new(pool.clone())),
            kafka,
            Arc::new(blocks),
        )),
        jwt,
        reset_token_repo: reset_tokens,
        email_verification_token_repo: verification_tokens,
        push_token_repo: Arc::new(PgPushTokenRepository::new(pool.clone())),
        audit_log,
        address_repo: Arc::new(PgPickupAddressRepository::new(pool.clone())),
        branding_repo: Arc::new(PgBrandingRepository::new(pool.clone())),
        pricing_feature_repo: pricing,
        partner_membership_repo: members,
    })
}

fn address() -> String {
    format!("a-{}@example.test", Uuid::new_v4().simple())
}

fn page(company: Uuid) -> String {
    format!("/v1/platform/companies/{company}")
}

fn link(company: Uuid) -> String {
    format!("{}/admin-invitation", page(company))
}

fn renewal(company: Uuid) -> String {
    format!("{}/renew", link(company))
}

fn invite_body(email: &str) -> Value {
    json!({ "email": email, "first_name": "New", "last_name": "Admin", "reason": REASON })
}

/// What an invitation or a new link answers with.
struct Sent {
    id:      Uuid,
    email:   String,
    token:   String,
    expires: DateTime<Utc>,
}

fn sent(answer: (StatusCode, Value)) -> Sent {
    let (status, body) = answer;
    assert_eq!(status, StatusCode::OK, "{body}");
    let invitation = &body["data"]["invitation"];
    let text = |v: &Value| v.as_str().expect("text").to_owned();
    assert_eq!(invitation["role"], "tenant_admin");
    Sent {
        id:      text(&invitation["id"]).parse().expect("id"),
        email:   text(&invitation["email"]),
        token:   text(&body["data"]["token"]),
        expires: text(&invitation["expires_at"]).parse().expect("time"),
    }
}

fn assert_refused(answer: (StatusCode, Value), code: &str) {
    let (status, body) = answer;
    assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::CONFLICT, Some(code)), "{body}");
}

fn assert_seven_days(expires: DateTime<Utc>) {
    let left = expires - Utc::now();
    assert!(left > chrono::Duration::days(6) && left <= chrono::Duration::days(7), "{left}");
}

impl World {
    async fn call(&self, method: Method, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
            .expect("request");
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = response.into_body().collect().await.expect("body").to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn invite(&self, by: &Staff, company: Uuid, email: &str) -> (StatusCode, Value) {
        self.call(Method::POST, &link(company), &by.token, Some(invite_body(email))).await
    }

    async fn renew(&self, by: &Staff, company: Uuid) -> (StatusCode, Value) {
        self.call(Method::POST, &renewal(company), &by.token, None).await
    }

    async fn cancel(&self, by: &Staff, company: Uuid) -> (StatusCode, Value) {
        self.call(Method::DELETE, &link(company), &by.token, None).await
    }

    /// The company page.
    async fn page(&self, by: &Staff, company: Uuid) -> Value {
        let (status, body) = self.call(Method::GET, &page(company), &by.token, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["data"].clone()
    }

    async fn admins(&self, company: Uuid) -> i64 {
        self.state.platform_service.company(company).await.expect("company").0.summary.admin_count
    }

    async fn staff(&self, level: &str) -> Staff {
        let (id, email) = (Uuid::new_v4(), address());
        sqlx::query("INSERT INTO identity.platform_staff (id, email, level) VALUES ($1, $2, $3)")
            .bind(id).bind(&email).bind(level).execute(&self.pool).await.expect("staff");
        let claims = Claims::for_platform(id, email.clone(), level, 3600);
        let token = self.jwt.issue_access_token(claims).expect("token");
        Staff { id, email, token }
    }

    async fn owner(&self) -> Staff {
        self.staff("owner").await
    }

    fn company_admin_token(&self, company: Uuid) -> String {
        let permissions = default_permissions_for_role("admin").iter().map(|p| p.to_string()).collect();
        let claims = Claims::new(
            Uuid::new_v4(), company, "acme".into(), "starter".into(), "admin@example.test".into(),
            vec!["admin".into()], permissions, 3600,
        );
        self.jwt.issue_access_token(claims).expect("token")
    }

    async fn company(&self, state: CompanyState) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'Acme', $2, 'o@example.test')")
            .bind(id).bind(format!("t-{}", id.simple()))
            .execute(&self.pool).await.expect("tenant");
        self.set_state(id, state).await;
        id
    }

    async fn set_state(&self, id: Uuid, state: CompanyState) {
        let set = match state {
            Draft       => "status = 'draft'",
            UnderReview => "status = 'draft', review = 'waiting', submitted_at = now()",
            Rejected    => "status = 'draft', review = 'rejected'",
            Active      => "status = 'active'",
            Restricted  => "restricted_at = now()",
            Closed      => "is_active = FALSE",
        };
        sqlx::query(&format!("UPDATE identity.tenants SET {set} WHERE id = $1"))
            .bind(id).execute(&self.pool).await.expect("state");
    }

    /// Answers the person's address.
    async fn user(&self, company: Uuid, role: &str) -> String {
        let email = address();
        sqlx::query(
            "INSERT INTO identity.users
                 (id, tenant_id, email, password_hash, first_name, last_name, roles, email_verified)
             VALUES ($1, $2, $3, 'x', 'F', 'L', ARRAY[$4], TRUE)",
        )
        .bind(Uuid::new_v4()).bind(company).bind(&email).bind(role)
        .execute(&self.pool).await.expect("user");
        email
    }

    /// The company's own invitation, not the platform's. Answers the id and the
    /// link's token.
    async fn company_invites(&self, company: Uuid, email: &str, role: &str) -> (Uuid, String) {
        let cmd = CreateInvitationCommand {
            email: email.into(),
            role: role.into(),
            first_name: "F".into(),
            last_name: "L".into(),
            phone: None,
            store_name: None,
        };
        let (invitation, token) =
            self.state.invitation_service.create(company, Uuid::new_v4(), cmd).await.expect("invited");
        (invitation.id, token)
    }

    /// The company's invitations as stored, and the rows in the two logs.
    async fn stored(&self, company: Uuid) -> (Value, i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT jsonb_agg(to_jsonb(i) ORDER BY i.id)
                       FROM identity.invitations i WHERE i.tenant_id = $1),
                    (SELECT COUNT(*) FROM identity.platform_log WHERE tenant_id = $1),
                    (SELECT COUNT(*) FROM identity.tenant_audit_log WHERE tenant_id = $1)",
        )
        .bind(company).fetch_one(&self.pool).await.expect("stored")
    }

    async fn accept(&self, id: Uuid, email: &str) -> Result<AcceptOutcome, AppError> {
        let uid = Uuid::new_v4().to_string();
        self.state.invitation_service.accept(id, email, AuthProvider::Firebase, &uid).await
    }

    async fn link_state(&self, token: &str) -> InvitationState {
        self.state.invitation_service.preview(token).await.expect("preview").state
    }

    async fn expire(&self, id: Uuid) {
        sqlx::query("UPDATE identity.invitations SET expires_at = now() - interval '1 minute' WHERE id = $1")
            .bind(id).execute(&self.pool).await.expect("expire");
    }

    /// Invitations and platform history rows of one company.
    async fn written(&self, company: Uuid) -> (i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM identity.invitations WHERE tenant_id = $1),
                    (SELECT COUNT(*) FROM identity.platform_log WHERE tenant_id = $1)",
        )
        .bind(company).fetch_one(&self.pool).await.expect("counts")
    }
}

#[tokio::test]
async fn a_company_without_an_admin_gets_one() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Restricted).await;
    for role in ["driver", "partner", "merchant_owner"] {
        w.user(id, role).await;
    }
    let gone = w.user(id, "tenant_admin").await;
    sqlx::query("UPDATE identity.users SET is_active = FALSE WHERE email = $1")
        .bind(&gone).execute(&w.pool).await.expect("off");
    assert_eq!(w.admins(id).await, 0);
    assert_eq!(w.page(&owner, id).await["admin_invitation"], Value::Null);

    for body in [
        invite_body("né@example.test"),
        json!({ "email": address(), "reason": "  ab  " }),
    ] {
        let (status, body) = w.call(Method::POST, &link(id), &owner.token, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }

    let tag = Uuid::new_v4().simple().to_string();
    let typed = format!("  New.Admin.{tag}@Example.Test ");
    let email = format!("new.admin.{tag}@example.test");
    let invited = sent(w.invite(&owner, id, &typed).await);
    assert_eq!(invited.email, email);
    assert_seven_days(invited.expires);
    let shown = w.page(&owner, id).await;
    assert_eq!(shown["admin_count"], 0);
    assert_eq!(shown["admin_invitation"]["id"], invited.id.to_string());
    assert_eq!(shown["admin_invitation"]["state"], "open");
    assert!(!shown.to_string().contains(&invited.token));

    let outcome = w.accept(invited.id, &email).await.expect("accept");
    let AcceptOutcome::Joined(user) = outcome else { panic!("not joined: {outcome:?}") };
    assert_eq!((user.tenant_id.inner(), user.roles.clone()), (id, vec!["tenant_admin".to_owned()]));
    assert_eq!(w.admins(id).await, 1);
    let shown = w.page(&owner, id).await;
    assert_eq!((&shown["admin_count"], &shown["admin_invitation"]), (&json!(1), &Value::Null));
}

#[tokio::test]
async fn only_without_an_admin_and_only_while_open() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    for state in STATES {
        let id = w.company(state).await;
        let answer = w.invite(&owner, id, &address()).await;
        if matches!(state, Active | Restricted) {
            sent(answer);
            assert_eq!(w.written(id).await, (1, 1), "{state:?}");
        } else {
            let message = format!("This cannot be done while the company is {}.", state.as_str());
            assert_eq!(answer.1["error"]["message"], message);
            assert_refused(answer, "WRONG_STATE");
            assert_eq!(w.written(id).await, (0, 0), "{state:?}");
        }
    }
    for role in ["admin", "tenant_admin"] {
        let id = w.company(Active).await;
        w.user(id, role).await;
        assert_eq!(w.admins(id).await, 1, "{role}");
        assert_refused(w.invite(&owner, id, &address()).await, "HAS_ADMIN");
        assert_eq!(w.written(id).await, (0, 0), "{role}");
    }
    let missing = Uuid::new_v4();
    for answer in [
        w.invite(&owner, missing, &address()).await,
        w.renew(&owner, missing).await,
        w.cancel(&owner, missing).await,
    ] {
        assert_eq!(answer.0, StatusCode::NOT_FOUND, "{}", answer.1);
    }
}

#[tokio::test]
async fn platform_staff_cannot_be_invited() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;
    assert_refused(w.invite(&owner, id, &owner.email.to_uppercase()).await, "PLATFORM_STAFF");
    assert_eq!(w.written(id).await, (0, 0));
}

#[tokio::test]
async fn an_address_with_a_login_elsewhere_is_refused() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let (id, other) = (w.company(Active).await, w.company(Active).await);
    let email = w.user(other, "merchant").await;
    assert_refused(w.invite(&owner, id, &email).await, "EMAIL_TAKEN");
    assert_eq!(w.written(id).await, (0, 0));
}

#[tokio::test]
async fn two_owners_at_once_give_one_invitation() {
    let Some(w) = world().await else { return };
    let (a, b) = (w.owner().await, w.owner().await);
    for _ in 0..10 {
        let id = w.company(Active).await;
        let (x, y) = (address(), address());
        let (x, y) = tokio::join!(w.invite(&a, id, &x), w.invite(&b, id, &y));
        let (done, refused) = if x.0 == StatusCode::OK { (x, y) } else { (y, x) };
        sent(done);
        assert_refused(refused, "ALREADY_INVITED");
        assert_eq!(w.written(id).await, (1, 1));
    }
}

#[tokio::test]
async fn inviting_and_joining_at_once_never_block_each_other() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    for round in 0..20 {
        let id = w.company(Active).await;
        let email = address();
        let first = sent(w.invite(&owner, id, &email).await);
        // With an expired one, inviting cancels the row that joining locks.
        if round % 2 == 0 {
            w.expire(first.id).await;
        }
        let other = address();
        let both = async { tokio::join!(w.accept(first.id, &email), w.invite(&owner, id, &other)) };
        let (joined, invited) = tokio::time::timeout(Duration::from_secs(20), both)
            .await
            .expect("nothing waits for ever");
        let joined = joined.expect("no database error");
        assert!(
            matches!(joined, AcceptOutcome::Joined(_) | AcceptOutcome::Gone),
            "{round}: {joined:?}"
        );
        if invited.0 != StatusCode::OK {
            let code = invited.1["error"]["code"].as_str();
            assert!(
                matches!(code, Some("HAS_ADMIN" | "ALREADY_INVITED")),
                "{round}: {} {}", invited.0, invited.1
            );
        }
        assert!(w.admins(id).await <= 1, "{round}");
    }
}

#[tokio::test]
async fn an_expired_one_does_not_stand_in_the_way() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;
    let old = sent(w.invite(&owner, id, &address()).await);
    w.expire(old.id).await;
    assert_eq!(w.page(&owner, id).await["admin_invitation"]["state"], "expired");
    let new = sent(w.invite(&owner, id, &address()).await);
    assert_eq!(w.link_state(&old.token).await, InvitationState::Cancelled);
    assert_eq!(w.page(&owner, id).await["admin_invitation"]["id"], new.id.to_string());

    // The company's own invitation of the address, in another role.
    let id = w.company(Active).await;
    let email = address();
    let (finance, _) = w.company_invites(id, &email, "finance").await;
    assert_refused(w.invite(&owner, id, &email).await, "ALREADY_INVITED");
    assert_eq!(w.written(id).await, (1, 0));
    w.expire(finance).await;
    sent(w.invite(&owner, id, &email).await);
}

#[tokio::test]
async fn a_new_link_replaces_the_lost_one() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;
    assert_eq!(w.renew(&owner, id).await.0, StatusCode::NOT_FOUND);
    let old = sent(w.invite(&owner, id, &address()).await);
    w.expire(old.id).await;

    let new = sent(w.renew(&owner, id).await);
    assert_eq!((new.id, &new.email), (old.id, &old.email));
    assert_seven_days(new.expires);
    let lost = w.state.invitation_service.preview(&old.token).await;
    assert!(matches!(lost, Err(AppError::NotFound { .. })), "{lost:?}");
    assert_eq!(w.link_state(&new.token).await, InvitationState::Open);

    // One the company had sent becomes the platform's.
    let other = w.company(Restricted).await;
    let (own, _) = w.company_invites(other, &address(), "tenant_admin").await;
    assert_eq!(sent(w.renew(&owner, other).await).id, own);
    let (by_platform, invited_by): (bool, Uuid) =
        sqlx::query_as("SELECT by_platform, invited_by FROM identity.invitations WHERE id = $1")
            .bind(own).fetch_one(&w.pool).await.expect("row");
    assert_eq!((by_platform, invited_by), (true, owner.id));

    w.user(id, "admin").await;
    assert_refused(w.renew(&owner, id).await, "HAS_ADMIN");
    assert_eq!(w.page(&owner, id).await["admin_invitation"], Value::Null);
    // Cancelling only takes something away, so it stays possible.
    assert_eq!(w.cancel(&owner, id).await.0, StatusCode::OK);
}

#[tokio::test]
async fn cancelling_ends_the_link() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;
    let invited = sent(w.invite(&owner, id, &address()).await);
    w.set_state(id, Closed).await;
    assert_refused(w.renew(&owner, id).await, "WRONG_STATE");

    let (status, body) = w.cancel(&owner, id).await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "data": null })));
    assert_eq!(w.link_state(&invited.token).await, InvitationState::Cancelled);
    assert_eq!(w.cancel(&owner, id).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn cancelling_leaves_a_companys_own_invitation_alone() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;
    let (_, token) = w.company_invites(id, &address(), "tenant_admin").await;
    w.user(id, "tenant_admin").await;
    let before = w.stored(id).await;

    let (status, body) = w.cancel(&owner, id).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(w.link_state(&token).await, InvitationState::Open);
    assert_eq!(w.stored(id).await, before);

    // Without an admin the platform may take it back.
    let id = w.company(Active).await;
    let (_, token) = w.company_invites(id, &address(), "tenant_admin").await;
    assert_eq!(w.cancel(&owner, id).await.0, StatusCode::OK);
    assert_eq!(w.link_state(&token).await, InvitationState::Cancelled);
}

#[tokio::test]
async fn a_new_link_is_refused_while_another_invitation_is_open() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;
    w.company_invites(id, &address(), "tenant_admin").await;
    let (newer, _) = w.company_invites(id, &address(), "tenant_admin").await;
    w.expire(newer).await;
    let before = w.stored(id).await;

    assert_refused(w.renew(&owner, id).await, "ALREADY_INVITED");
    assert_eq!(w.stored(id).await, before);
}

#[tokio::test]
async fn both_logs_have_it() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;
    let email = address();
    let invited = sent(w.invite(&owner, id, &email).await);
    sent(w.renew(&owner, id).await);
    assert_eq!(w.cancel(&owner, id).await.0, StatusCode::OK);

    type Logged = (String, Uuid, String, Option<String>, Option<Value>, Option<Value>);
    let rows: Vec<Logged> = sqlx::query_as(
        "SELECT action, staff_id, actor_email, reason, old_value, new_value
           FROM identity.platform_log WHERE tenant_id = $1 ORDER BY created_at",
    )
    .bind(id).fetch_all(&w.pool).await.expect("platform log");
    let who = json!({ "admin_email": email });
    let row = |action: &str, reason: Option<&str>, old: Option<&Value>, new: Option<&Value>| {
        (action.to_owned(), owner.id, owner.email.clone(), reason.map(str::to_owned), old.cloned(), new.cloned())
    };
    assert_eq!(rows, [
        row("company.admin_invited", Some(REASON), None, Some(&who)),
        row("company.admin_invitation_renewed", None, Some(&who), Some(&who)),
        row("company.admin_invitation_cancelled", None, Some(&who), None),
    ]);

    let token = w.company_admin_token(id);
    let (status, body) = w.call(Method::GET, "/v1/audit-log", &token, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entries = body["data"].as_array().expect("entries");
    let actions: Vec<&str> = entries.iter().map(|e| e["action"].as_str().expect("action")).collect();
    assert_eq!(actions, ["invitation.cancelled", "invitation.renewed", "invitation.created"]);
    for entry in entries {
        assert_eq!((&entry["actor_email"], &entry["actor_id"]), (&json!("CargoMarket"), &Value::Null));
        assert_eq!(entry["resource"], format!("tenant_admin {}", invited.id));
    }
    let text = body.to_string();
    assert!(!text.contains(&owner.email) && !text.contains(REASON), "{text}");
}

#[tokio::test]
async fn a_reviewer_and_a_company_admin_are_refused() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let reviewer = w.staff("reviewer").await;
    let id = w.company(Active).await;
    let invited = sent(w.invite(&owner, id, &address()).await);

    for token in [&reviewer.token, &w.company_admin_token(id)] {
        for (method, uri, body) in [
            (Method::POST, link(id), Some(invite_body(&address()))),
            (Method::POST, renewal(id), None),
            (Method::DELETE, link(id), None),
        ] {
            let (status, body) = w.call(method, &uri, token, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
        }
    }
    assert_eq!(w.written(id).await, (1, 1));
    assert_eq!(w.link_state(&invited.token).await, InvitationState::Open);
    let shown = w.page(&reviewer, id).await;
    assert_eq!(shown["admin_count"], 0);
}
