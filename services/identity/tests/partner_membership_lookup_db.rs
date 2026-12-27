//! Partner membership routes and the refused-invite audit entry, through the
//! real router on a real database. Skipped locally when DATABASE_URL or REDIS_URL is unset;
//! fatal in CI.

use std::sync::Arc;

use axum::{body::Body, http::{Request, StatusCode}, Router};
use http_body_util::BodyExt;
use logisticos_auth::{claims::Claims, internal, jwt::JwtService};
use logisticos_events::producer::KafkaProducer;
use logisticos_identity::api::http::{router, AppState};
use logisticos_identity::application::services::{
    api_key_service::ApiKeyService, auth_service::AuthService, profile_service::ProfileService,
    tenant_service::TenantService,
};
use logisticos_identity::infrastructure::{cache::RedisCache, db::*, external::email::LogEmailAdapter};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const SECRET: &str = "test-only-internal-secret";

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

const JWT_KEY: &str = "test-only-signing-key-0123456789abcdef";

async fn world() -> Option<(Router, PgPool)> {
    let (db, redis) = (url("DATABASE_URL")?, url("REDIS_URL")?);
    std::env::set_var(internal::SECRET_ENV, SECRET);
    let pool = PgPool::connect(&db).await.expect("connect");
    let jwt = Arc::new(JwtService::new(JWT_KEY, 3600, 86_400));
    let kafka = Arc::new(KafkaProducer::new("localhost:1").expect("producer"));
    let tenants = Arc::new(PgTenantRepository::new(pool.clone()));
    let users = Arc::new(PgUserRepository::new(pool.clone()));
    let pricing = Arc::new(PgPricingFeatureRepository::new(pool.clone()));
    let memberships = Arc::new(PgPartnerMembershipRepository::new(pool.clone()));
    let reset = Arc::new(PgPasswordResetTokenRepository::new(pool.clone()));
    let verification = Arc::new(PgEmailVerificationTokenRepository::new(pool.clone()));
    let auth = AuthService::new(
        tenants.clone(),
        users.clone(),
        Arc::new(PgAuthIdentityRepository::new(pool.clone())),
        pricing.clone(),
        memberships.clone(),
        jwt.clone(),
        reset.clone(),
        verification.clone(),
        Arc::new(RedisCache::new(&redis).expect("redis url")),
        Arc::new(LogEmailAdapter),
        "http://localhost".into(),
        kafka.clone(),
        Arc::new(logisticos_identity::application::services::InvitationService::new(
            Arc::new(PgInvitationRepository::new(pool.clone())),
            tenants.clone(),
            Arc::new(PgAuditLogRepository::new(pool.clone())),
        )),
    );
    let state = Arc::new(AppState {
        auth_service: Arc::new(auth),
        profile_service: Arc::new(ProfileService::new(
            users.clone(),
            Arc::new(RedisCache::new(&redis).expect("redis url")),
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
            jwt.clone(),
        )),
        jwt,
        reset_token_repo: reset,
        email_verification_token_repo: verification,
        push_token_repo: Arc::new(PgPushTokenRepository::new(pool.clone())),
        audit_log: Arc::new(PgAuditLogRepository::new(pool.clone())),
        address_repo: Arc::new(PgPickupAddressRepository::new(pool.clone())),
        branding_repo: Arc::new(PgBrandingRepository::new(pool.clone())),
        pricing_feature_repo: pricing,
        partner_membership_repo: memberships,
    });
    Some((router(state), pool))
}

async fn user(pool: &PgPool, active: bool) -> (Uuid, Uuid) {
    let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());
    let slug = format!("t-{}", tenant.simple());
    sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, 'T', $2, 'o@test.invalid')")
        .bind(tenant).bind(&slug).execute(pool).await.expect("tenant");
    sqlx::query(
        "INSERT INTO identity.users (id, tenant_id, email, password_hash, first_name, last_name, roles, is_active)
         VALUES ($1, $2, $3, 'x', 'F', 'L', '{store_manager}', $4)",
    )
    .bind(user).bind(tenant).bind(format!("{}@test.invalid", user.simple())).bind(active)
    .execute(pool).await.expect("user");
    (tenant, user)
}

async fn membership(pool: &PgPool, tenant: Uuid, user: Uuid, carrier: Uuid, status: &str) {
    sqlx::query(
        "INSERT INTO identity.partner_memberships (tenant_id, user_id, carrier_id, role, status)
         VALUES ($1, $2, $3, 'store_manager', $4)",
    )
    .bind(tenant).bind(user).bind(carrier).bind(status)
    .execute(pool).await.expect("membership");
}

async fn get(app: &Router, user: Uuid, tenant: Uuid, secret: Option<&str>) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder().uri(format!("/v1/internal/partner-memberships/{user}?tenant_id={tenant}"));
    if let Some(s) = secret {
        req = req.header(internal::HEADER, s);
    }
    let res = app.clone().oneshot(req.body(Body::empty()).expect("request")).await.expect("response");
    let status = res.status();
    let bytes = res.into_body().collect().await.expect("body").to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

async fn rows(pool: &PgPool, user: Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT status, xmin::text FROM identity.partner_memberships WHERE user_id = $1 ORDER BY id",
    )
    .bind(user).fetch_all(pool).await.expect("rows")
}

#[tokio::test]
async fn an_active_membership_is_reported() {
    let Some((app, pool)) = world().await else { return };
    let (tenant, id) = user(&pool, true).await;
    let carrier = Uuid::new_v4();
    membership(&pool, tenant, id, Uuid::new_v4(), "suspended").await;
    membership(&pool, tenant, id, carrier, "active").await;
    let before = rows(&pool, id).await;
    let (status, body) = get(&app, id, tenant, Some(SECRET)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["data"],
        serde_json::json!({ "carrier_id": carrier, "role": "store_manager", "status": "active", "user_active": true })
    );
    assert_eq!(rows(&pool, id).await, before, "a read must not write");
}

#[tokio::test]
async fn a_suspended_membership_is_shown_and_stays_suspended() {
    let Some((app, pool)) = world().await else { return };
    let (tenant, id) = user(&pool, true).await;
    membership(&pool, tenant, id, Uuid::new_v4(), "suspended").await;
    let before = rows(&pool, id).await;
    let (status, body) = get(&app, id, tenant, Some(SECRET)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["status"], "suspended");
    assert_eq!(rows(&pool, id).await, before);
}

#[tokio::test]
async fn an_inactive_user_is_marked() {
    let Some((app, pool)) = world().await else { return };
    let (tenant, id) = user(&pool, false).await;
    membership(&pool, tenant, id, Uuid::new_v4(), "active").await;
    let (status, body) = get(&app, id, tenant, Some(SECRET)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["user_active"], false);
}

#[tokio::test]
async fn no_membership_in_this_tenant_is_not_found() {
    let Some((app, pool)) = world().await else { return };
    let (tenant, id) = user(&pool, true).await;
    assert_eq!(get(&app, id, tenant, Some(SECRET)).await.0, StatusCode::NOT_FOUND);
    assert!(rows(&pool, id).await.is_empty(), "a read must not create one");

    membership(&pool, tenant, id, Uuid::new_v4(), "active").await;
    assert_eq!(get(&app, id, Uuid::new_v4(), Some(SECRET)).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn without_the_internal_secret_it_is_refused() {
    let Some((app, pool)) = world().await else { return };
    let (tenant, id) = user(&pool, true).await;
    membership(&pool, tenant, id, Uuid::new_v4(), "active").await;
    for secret in [None, Some("wrong")] {
        let (status, body) = get(&app, id, tenant, secret).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{secret:?}");
        assert!(body["data"].is_null());
    }
}

async fn post(app: &Router, uri: &str, auth: (&str, String), body: serde_json::Value) -> StatusCode {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .header(auth.0, auth.1)
        .body(Body::from(body.to_string()))
        .expect("request");
    app.clone().oneshot(req).await.expect("response").status()
}

async fn set_roles(pool: &PgPool, user: Uuid, roles: &[&str]) {
    let roles: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
    sqlx::query("UPDATE identity.users SET roles = $2 WHERE id = $1")
        .bind(user).bind(roles).execute(pool).await.expect("roles");
}

async fn link(app: &Router, tenant: Uuid, user: Uuid, carrier: Uuid, role: &str) -> StatusCode {
    let body = serde_json::json!({ "tenant_id": tenant, "user_id": user, "carrier_id": carrier, "role": role });
    post(app, "/v1/internal/partner-memberships", (internal::HEADER, SECRET.into()), body).await
}

#[tokio::test]
async fn a_membership_needs_the_matching_platform_role() {
    let Some((app, pool)) = world().await else { return };
    for (label, right, wrong) in [
        ("store_manager", "store_manager", "store_clerk"),
        ("store_clerk", "store_clerk", "store_manager"),
        ("store_rider", "driver", "store_clerk"),
    ] {
        let (tenant, id) = user(&pool, true).await;
        set_roles(&pool, id, &[wrong]).await;
        assert_eq!(link(&app, tenant, id, Uuid::new_v4(), label).await, StatusCode::CONFLICT, "{label}");
        assert!(rows(&pool, id).await.is_empty());
        set_roles(&pool, id, &[right]).await;
        assert_eq!(link(&app, tenant, id, Uuid::new_v4(), label).await, StatusCode::OK, "{label}");
    }
}

#[tokio::test]
async fn a_revoked_role_no_longer_counts() {
    let Some((app, pool)) = world().await else { return };
    let (tenant, id) = user(&pool, true).await;
    membership(&pool, tenant, id, Uuid::new_v4(), "active").await;
    for (roles, counts) in [(&["store_manager"][..], true), (&["store_clerk"], false), (&[], false)] {
        set_roles(&pool, id, roles).await;
        let (_, body) = get(&app, id, tenant, Some(SECRET)).await;
        assert_eq!(body["data"]["user_active"], counts, "{roles:?}");
    }
}

#[tokio::test]
async fn a_clerk_asked_for_as_manager_is_promoted_and_nothing_else_changes() {
    let Some((app, pool)) = world().await else { return };
    let role_of = |id: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, String)>("SELECT role, status FROM identity.partner_memberships WHERE user_id = $1")
                .bind(id).fetch_one(&pool).await.expect("membership")
        }
    };
    let both = ["store_manager", "store_clerk"];

    // Promoted, then never demoted.
    let (tenant, id) = user(&pool, true).await;
    set_roles(&pool, id, &both).await;
    let carrier = Uuid::new_v4();
    for (asked, then) in [("store_clerk", "store_clerk"), ("store_manager", "store_manager"), ("store_clerk", "store_manager")] {
        assert_eq!(link(&app, tenant, id, carrier, asked).await, StatusCode::OK);
        assert_eq!(role_of(id).await.0, then, "asked {asked}");
    }
    // Another partner is still a conflict and changes nothing.
    assert_eq!(link(&app, tenant, id, Uuid::new_v4(), "store_manager").await, StatusCode::CONFLICT);

    // A suspended clerk is neither revived nor promoted.
    let (tenant, id) = user(&pool, true).await;
    set_roles(&pool, id, &both).await;
    assert_eq!(link(&app, tenant, id, carrier, "store_clerk").await, StatusCode::OK);
    sqlx::query("UPDATE identity.partner_memberships SET status = 'suspended' WHERE user_id = $1")
        .bind(id).execute(&pool).await.expect("suspend");
    assert_eq!(link(&app, tenant, id, carrier, "store_manager").await, StatusCode::CONFLICT);
    assert_eq!(role_of(id).await, ("store_clerk".into(), "suspended".into()));

    // Other labels are left alone.
    let (tenant, id) = user(&pool, true).await;
    set_roles(&pool, id, &["driver", "store_manager"]).await;
    assert_eq!(link(&app, tenant, id, carrier, "store_rider").await, StatusCode::OK);
    assert_eq!(link(&app, tenant, id, carrier, "store_manager").await, StatusCode::OK);
    assert_eq!(role_of(id).await.0, "store_rider");
}

#[tokio::test]
async fn a_refused_invite_is_audited_without_the_address() {
    let Some((app, pool)) = world().await else { return };
    let (_, holder) = user(&pool, true).await;
    let taken = format!("{}@test.invalid", holder.simple());
    let (tenant, admin) = user(&pool, true).await;
    let claims = Claims::new(
        admin, tenant, "t".into(), "starter".into(), "admin@test.invalid".into(),
        vec!["admin".into()], vec!["users:invite".into()], 3600,
    );
    let token = JwtService::new(JWT_KEY, 3600, 86_400).issue_access_token(claims).expect("token");
    let body = |email: &str| serde_json::json!({
        "email": email, "first_name": "F", "last_name": "L", "roles": ["store_clerk"]
    });
    let auth = || ("authorization", format!("Bearer {token}"));
    let free = format!("{}@test.invalid", Uuid::new_v4().simple());
    assert_eq!(post(&app, "/v1/users", auth(), body(&free)).await, StatusCode::OK);
    assert_eq!(post(&app, "/v1/users", auth(), body(&taken)).await, StatusCode::CONFLICT);

    let entries: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT actor_id, actor_email, action, resource FROM identity.tenant_audit_log WHERE tenant_id = $1",
    )
    .bind(tenant).fetch_all(&pool).await.expect("audit");
    assert_eq!(entries, [(admin, "admin@test.invalid".into(), "user.invite_refused".into(), "email_in_use".into())]);
}

async fn remove(app: &Router, tenant: Uuid, user: Uuid, carrier: Uuid, secret: Option<&str>) -> StatusCode {
    let mut req = Request::builder()
        .method("DELETE")
        .uri(format!("/v1/internal/partner-memberships/{user}?tenant_id={tenant}&carrier_id={carrier}"));
    if let Some(s) = secret {
        req = req.header(internal::HEADER, s);
    }
    app.clone().oneshot(req.body(Body::empty()).expect("request")).await.expect("response").status()
}

/// Roles, and whether earlier sign-ins were ended.
async fn account(pool: &PgPool, user: Uuid) -> (Vec<String>, bool) {
    sqlx::query_as("SELECT roles, sessions_valid_from IS NOT NULL FROM identity.users WHERE id = $1")
        .bind(user).fetch_one(pool).await.expect("account")
}

#[tokio::test]
async fn removing_a_member_suspends_takes_the_store_roles_and_ends_sign_ins() {
    let Some((app, pool)) = world().await else { return };
    let (tenant, id) = user(&pool, true).await;
    set_roles(&pool, id, &["store_manager", "driver", "store_clerk"]).await;
    let store = Uuid::new_v4();
    membership(&pool, tenant, id, store, "active").await;
    let before = (rows(&pool, id).await, account(&pool, id).await);

    for secret in [None, Some("wrong")] {
        assert_eq!(remove(&app, tenant, id, store, secret).await, StatusCode::UNAUTHORIZED);
    }
    for (t, c) in [(tenant, Uuid::new_v4()), (Uuid::new_v4(), store)] {
        assert_eq!(remove(&app, t, id, c, Some(SECRET)).await, StatusCode::NOT_FOUND);
    }
    assert_eq!((rows(&pool, id).await, account(&pool, id).await), before, "nothing was touched");

    for _ in 0..2 {
        assert_eq!(remove(&app, tenant, id, store, Some(SECRET)).await, StatusCode::NO_CONTENT);
        assert_eq!(rows(&pool, id).await[0].0, "suspended");
        assert_eq!(account(&pool, id).await, (vec!["driver".to_owned()], true));
    }
}

#[tokio::test]
async fn removing_an_old_membership_leaves_the_current_store_alone() {
    let Some((app, pool)) = world().await else { return };
    let (tenant, id) = user(&pool, true).await;
    let (old, current) = (Uuid::new_v4(), Uuid::new_v4());
    membership(&pool, tenant, id, old, "suspended").await;
    membership(&pool, tenant, id, current, "active").await;

    assert_eq!(remove(&app, tenant, id, old, Some(SECRET)).await, StatusCode::NO_CONTENT);
    assert_eq!(account(&pool, id).await, (vec!["store_manager".to_owned()], false));
    let (_, body) = get(&app, id, tenant, Some(SECRET)).await;
    assert_eq!(body["data"]["status"], "active");
}

// ── Linking a removed member again ──────────────────────────────────────────

async fn relink(app: &Router, tenant: Uuid, user: Uuid, carrier: Uuid, role: &str) -> StatusCode {
    let body = serde_json::json!({
        "tenant_id": tenant, "user_id": user, "carrier_id": carrier, "role": role, "reactivate": true
    });
    post(app, "/v1/internal/partner-memberships", (internal::HEADER, SECRET.into()), body).await
}

/// A user linked to a store as `label`, then removed from it.
async fn removed(app: &Router, pool: &PgPool, label: &str) -> (Uuid, Uuid, Uuid) {
    let (tenant, id) = user(pool, true).await;
    set_roles(pool, id, &[if label == "store_rider" { "driver" } else { label }]).await;
    let store = Uuid::new_v4();
    assert_eq!(link(app, tenant, id, store, label).await, StatusCode::OK);
    assert_eq!(remove(app, tenant, id, store, Some(SECRET)).await, StatusCode::NO_CONTENT);
    (tenant, id, store)
}

async fn ended_at(pool: &PgPool, user: Uuid) -> String {
    sqlx::query_scalar("SELECT sessions_valid_from::text FROM identity.users WHERE id = $1")
        .bind(user).fetch_one(pool).await.expect("sessions_valid_from")
}

async fn label_and_status(pool: &PgPool, user: Uuid, carrier: Uuid) -> (String, String) {
    sqlx::query_as("SELECT role, status FROM identity.partner_memberships WHERE user_id = $1 AND carrier_id = $2")
        .bind(user).bind(carrier).fetch_one(pool).await.expect("membership")
}

/// A refresh token from a minute ago, so before any removal made by the test.
fn old_token(user: Uuid, tenant: Uuid) -> String {
    let mut c = logisticos_auth::claims::RefreshClaims::new(user, tenant, 86_400);
    c.iat -= 60;
    JwtService::new(JWT_KEY, 3600, 86_400).issue_refresh_token(c).expect("refresh token")
}

#[tokio::test]
async fn a_removed_member_linked_again_gets_the_recorded_role_and_old_sign_ins_stay_ended() {
    let Some((app, pool)) = world().await else { return };
    for (label, platform) in [("store_manager", "store_manager"), ("store_clerk", "store_clerk"), ("store_rider", "driver")] {
        let (tenant, id, store) = removed(&app, &pool, label).await;
        let ended = ended_at(&pool, id).await;
        let old = old_token(id, tenant);
        assert_eq!(link(&app, tenant, id, store, label).await, StatusCode::CONFLICT, "{label} without reactivate");
        assert_eq!(label_and_status(&pool, id, store).await.1, "suspended");

        for _ in 0..2 {
            assert_eq!(relink(&app, tenant, id, store, label).await, StatusCode::OK, "{label}");
            assert_eq!(label_and_status(&pool, id, store).await, (label.to_owned(), "active".to_owned()));
            assert_eq!(account(&pool, id).await, (vec![platform.to_owned()], true), "{label}");
        }
        assert_eq!(ended_at(&pool, id).await, ended);
        let refresh = serde_json::json!({ "refresh_token": old });
        assert_eq!(post(&app, "/v1/auth/refresh", ("x-test", "1".into()), refresh).await, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn linking_again_restores_nothing_it_should_not() {
    let Some((app, pool)) = world().await else { return };
    async fn refused(app: &Router, pool: &PgPool, tenant: Uuid, id: Uuid, store: Uuid, role: &str, why: &str) {
        let before = (rows(pool, id).await, account(pool, id).await);
        assert_eq!(relink(app, tenant, id, store, role).await, StatusCode::CONFLICT, "{why}");
        assert_eq!((rows(pool, id).await, account(pool, id).await), before, "{why}");
    }

    let (tenant, id, store) = removed(&app, &pool, "store_clerk").await;
    refused(&app, &pool, tenant, id, store, "store_manager", "another label").await;
    refused(&app, &pool, tenant, id, store, "store_rider", "driver is never handed out").await;
    assert_eq!(relink(&app, Uuid::new_v4(), id, store, "store_clerk").await, StatusCode::NOT_FOUND);

    let (tenant, id, store) = removed(&app, &pool, "store_rider").await;
    set_roles(&pool, id, &[]).await;
    refused(&app, &pool, tenant, id, store, "store_rider", "driver was revoked").await;

    for (roles, why) in [(&["driver"][..], "mixed with driver"), (&["admin"], "not scopable")] {
        let (tenant, id, store) = removed(&app, &pool, "store_manager").await;
        set_roles(&pool, id, roles).await;
        refused(&app, &pool, tenant, id, store, "store_manager", why).await;
    }

    let (tenant, id, store) = removed(&app, &pool, "store_manager").await;
    membership(&pool, tenant, id, Uuid::new_v4(), "active").await;
    refused(&app, &pool, tenant, id, store, "store_manager", "active at another store").await;

    let (tenant, id, store) = removed(&app, &pool, "store_manager").await;
    let (_, other) = user(&pool, true).await;
    sqlx::query("UPDATE identity.users SET email = (SELECT upper(email) FROM identity.users WHERE id = $2) WHERE id = $1")
        .bind(other).bind(id).execute(&pool).await.expect("same address");
    refused(&app, &pool, tenant, id, store, "store_manager", "the address is shared").await;

    // No row, or an active one: as without the flag.
    let (tenant, id) = user(&pool, true).await;
    set_roles(&pool, id, &[]).await;
    refused(&app, &pool, tenant, id, Uuid::new_v4(), "store_manager", "never a member").await;
    set_roles(&pool, id, &["store_clerk"]).await;
    let store = Uuid::new_v4();
    for _ in 0..2 {
        assert_eq!(relink(&app, tenant, id, store, "store_clerk").await, StatusCode::OK);
    }
    assert_eq!(account(&pool, id).await, (vec!["store_clerk".to_owned()], false));
}

#[tokio::test]
async fn two_links_at_once_restore_the_role_once() {
    let Some((app, pool)) = world().await else { return };
    let (tenant, id, store) = removed(&app, &pool, "store_manager").await;
    let (a, b) = tokio::join!(
        relink(&app, tenant, id, store, "store_manager"),
        relink(&app, tenant, id, store, "store_manager"),
    );
    assert_eq!((a, b), (StatusCode::OK, StatusCode::OK));
    assert_eq!(account(&pool, id).await.0, ["store_manager"]);
}
