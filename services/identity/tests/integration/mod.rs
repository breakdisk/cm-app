// ============================================================================
// Integration tests for the Identity service.
//
// Strategy:
//   - Build a real Axum router wired to InMemory* repo implementations.
//   - Issue a real JWT from JwtService so the auth middleware validates it.
//   - Use rdkafka MockCluster (rdkafka/mock feature) as an in-process broker
//     so TenantService's kafka publish does not time out during tests.
//   - Send HTTP requests through a thin TestClient wrapper over tower::ServiceExt.
//     axum-test 19.x removed because it depends on axum ^0.8 which conflicts
//     with the workspace's axum ^0.7 pin (duplicate-crate E0277).
//   - Assert status codes and JSON response structure.
//
// No real PostgreSQL or external Kafka required.
// ============================================================================

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

// ── Thin TestClient — replaces axum-test without the axum 0.8 dep conflict ──

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

struct TestClient {
    app: axum::Router,
}

impl TestClient {
    fn new(app: axum::Router) -> Self {
        Self { app }
    }

    fn post(&self, uri: &str) -> RequestBuilder {
        RequestBuilder::new(self.app.clone(), "POST", uri)
    }

    fn get(&self, uri: &str) -> RequestBuilder {
        RequestBuilder::new(self.app.clone(), "GET", uri)
    }

    fn put(&self, uri: &str) -> RequestBuilder {
        RequestBuilder::new(self.app.clone(), "PUT", uri)
    }

    fn delete(&self, uri: &str) -> RequestBuilder {
        RequestBuilder::new(self.app.clone(), "DELETE", uri)
    }
}

struct RequestBuilder {
    app: axum::Router,
    method: String,
    uri: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
}

impl RequestBuilder {
    fn new(app: axum::Router, method: &str, uri: &str) -> Self {
        Self {
            app,
            method: method.to_string(),
            uri: uri.to_string(),
            headers: Vec::new(),
            body: None,
        }
    }

    fn add_header(
        mut self,
        name: axum::http::HeaderName,
        value: axum::http::HeaderValue,
    ) -> Self {
        self.headers.push((
            name.to_string(),
            value.to_str().unwrap_or("").to_string(),
        ));
        self
    }

    fn json(mut self, body: &impl serde::Serialize) -> Self {
        self.body = Some(serde_json::to_string(body).expect("serialize body"));
        self.headers.push(("content-type".into(), "application/json".into()));
        self
    }

    async fn await_response(self) -> TestResponse {
        let body_bytes = self.body.unwrap_or_default();
        let mut builder = Request::builder()
            .method(self.method.as_str())
            .uri(&self.uri);

        for (k, v) in &self.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }

        let req = builder
            .body(Body::from(body_bytes))
            .expect("build request");

        let resp = self.app.oneshot(req).await.expect("oneshot request");
        let status = resp.status();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();

        TestResponse { status, bytes }
    }
}

impl std::future::IntoFuture for RequestBuilder {
    type Output = TestResponse;
    type IntoFuture = std::pin::Pin<Box<dyn std::future::Future<Output = TestResponse> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.await_response())
    }
}

struct TestResponse {
    status: StatusCode,
    bytes: axum::body::Bytes,
}

impl TestResponse {
    fn status_code(&self) -> StatusCode {
        self.status
    }

    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.bytes).expect("deserialize response JSON")
    }
}

type TestServer = TestClient;

use logisticos_auth::{
    claims::Claims,
    jwt::JwtService,
    password::hash_password,
};
use logisticos_types::{ApiKeyId, SubscriptionTier, TenantId, UserId};

use logisticos_identity::{
    api::http::{router, AppState},
    application::services::{ApiKeyService, AuthService, InvitationService, PlatformAuthService, PlatformService, ProfileService, TenantService},
    domain::{
        entities::{
            ApiKey, AuthIdentity, AuthProvider, CompanyState, NewPartnerMembership,
            PartnerMembership, PlatformStaff, PricingFeature, StaffLevel, Standing, Tenant, TenantStatus, User,
        },
        repositories::{
            ApiKeyRepository, AuthIdentityRepository, PartnerBinding, PartnerMembershipRepository,
            PlatformStaffRepository, PricingFeatureRepository, SubmitOutcome, TenantRepository, UpsertOutcome,
            UserRepository, VendorOutcome,
        },
    },
    infrastructure::{
        cache::RedisCache,
        db::{
            PgAuditLogRepository, PgBrandingRepository, PgDriverInviteTokenRepository,
            PgEmailVerificationTokenRepository, PgPasswordResetTokenRepository,
            PgPickupAddressRepository, PgPushTokenRepository, PlatformRepo,
        },
        external::LogEmailAdapter,
    },
};

use async_trait::async_trait;

// ─── InMemoryTenantRepository ───────────────────────────────────────────────

pub struct InMemoryTenantRepository {
    tenants: Mutex<Vec<Tenant>>,
    taking_vendors: Mutex<Vec<TenantId>>,
    notes: Mutex<Vec<(TenantId, Notes)>>,
    review_new_companies: std::sync::atomic::AtomicBool,
}

/// The columns of a company that are not on `Tenant`.
#[derive(Clone, Default)]
struct Notes {
    review: Option<&'static str>,
    restricted: bool,
    restriction_note: Option<String>,
}

impl Default for InMemoryTenantRepository {
    fn default() -> Self { Self::new() }
}

impl InMemoryTenantRepository {
    pub fn new() -> Self {
        Self::with(Vec::new())
    }

    pub fn with(tenants: Vec<Tenant>) -> Self {
        Self {
            tenants: Mutex::new(tenants),
            taking_vendors: Mutex::default(),
            notes: Mutex::default(),
            review_new_companies: Default::default(),
        }
    }

    fn review_new_companies(&self) {
        self.review_new_companies.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn notes(&self, id: &TenantId) -> Notes {
        let notes = self.notes.lock().unwrap();
        notes.iter().find(|(t, _)| t == id).map(|(_, n)| n.clone()).unwrap_or_default()
    }

    fn set_notes(&self, id: &TenantId, value: Notes) {
        let mut notes = self.notes.lock().unwrap();
        notes.retain(|(t, _)| t != id);
        notes.push((id.clone(), value));
    }

    fn restrict(&self, id: &TenantId, note: &str) {
        let notes = Notes { restricted: true, restriction_note: Some(note.into()), ..self.notes(id) };
        self.set_notes(id, notes);
    }
}

#[async_trait]
impl TenantRepository for InMemoryTenantRepository {
    async fn vendor_signup_enabled(&self, id: &TenantId) -> anyhow::Result<bool> {
        Ok(self.taking_vendors.lock().unwrap().contains(id))
    }

    async fn set_vendor_signup_enabled(&self, id: &TenantId, enabled: bool) -> anyhow::Result<()> {
        let mut open = self.taking_vendors.lock().unwrap();
        open.retain(|t| t != id);
        if enabled {
            open.push(id.clone());
        }
        Ok(())
    }

    async fn find_by_id(&self, id: &TenantId) -> anyhow::Result<Option<Tenant>> {
        let store = self.tenants.lock().unwrap();
        Ok(store.iter().find(|t| &t.id == id).cloned())
    }

    async fn find_by_slug(&self, slug: &str) -> anyhow::Result<Option<Tenant>> {
        let store = self.tenants.lock().unwrap();
        Ok(store.iter().find(|t| t.slug == slug).cloned())
    }

    async fn save(&self, tenant: &Tenant) -> anyhow::Result<()> {
        let mut store = self.tenants.lock().unwrap();
        match store.iter_mut().find(|t| t.id == tenant.id) {
            Some(t) => {
                t.name = tenant.name.clone();
                t.slug = tenant.slug.clone();
                t.currency = tenant.currency.clone();
                t.region = tenant.region.clone();
                t.updated_at = tenant.updated_at;
            }
            None => store.push(tenant.clone()),
        }
        Ok(())
    }

    async fn standing(&self, id: &TenantId) -> anyhow::Result<Option<Standing>> {
        let notes = self.notes(id);
        let store = self.tenants.lock().unwrap();
        Ok(store.iter().find(|t| &t.id == id).map(|t| Standing {
            state: CompanyState::of(t.is_active, t.status, notes.review, notes.restricted),
            review_note: None,
            restriction_note: notes.restriction_note.clone(),
            trial_ends_at: None,
        }))
    }

    async fn submit(&self, id: &TenantId, name: &str, currency: &str, region: &str) -> anyhow::Result<SubmitOutcome> {
        let notes = self.notes(id);
        let review_on = self.review_new_companies.load(std::sync::atomic::Ordering::SeqCst);
        let outcome = {
            let mut store = self.tenants.lock().unwrap();
            let tenant = store.iter_mut().find(|t| &t.id == id).ok_or_else(|| anyhow::anyhow!("no company"))?;
            let state = CompanyState::of(tenant.is_active, tenant.status, notes.review, notes.restricted);
            let outcome = SubmitOutcome::of(state, review_on);
            if !matches!(outcome, SubmitOutcome::Closed | SubmitOutcome::AlreadySent) {
                tenant.name = name.into();
                tenant.currency = Some(currency.into());
                tenant.region = Some(region.into());
                if outcome == SubmitOutcome::Activated {
                    tenant.status = TenantStatus::Active;
                }
            }
            outcome
        };
        if outcome == SubmitOutcome::Sent {
            self.set_notes(id, Notes { review: Some("waiting"), ..notes });
        }
        Ok(outcome)
    }

    async fn rename(&self, id: &TenantId, name: Option<&str>) -> anyhow::Result<bool> {
        let waiting = self.notes(id).review == Some("waiting");
        match self.tenants.lock().unwrap().iter_mut().find(|t| &t.id == id) {
            Some(t) if !(waiting && t.is_draft() && t.is_active) => {
                if let Some(name) = name {
                    t.name = name.into();
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn set_tier(&self, id: &TenantId, tier: SubscriptionTier) -> anyhow::Result<()> {
        if let Some(t) = self.tenants.lock().unwrap().iter_mut().find(|t| &t.id == id) {
            t.upgrade_tier(tier);
        }
        Ok(())
    }

    async fn slug_exists(&self, slug: &str) -> anyhow::Result<bool> {
        let store = self.tenants.lock().unwrap();
        Ok(store.iter().any(|t| t.slug == slug))
    }
}

// ─── InMemoryUserRepository ─────────────────────────────────────────────────

pub struct InMemoryUserRepository {
    users: Mutex<Vec<User>>,
    sessions_valid_from: Mutex<Vec<(UserId, chrono::DateTime<chrono::Utc>)>>,
}

impl Default for InMemoryUserRepository {
    fn default() -> Self { Self::new() }
}

impl InMemoryUserRepository {
    pub fn new() -> Self {
        Self::with(Vec::new())
    }

    pub fn with(users: Vec<User>) -> Self {
        Self { users: Mutex::new(users), sessions_valid_from: Mutex::default() }
    }

    /// A password reset as of `at`, without the password.
    pub fn end_sessions_before(&self, id: &UserId, at: chrono::DateTime<chrono::Utc>) {
        let mut moments = self.sessions_valid_from.lock().unwrap();
        moments.retain(|(user_id, _)| user_id != id);
        moments.push((id.clone(), at));
    }
}

#[async_trait]
impl UserRepository for InMemoryUserRepository {
    async fn insert_vendor(&self, user: &User, _identity: &AuthIdentity, limit: i64) -> anyhow::Result<VendorOutcome> {
        let mut store = self.users.lock().unwrap();
        if store.iter().any(|u| u.email.eq_ignore_ascii_case(&user.email)) {
            return Ok(VendorOutcome::EmailTaken);
        }
        let vendors = store.iter()
            .filter(|u| u.tenant_id == user.tenant_id && u.roles.iter().any(|r| r == "vendor"))
            .count();
        if vendors as i64 >= limit {
            return Ok(VendorOutcome::Busy);
        }
        store.push(user.clone());
        Ok(VendorOutcome::Joined(Box::new(user.clone())))
    }

    async fn find_by_id(&self, id: &UserId) -> anyhow::Result<Option<User>> {
        let store = self.users.lock().unwrap();
        Ok(store.iter().find(|u| &u.id == id).cloned())
    }

    async fn find_by_email(
        &self,
        tenant_id: &TenantId,
        email: &str,
    ) -> anyhow::Result<Option<User>> {
        let store = self.users.lock().unwrap();
        Ok(store
            .iter()
            .find(|u| &u.tenant_id == tenant_id && u.email == email)
            .cloned())
    }

    async fn find_by_email_global(&self, email: &str) -> anyhow::Result<Option<User>> {
        let store = self.users.lock().unwrap();
        Ok(store.iter().rev().find(|u| u.email == email).cloned())
    }

    async fn find_by_phone(
        &self,
        tenant_id: &TenantId,
        phone: &str,
    ) -> anyhow::Result<Option<User>> {
        let store = self.users.lock().unwrap();
        Ok(store
            .iter()
            .find(|u| &u.tenant_id == tenant_id && u.confirmed_phone() == Some(phone))
            .cloned())
    }

    async fn save(&self, user: &User) -> anyhow::Result<()> {
        let mut store = self.users.lock().unwrap();
        let mut user = user.clone();
        if let Some(existing) = store.iter().find(|u| u.id == user.id) {
            user.password_hash = existing.password_hash.clone();
            user.phone_number = existing.phone_number.clone();
            user.phone_confirmed = existing.phone_confirmed;
        }
        store.retain(|u| u.id != user.id);
        store.push(user);
        Ok(())
    }

    async fn set_phone(&self, id: &UserId, phone: Option<&str>) -> anyhow::Result<bool> {
        let mut store = self.users.lock().unwrap();
        let user = store.iter_mut().find(|u| &u.id == id).ok_or_else(|| anyhow::anyhow!("no user {id}"))?;
        user.phone_number = phone.map(str::to_owned);
        user.phone_confirmed = phone.is_some();
        Ok(true)
    }

    async fn list_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<User>> {
        let store = self.users.lock().unwrap();
        Ok(store.iter().filter(|u| &u.tenant_id == tenant_id).cloned().collect())
    }

    async fn set_password(&self, id: &UserId, password_hash: &str) -> anyhow::Result<()> {
        let now = chrono::Utc::now();
        {
            let mut store = self.users.lock().unwrap();
            let user = store
                .iter_mut()
                .find(|u| &u.id == id)
                .ok_or_else(|| anyhow::anyhow!("no user {id} to set a password for"))?;
            user.password_hash = password_hash.to_owned();
            user.updated_at = now;
        }
        self.end_sessions_before(id, now);
        Ok(())
    }

    async fn record_login(
        &self,
        id: &UserId,
        verified_hash: &str,
        at: chrono::DateTime<chrono::Utc>,
    ) -> anyhow::Result<bool> {
        let mut store = self.users.lock().unwrap();
        let Some(user) = store
            .iter_mut()
            .find(|u| &u.id == id && u.password_hash == verified_hash && u.is_active)
        else {
            return Ok(false);
        };
        user.last_login_at = Some(at);
        user.updated_at = at;
        Ok(true)
    }

    async fn sessions_valid_from(
        &self,
        id: &UserId,
    ) -> anyhow::Result<Option<chrono::DateTime<chrono::Utc>>> {
        let moments = self.sessions_valid_from.lock().unwrap();
        Ok(moments.iter().find(|(user_id, _)| user_id == id).map(|(_, at)| *at))
    }
}

// ─── InMemoryApiKeyRepository ───────────────────────────────────────────────

pub struct InMemoryApiKeyRepository {
    keys: Mutex<Vec<ApiKey>>,
}

impl Default for InMemoryApiKeyRepository {
    fn default() -> Self { Self::new() }
}

impl InMemoryApiKeyRepository {
    pub fn new() -> Self {
        Self { keys: Mutex::new(Vec::new()) }
    }
}

#[async_trait]
impl ApiKeyRepository for InMemoryApiKeyRepository {
    async fn find_by_hash(&self, key_hash: &str) -> anyhow::Result<Option<ApiKey>> {
        let store = self.keys.lock().unwrap();
        Ok(store.iter().find(|k| k.key_hash == key_hash).cloned())
    }

    async fn save(&self, key: &ApiKey) -> anyhow::Result<()> {
        let mut store = self.keys.lock().unwrap();
        store.retain(|k| k.id != key.id);
        store.push(key.clone());
        Ok(())
    }

    async fn list_by_tenant(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<ApiKey>> {
        let store = self.keys.lock().unwrap();
        Ok(store.iter().filter(|k| &k.tenant_id == tenant_id).cloned().collect())
    }

    async fn revoke(&self, id: &ApiKeyId) -> anyhow::Result<()> {
        let mut store = self.keys.lock().unwrap();
        if let Some(k) = store.iter_mut().find(|k| &k.id == id) {
            k.is_active = false;
        }
        Ok(())
    }

    async fn used_now(&self, id: &ApiKeyId) -> anyhow::Result<()> {
        let mut store = self.keys.lock().unwrap();
        if let Some(k) = store.iter_mut().find(|k| &k.id == id) {
            k.last_used_at = Some(chrono::Utc::now());
        }
        Ok(())
    }
}

// ─── InMemoryAuthIdentityRepository ─────────────────────────────────────────

pub struct InMemoryAuthIdentityRepository;

#[async_trait]
impl AuthIdentityRepository for InMemoryAuthIdentityRepository {
    async fn find_by_provider_subject(&self, _provider: AuthProvider, _subject: &str) -> anyhow::Result<Option<AuthIdentity>> {
        Ok(None)
    }
    async fn list_for_user(&self, _user_id: &logisticos_types::UserId) -> anyhow::Result<Vec<AuthIdentity>> {
        Ok(vec![])
    }
    async fn insert(&self, _identity: &AuthIdentity) -> anyhow::Result<()> {
        Ok(())
    }
}

// ─── Pricing + partner membership fakes ─────────────────────────────────────
// `AuthService` consults both while minting claims. Neither is under test
// here, so: no tier features, and nobody is a partner's person.

pub struct EmptyPricingFeatureRepository;

#[async_trait]
impl PricingFeatureRepository for EmptyPricingFeatureRepository {
    async fn list_all(&self) -> anyhow::Result<Vec<PricingFeature>> { Ok(vec![]) }
    async fn list_for_tier(&self, _tier: &str) -> anyhow::Result<Vec<PricingFeature>> { Ok(vec![]) }
    async fn set_enabled_tiers(&self, _key: &str, _tiers: &[String]) -> anyhow::Result<()> { Ok(()) }
}

pub struct NoPartnerMembershipRepository;

#[async_trait]
impl PartnerMembershipRepository for NoPartnerMembershipRepository {
    async fn binding(&self, _t: uuid::Uuid, _u: uuid::Uuid) -> anyhow::Result<PartnerBinding> {
        Ok(PartnerBinding::Unbound)
    }
    async fn find_active(&self, _t: uuid::Uuid, _u: uuid::Uuid) -> anyhow::Result<Option<PartnerMembership>> {
        Ok(None)
    }
    async fn upsert_active(&self, _new: &NewPartnerMembership) -> anyhow::Result<UpsertOutcome> {
        anyhow::bail!("not used by the integration suite")
    }
}

/// Platform people, each with the identity their sign-in is linked to.
#[derive(Default)]
pub struct InMemoryStaff(Mutex<Vec<(PlatformStaff, Option<String>)>>);

impl InMemoryStaff {
    fn add(&self, email: &str, level: StaffLevel) -> uuid::Uuid {
        let id = uuid::Uuid::new_v4();
        let staff = PlatformStaff { id, email: email.into(), level, active: true };
        self.0.lock().unwrap().push((staff, None));
        id
    }

    fn change(&self, id: uuid::Uuid, f: impl FnOnce(&mut PlatformStaff)) {
        let mut rows = self.0.lock().unwrap();
        f(&mut rows.iter_mut().find(|(s, _)| s.id == id).expect("staff").0);
    }
}

#[async_trait]
impl PlatformStaffRepository for InMemoryStaff {
    async fn find_active_by_email(&self, email: &str) -> anyhow::Result<Option<PlatformStaff>> {
        Ok(self.0.lock().unwrap().iter().find(|(s, _)| s.active && s.email == email).map(|(s, _)| s.clone()))
    }
    async fn find_active(&self, id: uuid::Uuid) -> anyhow::Result<Option<PlatformStaff>> {
        Ok(self.0.lock().unwrap().iter().find(|(s, _)| s.active && s.id == id).map(|(s, _)| s.clone()))
    }
    async fn bind_sign_in(&self, id: uuid::Uuid, firebase_uid: &str) -> anyhow::Result<bool> {
        let mut rows = self.0.lock().unwrap();
        if rows.iter().any(|(s, uid)| s.id != id && uid.as_deref() == Some(firebase_uid)) {
            return Ok(false);
        }
        let Some((_, uid)) = rows.iter_mut().find(|(s, _)| s.id == id && s.active) else {
            return Ok(false);
        };
        Ok(uid.get_or_insert_with(|| firebase_uid.to_owned()) == firebase_uid)
    }
}

// ── Test app builder ─────────────────────────────────────────────────────────
//
// TenantService::new requires Arc<KafkaProducer> (a concrete type, not a trait
// object). The production code awaits the kafka publish inside invite_user,
// so we back it with rdkafka's in-process MockCluster rather than a real broker.
// This avoids network timeouts while still exercising the full request path.

/// Build a TestServer with a fully wired identity service.
/// Repos are backed by the provided in-memory implementations.
/// Kafka is backed by rdkafka MockCluster (no real broker needed).
fn build_test_server(
    tenant_repo: Arc<InMemoryTenantRepository>,
    user_repo: Arc<InMemoryUserRepository>,
    api_key_repo: Arc<InMemoryApiKeyRepository>,
) -> (TestClient, Arc<JwtService>) {
    build_test_server_with_members(
        tenant_repo, user_repo, api_key_repo, Arc::new(NoPartnerMembershipRepository),
    )
}

fn build_test_server_with_members(
    tenant_repo: Arc<InMemoryTenantRepository>,
    user_repo: Arc<InMemoryUserRepository>,
    api_key_repo: Arc<InMemoryApiKeyRepository>,
    members: Arc<dyn PartnerMembershipRepository>,
) -> (TestClient, Arc<JwtService>) {
    // A closed port: RedisCache connects on first use, and sign-in and refresh
    // must work without it.
    build_test_server_on("redis://127.0.0.1:9999", tenant_repo, user_repo, api_key_repo, members)
}

fn build_test_server_on(
    redis_url: &str,
    tenant_repo: Arc<InMemoryTenantRepository>,
    user_repo: Arc<InMemoryUserRepository>,
    api_key_repo: Arc<InMemoryApiKeyRepository>,
    members: Arc<dyn PartnerMembershipRepository>,
) -> (TestClient, Arc<JwtService>) {
    let invitations = Arc::new(invitations::InMemoryInvitations::default());
    build_app(redis_url, tenant_repo, user_repo, api_key_repo, members, invitations, Default::default())
}

fn build_app(
    redis_url: &str,
    tenant_repo: Arc<InMemoryTenantRepository>,
    user_repo: Arc<InMemoryUserRepository>,
    api_key_repo: Arc<InMemoryApiKeyRepository>,
    members: Arc<dyn PartnerMembershipRepository>,
    invitations: Arc<invitations::InMemoryInvitations>,
    staff: Arc<InMemoryStaff>,
) -> (TestClient, Arc<JwtService>) {
    use rdkafka::mocking::MockCluster;

    // rdkafka MockCluster — ephemeral, in-process Kafka broker
    let mock_cluster = MockCluster::new(1).expect("MockCluster creation failed");
    let brokers = mock_cluster.bootstrap_servers();

    // Leak mock_cluster into the test so it stays alive while the server runs.
    // In a real test harness we'd store this in a fixture, but Box::leak is
    // acceptable for short-lived tests.
    Box::leak(Box::new(mock_cluster));

    let kafka = Arc::new(
        logisticos_events::producer::KafkaProducer::new(&brokers)
            .expect("KafkaProducer::new failed"),
    );

    let jwt = Arc::new(JwtService::new(
        "test-secret-key-for-integration-tests",
        3600,  // 1 hour access
        86400, // 24 hour refresh
    ));

    // Use a lazy pool (no real DB) for the concrete repos that tests don't exercise.
    let fake_pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://test:test@localhost/test_identity")
        .expect("lazy pool");

    let tenant_service = Arc::new(TenantService::new(
        Arc::clone(&tenant_repo) as Arc<dyn TenantRepository>,
        Arc::clone(&user_repo) as Arc<dyn UserRepository>,
        Arc::clone(&kafka),
        Arc::new(PgDriverInviteTokenRepository::new(fake_pool.clone())),
    ));

    let profile_service = Arc::new(ProfileService::new(
        Arc::clone(&user_repo) as Arc<dyn UserRepository>,
        Arc::new(RedisCache::new(redis_url).expect("lazy redis")),
        Arc::clone(&kafka),
    ));

    let reset_token_repo = Arc::new(PgPasswordResetTokenRepository::new(fake_pool.clone()));
    let email_verification_token_repo = Arc::new(PgEmailVerificationTokenRepository::new(fake_pool.clone()));
    let push_token_repo = Arc::new(PgPushTokenRepository::new(fake_pool.clone()));
    let audit_log = Arc::new(PgAuditLogRepository::new(fake_pool.clone()));
    let auth_identity_repo = Arc::new(InMemoryAuthIdentityRepository);
    let redis_cache = Arc::new(RedisCache::new(redis_url).expect("lazy redis"));

    let invitation_service = Arc::new(InvitationService::new(
        invitations,
        Arc::clone(&tenant_repo) as Arc<dyn TenantRepository>,
        Arc::clone(&audit_log),
    ));

    let platform_auth = Arc::new(PlatformAuthService::new(staff, Arc::clone(&jwt)));

    let auth_service = Arc::new(AuthService::new(
        Arc::clone(&tenant_repo) as Arc<dyn TenantRepository>,
        Arc::clone(&user_repo) as Arc<dyn UserRepository>,
        Arc::clone(&auth_identity_repo) as Arc<dyn AuthIdentityRepository>,
        Arc::new(EmptyPricingFeatureRepository),
        Arc::clone(&members),
        Arc::clone(&jwt),
        Arc::clone(&reset_token_repo),
        Arc::clone(&email_verification_token_repo),
        Arc::clone(&redis_cache),
        Arc::new(LogEmailAdapter),
        "http://localhost:3002".to_string(),
        Arc::clone(&kafka),
        Arc::clone(&invitation_service),
    ).with_platform(Arc::clone(&platform_auth)));

    let api_key_service = Arc::new(ApiKeyService::new(
        Arc::clone(&api_key_repo) as Arc<dyn ApiKeyRepository>,
    ));

    let platform_service = Arc::new(PlatformService::new(
        Arc::new(PlatformRepo::new(fake_pool.clone())),
        Arc::clone(&kafka),
        Arc::new(logisticos_identity::infrastructure::cache::company_blocks::CompanyBlocks::new(
            Arc::new(PlatformRepo::new(fake_pool.clone())),
            "redis://127.0.0.1:9999",
        ).expect("redis url")),
    ));

    let state = Arc::new(AppState {
        platform_service,
        platform_auth,
        invitation_service,
        auth_service,
        tenant_service,
        profile_service,
        api_key_service,
        jwt: Arc::clone(&jwt),
        reset_token_repo,
        email_verification_token_repo,
        push_token_repo,
        audit_log,
        address_repo: Arc::new(PgPickupAddressRepository::new(fake_pool.clone())),
        branding_repo: Arc::new(PgBrandingRepository::new(fake_pool)),
        pricing_feature_repo: Arc::new(EmptyPricingFeatureRepository),
        partner_membership_repo: members,
    });

    let app = router(state);
    let server = TestClient::new(app);
    (server, jwt)
}

/// Mint a JWT token carrying the given tenant/user context and the "admin"
/// role (which grants all permissions including USERS_MANAGE, API_KEYS_MANAGE).
fn mint_admin_token(
    jwt: &JwtService,
    tenant_id: uuid::Uuid,
    user_id: uuid::Uuid,
    tenant_slug: &str,
) -> String {
    use logisticos_auth::rbac::default_permissions_for_role;

    let permissions: Vec<String> = default_permissions_for_role("admin")
        .iter()
        .map(|p| p.to_string())
        .collect();

    let claims = Claims::new(
        user_id,
        tenant_id,
        tenant_slug.to_string(),
        "starter".to_string(),
        "admin@test.local".to_string(),
        vec!["admin".to_string()],
        permissions,
        3600,
    );

    jwt.issue_access_token(claims).expect("Token issuance failed")
}

// ── Helper: pre-seed a tenant + its verified owner user ─────────────────────

fn seed_tenant_and_owner(
    tenant_repo: &InMemoryTenantRepository,
    user_repo: &InMemoryUserRepository,
    slug: &str,
    password: &str,
) -> (Tenant, User) {
    let tenant = Tenant::new(
        format!("Test Tenant {slug}"),
        slug.to_string(),
        format!("owner@{slug}.test"),
    );

    let password_hash = hash_password(password).expect("hash_password failed");
    let mut owner = User::new(
        tenant.id.clone(),
        format!("owner@{slug}.test"),
        password_hash,
        "Owner".to_string(),
        "User".to_string(),
        vec!["admin".to_string()],
    );
    // Mark email as verified so login is allowed
    owner.email_verified = true;
    owner.is_active = true;

    tenant_repo.tenants.lock().unwrap().push(tenant.clone());
    user_repo.users.lock().unwrap().push(owner.clone());

    (tenant, owner)
}

// ============================================================================
// Test modules
// ============================================================================

mod tenant_creation {
    use super::*;

    #[tokio::test]
    async fn there_is_no_route_that_creates_a_company() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let (server, _jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::new(InMemoryUserRepository::new()),
            Arc::new(InMemoryApiKeyRepository::new()),
        );

        let resp = server
            .post("/v1/tenants")
            .json(&json!({
                "name": "Acme Logistics", "slug": "acme-logistics",
                "owner_email": "ceo@acme.test", "owner_password": "securepassword1",
                "owner_first_name": "Alice", "owner_last_name": "Smith"
            }))
            .await;

        assert!(matches!(resp.status_code().as_u16(), 404 | 405), "{}", resp.status_code());
        assert!(tenant_repo.tenants.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn there_is_no_route_that_registers_an_account() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        seed_tenant_and_owner(&tenant_repo, &user_repo, "acme", "securepassword1");
        let (server, _jwt) = build_test_server(
            tenant_repo,
            Arc::clone(&user_repo),
            Arc::new(InMemoryApiKeyRepository::new()),
        );

        let resp = server
            .post("/v1/auth/register")
            .json(&json!({
                "tenant_slug": "acme", "email": "new@acme.test", "password": "securepassword1",
                "first_name": "Alice", "last_name": "Smith"
            }))
            .await;

        assert!(matches!(resp.status_code().as_u16(), 404 | 405), "{}", resp.status_code());
        assert_eq!(user_repo.users.lock().unwrap().len(), 1);
    }
}

mod get_user {
    use super::*;

    async fn get(server: &TestClient, token: &str, id: uuid::Uuid) -> TestResponse {
        server
            .get(&format!("/v1/users/{id}"))
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
            .await
    }

    #[tokio::test]
    async fn another_companys_user_is_not_found() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let (a, owner_a) = seed_tenant_and_owner(&tenant_repo, &user_repo, "get-a", "password123");
        let (_, owner_b) = seed_tenant_and_owner(&tenant_repo, &user_repo, "get-b", "password123");
        let (server, jwt) = build_test_server(
            tenant_repo, user_repo, Arc::new(InMemoryApiKeyRepository::new()),
        );
        let token = mint_admin_token(&jwt, a.id.inner(), owner_a.id.inner(), "get-a");

        assert_eq!(get(&server, &token, owner_a.id.inner()).await.status_code(), 200);
        assert_eq!(get(&server, &token, owner_b.id.inner()).await.status_code(), 404);
    }
}

mod get_tenant {
    use super::*;

    #[tokio::test]
    async fn returns_200_when_tenant_exists() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let (tenant, owner) = seed_tenant_and_owner(&tenant_repo, &user_repo, "test-tenant", "password123");
        let tenant_id = tenant.id.inner();
        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        let token = mint_admin_token(&jwt, tenant_id, owner.id.inner(), "test-tenant");

        // Note: there is no GET /v1/tenants/:id route in the current router.
        // We verify that the seeded tenant's owner can hit a protected route,
        // confirming the tenant and JWT round-trip works.
        let resp = server
            .get("/v1/users")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        // Owner is the only user in this tenant
        assert!(body["data"].is_array());
        let users = body["data"].as_array().unwrap();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0]["email"], owner.email.as_str());
    }
}

mod auth_login {
    use super::*;

    #[tokio::test]
    async fn returns_200_with_tokens_on_valid_credentials() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        seed_tenant_and_owner(&tenant_repo, &user_repo, "login-test", "correct-password");

        let (server, _jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        let resp = server
            .post("/v1/auth/login")
            .json(&json!({
                "tenant_slug": "login-test",
                "email":       "owner@login-test.test",
                "password":    "correct-password"
            }))
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        assert!(
            body["data"]["access_token"].is_string(),
            "access_token must be present"
        );
        assert!(
            body["data"]["refresh_token"].is_string(),
            "refresh_token must be present"
        );
        assert_eq!(body["data"]["token_type"], "Bearer");
        assert!(body["data"]["expires_in"].is_number());
    }

    #[tokio::test]
    async fn returns_401_on_wrong_password() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        seed_tenant_and_owner(&tenant_repo, &user_repo, "pw-test", "correct-password");

        let (server, _jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        let resp = server
            .post("/v1/auth/login")
            .json(&json!({
                "tenant_slug": "pw-test",
                "email":       "owner@pw-test.test",
                "password":    "wrong-password"
            }))
            .await;

        assert_eq!(resp.status_code(), 401);
        let body: Value = resp.json();
        assert_eq!(body["error"]["code"], "UNAUTHORIZED");
    }

    #[tokio::test]
    async fn returns_401_on_unknown_email() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        seed_tenant_and_owner(&tenant_repo, &user_repo, "email-test", "password123");

        let (server, _jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        let resp = server
            .post("/v1/auth/login")
            .json(&json!({
                "tenant_slug": "email-test",
                "email":       "nobody@email-test.test",
                "password":    "password123"
            }))
            .await;

        // unknown email → user_repo returns None → AppError::Unauthorized
        assert_eq!(resp.status_code(), 401);
    }

    #[tokio::test]
    async fn returns_404_on_unknown_tenant_slug() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());
        let (server, _jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        let resp = server
            .post("/v1/auth/login")
            .json(&json!({
                "tenant_slug": "does-not-exist",
                "email":       "user@ghost.test",
                "password":    "irrelevant"
            }))
            .await;

        assert_eq!(resp.status_code(), 404);
        let body: Value = resp.json();
        assert_eq!(body["error"]["code"], "NOT_FOUND");
    }

    #[tokio::test]
    async fn returns_401_when_user_email_not_verified() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let tenant = Tenant::new(
            "Unverified Tenant".to_string(),
            "unverified-tenant".to_string(),
            "unverified@test.test".to_string(),
        );
        let password_hash = hash_password("password123").unwrap();
        // email_verified defaults to false in User::new
        let user = User::new(
            tenant.id.clone(),
            "unverified@test.test".to_string(),
            password_hash,
            "Unverified".to_string(),
            "User".to_string(),
            vec!["admin".to_string()],
        );
        assert!(!user.email_verified, "sanity check: email_verified starts false");

        tenant_repo.tenants.lock().unwrap().push(tenant);
        user_repo.users.lock().unwrap().push(user);

        let (server, _jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        let resp = server
            .post("/v1/auth/login")
            .json(&json!({
                "tenant_slug": "unverified-tenant",
                "email":       "unverified@test.test",
                "password":    "password123"
            }))
            .await;

        assert_eq!(resp.status_code(), 401);
    }
}

mod invite_user {
    use super::*;

    #[tokio::test]
    async fn returns_201_with_user_id_when_valid() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let (tenant, owner) =
            seed_tenant_and_owner(&tenant_repo, &user_repo, "invite-tenant", "password123");

        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        let token = mint_admin_token(&jwt, tenant.id.inner(), owner.id.inner(), "invite-tenant");

        let resp = server
            .post("/v1/users")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .json(&json!({
                "email":      "invited@invite-tenant.test",
                "first_name": "Invited",
                "last_name":  "User",
                "roles":      ["dispatcher"]
            }))
            .await;

        // invite_user handler returns Ok(Json(...)) → 200
        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        assert!(body["data"]["user_id"].is_string());
        assert_eq!(body["data"]["email"], "invited@invite-tenant.test");
    }

    #[tokio::test]
    async fn returns_422_when_tenant_does_not_exist_in_claims() {
        // If the JWT contains a tenant_id that is not in the repo, invite_user
        // returns NotFound, which maps to 404. But the tenant_service checks
        // if the tenant exists before proceeding.
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        // Mint a token for a tenant that doesn't exist in the repo
        let ghost_tenant_id = uuid::Uuid::new_v4();
        let ghost_user_id = uuid::Uuid::new_v4();
        let token = mint_admin_token(&jwt, ghost_tenant_id, ghost_user_id, "ghost-tenant");

        let resp = server
            .post("/v1/users")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .json(&json!({
                "email":      "user@ghost.test",
                "first_name": "Ghost",
                "last_name":  "User",
                "roles":      ["merchant"]
            }))
            .await;

        assert_eq!(resp.status_code(), 404);
        let body: Value = resp.json();
        assert_eq!(body["error"]["code"], "NOT_FOUND");
    }

    #[tokio::test]
    async fn returns_401_when_no_authorization_header() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());
        let (server, _jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        let resp = server
            .post("/v1/users")
            .json(&json!({
                "email":      "noop@test.test",
                "first_name": "No",
                "last_name":  "Auth",
                "roles":      ["merchant"]
            }))
            .await;

        assert_eq!(resp.status_code(), 401);
    }
}

/// An invite must never reach into an existing account. Before the fix a
/// re-invite re-hashed the password and rewrote the phone number of whatever
/// user held the email, so any caller with `users:invite` could take over any
/// account in their tenant (and the new password came back in the response).
mod invite_user_credentials {
    use super::*;

    struct Fixture {
        server: TestServer,
        token: String,
        tenant: Tenant,
        owner: User,
        user_repo: Arc<InMemoryUserRepository>,
        tenant_repo: Arc<InMemoryTenantRepository>,
    }

    fn fixture(slug: &str) -> Fixture {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let (tenant, owner) = seed_tenant_and_owner(&tenant_repo, &user_repo, slug, "password123");
        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::new(InMemoryApiKeyRepository::new()),
        );
        let token = mint_admin_token(&jwt, tenant.id.inner(), owner.id.inner(), slug);
        Fixture { server, token, tenant, owner, user_repo, tenant_repo }
    }

    async fn invite(f: &Fixture, body: Value) -> TestResponse {
        f.server
            .post("/v1/users")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {}", f.token).parse().unwrap(),
            )
            .json(&body)
            .await
    }

    fn stored(repo: &InMemoryUserRepository, id: &UserId) -> User {
        repo.users.lock().unwrap().iter().find(|u| &u.id == id).cloned().expect("user exists")
    }

    #[tokio::test]
    async fn response_never_carries_a_credential() {
        let f = fixture("cred-resp");
        let resp = invite(&f, json!({
            "email": "new@cred-resp.test", "first_name": "N", "last_name": "U",
            "roles": ["partner"]
        })).await;
        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        let data = body["data"].as_object().expect("data object");
        assert!(!data.contains_key("temp_password"), "response leaked a password: {body}");
        assert!(!body.to_string().to_lowercase().contains("password"), "{body}");
        assert!(data.contains_key("user_id") && data.contains_key("email"));
    }

    #[tokio::test]
    async fn a_new_invitee_cannot_sign_in_with_a_password() {
        // Invitees sign in via Firebase exchange / OTP. The stored hash is an
        // undisclosed random value, so the password route stays closed.
        let f = fixture("cred-new");
        let resp = invite(&f, json!({
            "email": "new@cred-new.test", "first_name": "N", "last_name": "U",
            "roles": ["partner"]
        })).await;
        assert_eq!(resp.status_code(), 200);
        let login = f.server.post("/v1/auth/login")
            .json(&json!({"tenant_slug": "cred-new", "email": "new@cred-new.test", "password": ""}))
            .await;
        assert_ne!(login.status_code(), 200);
    }

    #[tokio::test]
    async fn re_inviting_an_existing_user_leaves_credentials_and_phone_untouched() {
        let f = fixture("cred-reinv");
        let before = stored(&f.user_repo, &f.owner.id);
        let resp = invite(&f, json!({
            "email": f.owner.email, "first_name": "X", "last_name": "Y",
            "roles": ["admin"], "phone_number": "+639171234567"
        })).await;
        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        assert!(body["data"].get("temp_password").is_none());

        let after = stored(&f.user_repo, &f.owner.id);
        assert_eq!(after.password_hash, before.password_hash, "invite overwrote the password hash");
        assert_eq!(after.phone_number, before.phone_number, "invite rewrote the phone number");

        // The original password still works.
        let login = f.server.post("/v1/auth/login")
            .json(&json!({"tenant_slug": "cred-reinv", "email": f.owner.email, "password": "password123"}))
            .await;
        assert_eq!(login.status_code(), 200);
    }

    #[tokio::test]
    async fn an_empty_role_list_cannot_be_used_to_match_an_existing_user() {
        let f = fixture("cred-empty");
        let before = stored(&f.user_repo, &f.owner.id);
        let resp = invite(&f, json!({
            "email": f.owner.email, "first_name": "X", "last_name": "Y", "roles": []
        })).await;
        assert_ne!(resp.status_code(), 200);
        assert_eq!(stored(&f.user_repo, &f.owner.id).password_hash, before.password_hash);
    }

    #[tokio::test]
    async fn inviting_another_tenants_email_never_touches_that_users_account() {
        // Tenant A's owner exists. Tenant B's admin invites the same email.
        let f_a = fixture("cred-ten-a");
        let victim = stored(&f_a.user_repo, &f_a.owner.id);

        // Tenant B shares the SAME repos so a cross-tenant lookup would be possible.
        let (server, jwt) = build_test_server(
            Arc::clone(&f_a.tenant_repo),
            Arc::clone(&f_a.user_repo),
            Arc::new(InMemoryApiKeyRepository::new()),
        );
        let (tenant_b, owner_b) =
            seed_tenant_and_owner(&f_a.tenant_repo, &f_a.user_repo, "cred-ten-b", "password123");
        let token_b = mint_admin_token(&jwt, tenant_b.id.inner(), owner_b.id.inner(), "cred-ten-b");

        let resp = server.post("/v1/users")
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token_b}").parse().unwrap())
            .json(&json!({
                "email": victim.email, "first_name": "E", "last_name": "V",
                "roles": ["admin"], "phone_number": "+639990000000"
            }))
            .await;
        assert_eq!(resp.status_code(), 200);

        let after = stored(&f_a.user_repo, &victim.id);
        assert_eq!(after.password_hash, victim.password_hash);
        assert_eq!(after.phone_number, victim.phone_number);
        assert_eq!(after.tenant_id, f_a.tenant.id);

    }
}

mod list_users {
    use super::*;

    #[tokio::test]
    async fn returns_200_with_paginated_user_list() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let (tenant, owner) =
            seed_tenant_and_owner(&tenant_repo, &user_repo, "list-tenant", "password123");

        // Add a second user to this tenant
        let password_hash = hash_password("pw2").unwrap();
        let extra_user = User::new(
            tenant.id.clone(),
            "extra@list-tenant.test".to_string(),
            password_hash,
            "Extra".to_string(),
            "User".to_string(),
            vec!["merchant".to_string()],
        );
        user_repo.users.lock().unwrap().push(extra_user);

        // Add a user in a different tenant — should NOT appear in the response
        let other_tenant_id = TenantId::new();
        let other_user = User::new(
            other_tenant_id.clone(),
            "other@other.test".to_string(),
            hash_password("pw3").unwrap(),
            "Other".to_string(),
            "Tenant".to_string(),
            vec!["admin".to_string()],
        );
        user_repo.users.lock().unwrap().push(other_user);

        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );
        let token = mint_admin_token(&jwt, tenant.id.inner(), owner.id.inner(), "list-tenant");

        let resp = server
            .get("/v1/users")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        let users = body["data"].as_array().expect("data must be an array");
        assert_eq!(users.len(), 2, "only users for this tenant should be returned");
    }
}

mod api_keys {
    use super::*;

    #[tokio::test]
    async fn create_returns_201_with_key_id_and_raw_key() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let (tenant, owner) =
            seed_tenant_and_owner(&tenant_repo, &user_repo, "api-key-tenant", "password123");

        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );
        let token = mint_admin_token(&jwt, tenant.id.inner(), owner.id.inner(), "api-key-tenant");

        let resp = server
            .post("/v1/api-keys")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .json(&json!({
                "name":            "Shopify Integration",
                "scopes":          ["shipments:create", "shipments:read"],
                "expires_in_days": 365
            }))
            .await;

        // api_keys::create returns Ok(Json(...)) → 200
        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        assert!(body["data"]["key_id"].is_string(), "key_id must be a UUID string");
        let raw_key = body["data"]["raw_key"].as_str().expect("raw_key must be present");
        assert!(
            raw_key.starts_with("lsk_live_"),
            "raw_key must start with 'lsk_live_'"
        );
        let scopes = body["data"]["scopes"].as_array().expect("scopes must be an array");
        assert_eq!(scopes.len(), 2);
        assert!(body["data"]["expires_at"].is_string(), "expires_at must be set");
    }

    #[tokio::test]
    async fn create_sets_correct_scopes() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let (tenant, owner) =
            seed_tenant_and_owner(&tenant_repo, &user_repo, "scope-tenant", "password123");

        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );
        let token = mint_admin_token(&jwt, tenant.id.inner(), owner.id.inner(), "scope-tenant");

        let resp = server
            .post("/v1/api-keys")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .json(&json!({
                "name":   "Read-Only Key",
                "scopes": ["shipments:read", "shipments:cancel"]
            }))
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        let scopes: Vec<&str> = body["data"]["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(scopes.contains(&"shipments:read"));
        assert!(scopes.contains(&"shipments:cancel"));
        // expires_at should be None when not provided
        assert_eq!(body["data"]["expires_at"], Value::Null);
    }

    #[tokio::test]
    async fn raw_key_is_only_shown_once_and_stored_as_hash() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let (tenant, owner) =
            seed_tenant_and_owner(&tenant_repo, &user_repo, "hash-tenant", "password123");

        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );
        let token = mint_admin_token(&jwt, tenant.id.inner(), owner.id.inner(), "hash-tenant");

        let create_resp = server
            .post("/v1/api-keys")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .json(&json!({
                "name":   "Once Key",
                "scopes": ["shipments:read"]
            }))
            .await;

        assert_eq!(create_resp.status_code(), 200);
        let raw_key = create_resp.json::<Value>()["data"]["raw_key"]
            .as_str()
            .unwrap()
            .to_string();

        // Verify the stored record has a hash (not the raw key)
        let stored_keys = api_key_repo.keys.lock().unwrap();
        assert_eq!(stored_keys.len(), 1);
        assert_ne!(
            stored_keys[0].key_hash, raw_key,
            "stored hash must differ from the raw key"
        );
        assert!(!stored_keys[0].key_hash.contains("lsk_live_"), "hash must not contain the raw prefix");
    }

    #[tokio::test]
    async fn list_returns_keys_for_tenant_only() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let (tenant, owner) =
            seed_tenant_and_owner(&tenant_repo, &user_repo, "list-keys-tenant", "password123");

        // Seed a key for a different tenant — should not appear in the list
        let other_tenant_id = TenantId::new();
        let other_key = ApiKey {
            id:           ApiKeyId::new(),
            tenant_id:    other_tenant_id,
            name:         "Other Key".to_string(),
            key_hash:     "fakehash".to_string(),
            key_prefix:   "lsk_live_".to_string(),
            scopes:       vec![],
            is_active:    true,
            expires_at:   None,
            last_used_at: None,
            created_at:   chrono::Utc::now(),
            created_by:   None,
        };
        api_key_repo.keys.lock().unwrap().push(other_key);

        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );
        let token = mint_admin_token(&jwt, tenant.id.inner(), owner.id.inner(), "list-keys-tenant");

        let resp = server
            .get("/v1/api-keys")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .await;

        assert_eq!(resp.status_code(), 200);
        let body: Value = resp.json();
        let keys = body["data"].as_array().expect("data must be an array");
        assert_eq!(keys.len(), 0, "no keys for this tenant yet");
    }

    #[tokio::test]
    async fn revoke_returns_204() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        let (tenant, owner) =
            seed_tenant_and_owner(&tenant_repo, &user_repo, "revoke-tenant", "password123");

        let (server, jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );
        let token = mint_admin_token(&jwt, tenant.id.inner(), owner.id.inner(), "revoke-tenant");

        // Create a key first
        let create_resp = server
            .post("/v1/api-keys")
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .json(&json!({
                "name":   "To Revoke",
                "scopes": ["shipments:read"]
            }))
            .await;
        assert_eq!(create_resp.status_code(), 200);
        let key_id = create_resp.json::<Value>()["data"]["key_id"]
            .as_str()
            .unwrap()
            .to_string();

        // Now revoke it
        let revoke_resp = server
            .delete(&format!("/v1/api-keys/{key_id}"))
            .add_header(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            )
            .await;

        assert_eq!(revoke_resp.status_code(), 204);

        // Verify it is now inactive in the store
        let store = api_key_repo.keys.lock().unwrap();
        assert_eq!(store.len(), 1);
        assert!(!store[0].is_active, "revoked key must be inactive");
    }
}

mod token_refresh {
    use super::*;

    #[tokio::test]
    async fn returns_200_with_new_tokens_for_valid_refresh_token() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());

        seed_tenant_and_owner(&tenant_repo, &user_repo, "refresh-tenant", "refresh-password");

        let (server, _jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        // Login first to get a refresh token
        let login_resp = server
            .post("/v1/auth/login")
            .json(&json!({
                "tenant_slug": "refresh-tenant",
                "email":       "owner@refresh-tenant.test",
                "password":    "refresh-password"
            }))
            .await;
        assert_eq!(login_resp.status_code(), 200);
        let refresh_token = login_resp.json::<Value>()["data"]["refresh_token"]
            .as_str()
            .unwrap()
            .to_string();

        // Exchange for new tokens
        let refresh_resp = server
            .post("/v1/auth/refresh")
            .json(&json!({ "refresh_token": refresh_token }))
            .await;

        assert_eq!(refresh_resp.status_code(), 200);
        let body: Value = refresh_resp.json();
        assert!(body["data"]["access_token"].is_string());
        assert!(body["data"]["refresh_token"].is_string());
    }

    #[tokio::test]
    async fn returns_401_for_invalid_refresh_token() {
        let tenant_repo = Arc::new(InMemoryTenantRepository::new());
        let user_repo = Arc::new(InMemoryUserRepository::new());
        let api_key_repo = Arc::new(InMemoryApiKeyRepository::new());
        let (server, _jwt) = build_test_server(
            Arc::clone(&tenant_repo),
            Arc::clone(&user_repo),
            Arc::clone(&api_key_repo),
        );

        let resp = server
            .post("/v1/auth/refresh")
            .json(&json!({ "refresh_token": "not.a.valid.jwt.token" }))
            .await;

        assert_eq!(resp.status_code(), 401);
    }
}

mod sign_out {
    use super::*;
    use logisticos_auth::claims::RefreshClaims;
    use std::time::{Duration, Instant};

    const PASSWORD: &str = "sign-out-password";

    /// Skipped locally when REDIS_URL is unset; fatal in CI.
    fn redis_url() -> Option<String> {
        let url = std::env::var("REDIS_URL").ok();
        assert!(
            url.is_some() || std::env::var("CI").is_err(),
            "REDIS_URL is unset while CI is set; these tests must not be skipped here."
        );
        if url.is_none() {
            eprintln!("skipping: REDIS_URL not set (this is fatal when CI is set)");
        }
        url
    }

    struct World {
        server:  TestClient,
        jwt:     Arc<JwtService>,
        tenants: Arc<InMemoryTenantRepository>,
        users:   Arc<InMemoryUserRepository>,
    }

    fn world_with(redis: &str, members: Arc<dyn PartnerMembershipRepository>) -> World {
        let tenants = Arc::new(InMemoryTenantRepository::new());
        let users = Arc::new(InMemoryUserRepository::new());
        let (server, jwt) = build_test_server_on(
            redis, tenants.clone(), users.clone(), Arc::new(InMemoryApiKeyRepository::new()), members,
        );
        World { server, jwt, tenants, users }
    }

    fn world(redis: &str) -> World {
        world_with(redis, Arc::new(NoPartnerMembershipRepository))
    }

    impl World {
        /// A new tenant and its owner. Unique per test: the Redis is shared.
        fn owner(&self) -> (String, User) {
            let slug = format!("so-{}", uuid::Uuid::new_v4().simple());
            let (_, user) = seed_tenant_and_owner(&self.tenants, &self.users, &slug, PASSWORD);
            (slug, user)
        }

        async fn sign_in(&self, slug: &str) -> String {
            let r = self.server.post("/v1/auth/login").json(&json!({
                "tenant_slug": slug,
                "email":       format!("owner@{slug}.test"),
                "password":    PASSWORD,
            })).await;
            assert_eq!(r.status_code(), 200);
            refresh_token_of(&r)
        }

        async fn refresh(&self, token: &str) -> TestResponse {
            self.server.post("/v1/auth/refresh").json(&json!({ "refresh_token": token })).await
        }

        /// The successor of a token that must still work.
        async fn renew(&self, token: &str) -> String {
            let r = self.refresh(token).await;
            assert_eq!(r.status_code(), 200, "the sign-in should still be live");
            refresh_token_of(&r)
        }

        async fn logout(&self, token: &str) -> StatusCode {
            self.server.post("/v1/auth/logout").json(&json!({ "refresh_token": token })).await.status_code()
        }

        /// A token of the shape issued before `sid` existed.
        fn old_token(&self, user: &User) -> String {
            let mut claims = RefreshClaims::new(user.id.inner(), user.tenant_id.inner(), 3600);
            claims.sid = None;
            self.jwt.issue_refresh_token(claims).expect("token")
        }
    }

    fn refresh_token_of(r: &TestResponse) -> String {
        r.json::<Value>()["data"]["refresh_token"].as_str().expect("refresh token").to_owned()
    }

    #[tokio::test]
    async fn no_token_of_the_sign_in_refreshes_after_logout() {
        let Some(redis) = redis_url() else { return };
        let w = world(&redis);
        let (slug, _) = w.owner();
        let first = w.sign_in(&slug).await;
        let second = w.renew(&first).await;
        let third = w.renew(&second).await;

        assert_eq!(w.logout(&second).await, StatusCode::NO_CONTENT);

        for (name, token) in [("the one signed out", &second), ("an earlier one", &first), ("a later one", &third)] {
            assert_eq!(w.refresh(token).await.status_code(), 401, "{name}");
        }
        assert_eq!(w.logout(&second).await, StatusCode::NO_CONTENT, "signing out twice");
    }

    #[tokio::test]
    async fn an_access_token_does_not_renew_a_sign_in() {
        let Some(redis) = redis_url() else { return };
        let w = world(&redis);
        let (slug, _) = w.owner();
        let renewed = w.refresh(&w.sign_in(&slug).await).await;
        let access = renewed.json::<Value>()["data"]["access_token"].as_str().expect("access token").to_owned();

        assert_eq!(w.refresh(&access).await.status_code(), 401);
    }

    #[tokio::test]
    async fn other_sign_ins_and_other_users_are_untouched() {
        let Some(redis) = redis_url() else { return };
        let w = world(&redis);
        let (slug, _) = w.owner();
        let (other_slug, _) = w.owner();
        let phone = w.sign_in(&slug).await;
        let laptop = w.sign_in(&slug).await;
        let someone_else = w.sign_in(&other_slug).await;

        assert_eq!(w.logout(&phone).await, StatusCode::NO_CONTENT);

        w.renew(&laptop).await;
        w.renew(&someone_else).await;
    }

    #[tokio::test]
    async fn a_token_without_sid_refreshes_and_logout_ends_it_and_its_successor() {
        let Some(redis) = redis_url() else { return };
        let w = world(&redis);
        let (_, user) = w.owner();

        for sign_out_with_successor in [false, true] {
            let old = w.old_token(&user);
            let next = w.renew(&old).await;
            let used = if sign_out_with_successor { &next } else { &old };
            assert_eq!(w.logout(used).await, StatusCode::NO_CONTENT);
            assert_eq!(w.refresh(&old).await.status_code(), 401, "old, {sign_out_with_successor}");
            assert_eq!(w.refresh(&next).await.status_code(), 401, "successor, {sign_out_with_successor}");
        }
    }

    #[tokio::test]
    async fn the_ended_session_is_remembered_as_long_as_any_of_its_tokens_could_live() {
        let Some(redis) = redis_url() else { return };
        let w = world(&redis);
        let (_, user) = w.owner();
        // Ten minutes left on this token; a later one of the same sign-in may have a day.
        let claims = RefreshClaims::new(user.id.inner(), user.tenant_id.inner(), 600);
        let key = format!("identity:revoked_session:{}", claims.session_id());
        let token = w.jwt.issue_refresh_token(claims).expect("token");

        assert_eq!(w.logout(&token).await, StatusCode::NO_CONTENT);

        let client = redis::Client::open(redis.as_str()).expect("redis url");
        let mut conn = client.get_multiplexed_async_connection().await.expect("redis");
        let ttl: i64 = redis::cmd("TTL").arg(&key).query_async(&mut conn).await.expect("ttl");
        let longest = 86_400 + JwtService::CLOCK_SKEW_LEEWAY_SECS as i64;
        assert!((longest - 30..=longest).contains(&ttl), "ttl {ttl}, expected about {longest}");
    }

    /// Signs out from inside a refresh: the partner lookup runs after the
    /// refresh has already found the session live.
    #[derive(Default)]
    struct SignOutMidRefresh(Mutex<Option<(TestClient, String)>>);

    #[async_trait]
    impl PartnerMembershipRepository for SignOutMidRefresh {
        async fn binding(&self, _t: uuid::Uuid, _u: uuid::Uuid) -> anyhow::Result<PartnerBinding> {
            let pending = self.0.lock().unwrap().take();
            if let Some((server, token)) = pending {
                let r = server.post("/v1/auth/logout").json(&json!({ "refresh_token": token })).await;
                assert_eq!(r.status_code(), StatusCode::NO_CONTENT);
            }
            Ok(PartnerBinding::Unbound)
        }
        async fn find_active(&self, _t: uuid::Uuid, _u: uuid::Uuid) -> anyhow::Result<Option<PartnerMembership>> {
            Ok(None)
        }
        async fn upsert_active(&self, _new: &NewPartnerMembership) -> anyhow::Result<UpsertOutcome> {
            anyhow::bail!("not used here")
        }
    }

    #[tokio::test]
    async fn a_logout_that_lands_during_a_refresh_wins() {
        let Some(redis) = redis_url() else { return };
        let members = Arc::new(SignOutMidRefresh::default());
        let w = world_with(&redis, members.clone());
        let (slug, _) = w.owner();
        let token = w.sign_in(&slug).await;
        *members.0.lock().unwrap() = Some((world(&redis).server, token.clone()));

        assert_eq!(w.refresh(&token).await.status_code(), 401);
        assert!(members.0.lock().unwrap().is_none(), "the logout ran");
    }

    #[tokio::test]
    async fn a_password_reset_ends_earlier_sign_ins_and_no_others() {
        // None of this needs Redis, so it runs everywhere.
        let w = world("redis://127.0.0.1:9999");
        let (slug, user) = w.owner();
        let (_, someone_else) = w.owner();
        // Issued a minute ago: `iat` has whole seconds.
        let token_of = |user: &User| {
            let mut claims = RefreshClaims::new(user.id.inner(), user.tenant_id.inner(), 3600);
            claims.iat -= 60;
            w.jwt.issue_refresh_token(claims).expect("token")
        };
        let (phone, laptop) = (token_of(&user), token_of(&user));
        let theirs = token_of(&someone_else);
        w.renew(&phone).await;

        // Stands in for `reset_password`, which needs a database for its token.
        // Dated back so the sign-in below is clearly after it.
        w.users.end_sessions_before(&user.id, chrono::Utc::now() - chrono::Duration::seconds(10));

        for (device, token) in [("phone", &phone), ("laptop", &laptop)] {
            assert_eq!(w.refresh(token).await.status_code(), 401, "{device}");
        }
        w.renew(&theirs).await;
        let again = w.sign_in(&slug).await;
        w.renew(&again).await;
    }

    #[tokio::test]
    async fn a_token_that_cannot_be_used_gets_the_same_204() {
        let Some(redis) = redis_url() else { return };
        let w = world(&redis);
        let (_, user) = w.owner();
        let expired = w.jwt
            .issue_refresh_token(RefreshClaims::new(user.id.inner(), user.tenant_id.inner(), -600))
            .expect("token");

        for token in ["not.a.token", "", expired.as_str()] {
            assert_eq!(w.logout(token).await, StatusCode::NO_CONTENT, "{token:?}");
        }
    }

    /// Redis refusing connections, and Redis accepting them and never answering.
    #[tokio::test]
    async fn without_redis_refresh_still_works_and_logout_says_it_did_not_happen() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let silent_url = format!("redis://{}", silent.local_addr().expect("addr"));

        for redis in ["redis://127.0.0.1:9999", silent_url.as_str()] {
            let w = world(redis);
            let (_, user) = w.owner();
            let token = w.old_token(&user);

            let started = Instant::now();
            let next = w.renew(&token).await;
            assert!(started.elapsed() < Duration::from_secs(5), "refresh hung on {redis}");
            let exp = |t: &str| w.jwt.validate_refresh_token(t).expect("refresh token").claims.exp;
            assert_eq!(exp(&next), exp(&token), "an unchecked refresh must not extend the sign-in");

            let started = Instant::now();
            assert_eq!(w.logout(&token).await, StatusCode::SERVICE_UNAVAILABLE, "{redis}");
            assert!(started.elapsed() < Duration::from_secs(5), "logout hung on {redis}");

            assert_eq!(w.logout("garbage").await, StatusCode::NO_CONTENT, "{redis}");
        }
    }
}

mod link_partner_member {
    use super::*;

    const SECRET: &str = "test-internal-secret";

    /// One active membership per user, like the real table.
    #[derive(Default)]
    struct Members(Mutex<Vec<NewPartnerMembership>>);

    #[async_trait]
    impl PartnerMembershipRepository for Members {
        async fn binding(&self, _t: uuid::Uuid, _u: uuid::Uuid) -> anyhow::Result<PartnerBinding> {
            Ok(PartnerBinding::Unbound)
        }
        async fn find_active(&self, _t: uuid::Uuid, _u: uuid::Uuid) -> anyhow::Result<Option<PartnerMembership>> {
            Ok(None)
        }
        async fn upsert_active(&self, new: &NewPartnerMembership) -> anyhow::Result<UpsertOutcome> {
            let mut rows = self.0.lock().unwrap();
            match rows.iter().find(|m| m.user_id == new.user_id) {
                Some(m) if m.carrier_id != new.carrier_id => return Ok(UpsertOutcome::ConflictsWith(m.carrier_id)),
                Some(_) => {}
                None => rows.push(new.clone()),
            }
            Ok(UpsertOutcome::Active(PartnerMembership {
                id: uuid::Uuid::new_v4(), tenant_id: new.tenant_id, user_id: new.user_id,
                carrier_id: new.carrier_id, role: new.role.clone(), status: "active".into(),
                created_at: chrono::Utc::now(),
            }))
        }
    }

    struct World {
        server: TestClient,
        members: Arc<Members>,
        tenant: uuid::Uuid,
        user: uuid::Uuid,
    }

    fn world(roles: &[&str]) -> World {
        std::env::set_var("LOGISTICOS_INTERNAL_SECRET", SECRET);
        let tenant = uuid::Uuid::new_v4();
        let user = User::new(
            TenantId::from_uuid(tenant), "p@carrier.test".into(), "x".into(), "P".into(), "U".into(),
            roles.iter().map(|r| r.to_string()).collect(),
        );
        let user_id = user.id.inner();
        let members = Arc::new(Members::default());
        let (server, _) = build_test_server_with_members(
            Arc::new(InMemoryTenantRepository::new()),
            Arc::new(InMemoryUserRepository::with(vec![user])),
            Arc::new(InMemoryApiKeyRepository::new()),
            members.clone(),
        );
        World { server, members, tenant, user: user_id }
    }

    async fn link(w: &World, tenant: uuid::Uuid, carrier: uuid::Uuid, role: &str) -> TestResponse {
        w.server
            .post("/v1/internal/partner-memberships")
            .add_header(
                axum::http::HeaderName::from_static("x-internal-secret"),
                axum::http::HeaderValue::from_static(SECRET),
            )
            .json(&json!({ "tenant_id": tenant, "user_id": w.user, "carrier_id": carrier, "role": role }))
            .await
    }

    #[tokio::test]
    async fn links_a_partner_user_and_repeats_harmlessly() {
        let w = world(&["partner"]);
        let carrier = uuid::Uuid::new_v4();
        for _ in 0..2 {
            assert_eq!(link(&w, w.tenant, carrier, "partner").await.status_code(), 200);
        }
        assert_eq!(w.members.0.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn another_tenants_user_is_not_found() {
        let w = world(&["partner"]);
        let resp = link(&w, uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), "partner").await;
        assert_eq!(resp.status_code(), 404);
        assert!(w.members.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_user_without_the_partner_role_cannot_be_linked_as_a_partner() {
        for roles in [vec!["driver"], vec!["store_clerk"], vec![]] {
            let w = world(&roles);
            let resp = link(&w, w.tenant, uuid::Uuid::new_v4(), "partner").await;
            assert_eq!(resp.status_code(), 409, "{roles:?}");
            assert!(w.members.0.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn riders_and_store_staff_keep_their_own_labels() {
        let w = world(&["driver"]);
        let resp = link(&w, w.tenant, uuid::Uuid::new_v4(), "store_rider").await;
        assert_eq!(resp.status_code(), 200);
    }

    #[tokio::test]
    async fn a_user_linked_to_another_carrier_is_not_moved() {
        let w = world(&["partner"]);
        let first = uuid::Uuid::new_v4();
        link(&w, w.tenant, first, "partner").await;
        let resp = link(&w, w.tenant, uuid::Uuid::new_v4(), "partner").await;
        assert_eq!(resp.status_code(), 409);
        assert_eq!(w.members.0.lock().unwrap()[0].carrier_id, first);
    }
}

// ============================================================================
// Invitation routes. The storage rules are tested against Postgres in
// tests/invitations_db.rs; this fake only stores.
// ============================================================================

mod invitations {
    use super::*;
    use logisticos_identity::domain::{
        entities::{Invitation, InvitationState},
        repositories::{AcceptOutcome, CreateOutcome, InvitationRepository},
    };

    const SECRET: &str = "test-internal-secret";

    #[derive(Default)]
    pub struct InMemoryInvitations {
        rows: Mutex<Vec<Invitation>>,
        taken: Mutex<Vec<String>>,
    }

    fn pending(i: &Invitation) -> bool {
        i.accepted_at.is_none() && i.cancelled_at.is_none()
    }

    #[async_trait]
    impl InvitationRepository for InMemoryInvitations {
        async fn create(&self, new: &Invitation) -> anyhow::Result<CreateOutcome> {
            if self.taken.lock().unwrap().contains(&new.email) {
                return Ok(CreateOutcome::EmailTaken);
            }
            let mut rows = self.rows.lock().unwrap();
            if rows.iter().any(|i| pending(i) && i.tenant_id == new.tenant_id && i.email == new.email) {
                return Ok(CreateOutcome::AlreadyInvited);
            }
            rows.push(new.clone());
            Ok(CreateOutcome::Created)
        }
        async fn find(&self, tenant_id: uuid::Uuid, id: uuid::Uuid) -> anyhow::Result<Option<Invitation>> {
            Ok(self.rows.lock().unwrap().iter().find(|i| i.id == id && i.tenant_id == tenant_id).cloned())
        }
        async fn find_by_id(&self, id: uuid::Uuid) -> anyhow::Result<Option<Invitation>> {
            Ok(self.rows.lock().unwrap().iter().find(|i| i.id == id).cloned())
        }
        async fn find_by_token_hash(&self, hash: &str) -> anyhow::Result<Option<Invitation>> {
            Ok(self.rows.lock().unwrap().iter().find(|i| i.token_hash == hash).cloned())
        }
        async fn list_open(&self, tenant_id: uuid::Uuid, vendor: bool) -> anyhow::Result<Vec<Invitation>> {
            Ok(self.rows.lock().unwrap().iter()
                .filter(|i| pending(i) && i.tenant_id == tenant_id && (i.role == "vendor") == vendor)
                .cloned().collect())
        }
        async fn open_for_email(&self, email: &str) -> anyhow::Result<Vec<Invitation>> {
            Ok(self.rows.lock().unwrap().iter()
                .filter(|i| i.email == email && i.state(chrono::Utc::now()) == InvitationState::Open)
                .cloned().collect())
        }
        async fn renew(
            &self, tenant_id: uuid::Uuid, id: uuid::Uuid, hash: &str, expires_at: chrono::DateTime<chrono::Utc>,
        ) -> anyhow::Result<Option<Invitation>> {
            let mut rows = self.rows.lock().unwrap();
            Ok(rows.iter_mut().find(|i| pending(i) && i.id == id && i.tenant_id == tenant_id).map(|i| {
                i.token_hash = hash.to_owned();
                i.expires_at = expires_at;
                i.clone()
            }))
        }
        async fn cancel(&self, tenant_id: uuid::Uuid, id: uuid::Uuid) -> anyhow::Result<bool> {
            let mut rows = self.rows.lock().unwrap();
            Ok(rows.iter_mut().find(|i| pending(i) && i.id == id && i.tenant_id == tenant_id)
                .map(|i| i.cancelled_at = Some(chrono::Utc::now()))
                .is_some())
        }
        async fn accept(&self, _id: uuid::Uuid, _email: &str, _user: &User, _identity: &AuthIdentity) -> anyhow::Result<AcceptOutcome> {
            anyhow::bail!("not used by the integration suite")
        }
    }

    struct World {
        server: TestClient,
        jwt: Arc<JwtService>,
        rows: Arc<InMemoryInvitations>,
        tenants: Arc<InMemoryTenantRepository>,
        a: Tenant,
        b: Tenant,
    }

    fn world() -> World {
        std::env::set_var("LOGISTICOS_INTERNAL_SECRET", SECRET);
        let tenants = Arc::new(InMemoryTenantRepository::new());
        let a = Tenant::new("Acme".into(), "inv-a".into(), "o@a.test".into());
        let b = Tenant::new("Beta".into(), "inv-b".into(), "o@b.test".into());
        tenants.tenants.lock().unwrap().extend([a.clone(), b.clone()]);
        let rows = Arc::new(InMemoryInvitations::default());
        let (server, jwt) = build_app(
            "redis://127.0.0.1:9999",
            tenants.clone(),
            Arc::new(InMemoryUserRepository::new()),
            Arc::new(InMemoryApiKeyRepository::new()),
            Arc::new(NoPartnerMembershipRepository),
            rows.clone(),
            Default::default(),
        );
        World { server, jwt, rows, tenants, a, b }
    }

    fn token_with(w: &World, tenant: &Tenant, permissions: &[&str]) -> String {
        let claims = Claims::new(
            uuid::Uuid::new_v4(), tenant.id.inner(), tenant.slug.clone(), "starter".into(),
            "boss@test.local".into(), vec![], permissions.iter().map(|p| p.to_string()).collect(), 3600,
        );
        w.jwt.issue_access_token(claims).expect("token")
    }

    fn admin(w: &World, tenant: &Tenant) -> String {
        token_with(w, tenant, &["users:manage", "vendors:manage"])
    }

    fn bearer(request: RequestBuilder, token: &str) -> RequestBuilder {
        request.add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
    }

    async fn invite(w: &World, token: &str, email: &str, role: &str) -> TestResponse {
        bearer(w.server.post("/v1/invitations"), token)
            .json(&json!({ "email": email, "role": role, "store_name": "Corner Shop" }))
            .await
    }

    async fn internal(w: &World, path: &str, body: Value) -> TestResponse {
        w.server
            .post(path)
            .add_header(
                axum::http::HeaderName::from_static("x-internal-secret"),
                axum::http::HeaderValue::from_static(SECRET),
            )
            .json(&body)
            .await
    }

    async fn preview(w: &World, token: &Value) -> TestResponse {
        internal(w, "/v1/internal/invitations/preview", json!({ "token": token })).await
    }

    #[tokio::test]
    async fn a_new_invitation_returns_its_link_token_and_can_be_previewed() {
        let w = world();
        let t = admin(&w, &w.a);
        let r = invite(&w, &t, " Jo.Smith@Example.test ", "dispatcher").await;
        assert_eq!(r.status_code(), 201);
        let body: Value = r.json();
        let inv = &body["data"]["invitation"];
        assert_eq!(inv["email"], "jo.smith@example.test");
        assert_eq!(inv["state"], "open");
        assert!(inv.get("token_hash").is_none());
        assert_eq!(inv["store_name"], Value::Null);
        let token = &body["data"]["token"];
        assert_eq!(token.as_str().unwrap().len(), 43);
        assert_ne!(w.rows.rows.lock().unwrap()[0].token_hash, token.as_str().unwrap());

        let p: Value = preview(&w, token).await.json();
        assert_eq!(p["data"], json!({
            "id": inv["id"], "company": "Acme", "role": "dispatcher",
            "email_hint": "j***@example.test", "store_name": null, "state": "open"
        }));
        assert_eq!(preview(&w, &json!("nope")).await.status_code(), 404);
    }

    #[tokio::test]
    async fn the_internal_routes_need_the_shared_secret() {
        let w = world();
        for path in ["/v1/internal/invitations/preview", "/v1/internal/invitations/for-email"] {
            let r = w.server.post(path).json(&json!({ "token": "x", "email": "a@b.test" })).await;
            assert_eq!(r.status_code(), 401, "{path}");
        }
    }

    #[tokio::test]
    async fn a_role_that_cannot_be_invited_is_a_400() {
        let w = world();
        let t = admin(&w, &w.a);
        for role in ["admin", "merchant", "merchant_owner", "driver", "partner", "store_manager", "customer", ""] {
            let r = invite(&w, &t, "x@example.test", role).await;
            assert_eq!(r.status_code(), 400, "{role}");
        }
        assert!(w.rows.rows.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn vendors_and_staff_each_need_their_own_permission() {
        let w = world();
        let staff = token_with(&w, &w.a, &["users:manage"]);
        let vendors = token_with(&w, &w.a, &["vendors:manage"]);
        let neither = token_with(&w, &w.a, &["shipments:read"]);
        assert_eq!(invite(&w, &staff, "v@example.test", "vendor").await.status_code(), 403);
        assert_eq!(invite(&w, &vendors, "s@example.test", "finance").await.status_code(), 403);
        assert_eq!(invite(&w, &neither, "s@example.test", "nonsense").await.status_code(), 403);

        let v: Value = invite(&w, &vendors, "v@example.test", "vendor").await.json();
        assert_eq!(v["data"]["invitation"]["store_name"], "Corner Shop");
        let id = v["data"]["invitation"]["id"].as_str().unwrap().to_owned();
        for path in ["/v1/invitations?kind=vendor"] {
            assert_eq!(bearer(w.server.get(path), &staff).await.status_code(), 403);
            assert_eq!(bearer(w.server.get(path), &vendors).await.status_code(), 200);
        }
        assert_eq!(bearer(w.server.get("/v1/invitations?kind=staff"), &vendors).await.status_code(), 403);
        for token in [&staff, &neither] {
            let r = bearer(w.server.post(&format!("/v1/invitations/{id}/renew")), token).await;
            assert_eq!(r.status_code(), 403);
            let r = bearer(w.server.delete(&format!("/v1/invitations/{id}")), token).await;
            assert_eq!(r.status_code(), 403);
        }
    }

    #[tokio::test]
    async fn the_list_is_per_kind_and_per_company_and_carries_no_token() {
        let w = world();
        let t = admin(&w, &w.a);
        invite(&w, &t, "s@example.test", "readonly").await;
        invite(&w, &t, "v@example.test", "vendor").await;
        invite(&w, &admin(&w, &w.b), "other@example.test", "readonly").await;
        for (path, want) in [("/v1/invitations", "s@example.test"), ("/v1/invitations?kind=vendor", "v@example.test")] {
            let body: Value = bearer(w.server.get(path), &t).await.json();
            let list = body["data"].as_array().expect("list");
            assert_eq!(list.len(), 1, "{path}");
            assert_eq!(list[0]["email"], want);
            assert!(!body.to_string().contains("token"), "{body}");
        }
    }

    #[tokio::test]
    async fn renewing_replaces_the_link_and_cancelling_ends_it() {
        let w = world();
        let t = admin(&w, &w.a);
        let made: Value = invite(&w, &t, "s@example.test", "hub_scanner").await.json();
        let (id, old) = (made["data"]["invitation"]["id"].as_str().unwrap().to_owned(), made["data"]["token"].clone());

        let stranger = admin(&w, &w.b);
        let renew = format!("/v1/invitations/{id}/renew");
        let one = format!("/v1/invitations/{id}");
        assert_eq!(bearer(w.server.post(&renew), &stranger).await.status_code(), 404);
        assert_eq!(bearer(w.server.delete(&one), &stranger).await.status_code(), 404);

        let r = bearer(w.server.post(&renew), &t).await;
        assert_eq!(r.status_code(), 200);
        let new: Value = r.json();
        assert_eq!(preview(&w, &old).await.status_code(), 404);
        assert_eq!(preview(&w, &new["data"]["token"]).await.status_code(), 200);

        assert_eq!(bearer(w.server.delete(&one), &t).await.status_code(), 204);
        assert_eq!(bearer(w.server.delete(&one), &t).await.status_code(), 404);
        assert_eq!(bearer(w.server.post(&renew), &t).await.status_code(), 404);
        let p: Value = preview(&w, &new["data"]["token"]).await.json();
        assert_eq!(p["data"]["state"], "cancelled");
    }

    #[tokio::test]
    async fn refusals_are_conflicts_in_words() {
        let w = world();
        let t = admin(&w, &w.a);
        w.rows.taken.lock().unwrap().push("held@example.test".into());
        let r = invite(&w, &t, "held@example.test", "finance").await;
        assert_eq!(r.status_code(), 409);
        let body: Value = r.json();
        assert!(body["error"]["message"].as_str().unwrap()
            .contains("This email address is already in use. Use a different one."));

        assert_eq!(invite(&w, &t, "twice@example.test", "finance").await.status_code(), 201);
        let r = invite(&w, &t, "Twice@example.test", "readonly").await;
        assert_eq!(r.status_code(), 409);
        let body: Value = r.json();
        assert!(body["error"]["message"].as_str().unwrap().contains("already invited"));
    }

    #[tokio::test]
    async fn a_company_closed_either_way_invites_nobody() {
        for (is_active, status) in [(false, TenantStatus::Active), (true, TenantStatus::Suspended)] {
            let w = world();
            let t = admin(&w, &w.a);
            assert_eq!(invite(&w, &t, "early@example.test", "finance").await.status_code(), 201);
            {
                let mut tenants = w.tenants.tenants.lock().unwrap();
                (tenants[0].is_active, tenants[0].status) = (is_active, status);
            }

            assert_eq!(invite(&w, &t, "late@example.test", "finance").await.status_code(), 422, "{status:?}");
            let inviter = token_with(&w, &w.a, &["users:invite"]);
            let r = bearer(w.server.post("/v1/users"), &inviter)
                .json(&json!({
                    "email": "u@example.test", "first_name": "F", "last_name": "L", "roles": ["finance"],
                }))
                .await;
            assert_eq!(r.status_code(), 422, "{status:?}");
            let r = internal(&w, "/v1/internal/invitations/for-email", json!({ "email": "early@example.test" })).await;
            assert_eq!(r.json::<Value>()["data"], json!([]), "{status:?}");
        }
    }

    #[tokio::test]
    async fn open_invitations_are_found_by_address() {
        let w = world();
        let made: Value = invite(&w, &admin(&w, &w.a), "me@example.test", "tenant_admin").await.json();
        invite(&w, &admin(&w, &w.b), "me@example.test", "vendor").await;
        let r = internal(&w, "/v1/internal/invitations/for-email", json!({ "email": " ME@example.test " })).await;
        assert_eq!(r.status_code(), 200);
        let body: Value = r.json();
        let list = body["data"].as_array().expect("list");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], json!({ "id": made["data"]["invitation"]["id"], "company": "Acme", "role": "tenant_admin" }));
        assert_eq!(list[1]["company"], "Beta");
    }
}

// ── Sign-in through the identity provider, and vendor sign-up ───────────────

mod exchange {
    use super::*;
    use logisticos_auth::rbac::default_permissions_for_role;
    use logisticos_errors::AppError;
    use logisticos_identity::application::commands::{ExchangeFirebaseCommand, ExchangeFirebaseResult};
    use logisticos_identity::domain::entities::Invitation;
    use logisticos_identity::domain::repositories::InvitationRepository;

    const SECRET: &str = "test-internal-secret";

    #[derive(Default)]
    struct Identities(Mutex<Vec<AuthIdentity>>);

    #[async_trait]
    impl AuthIdentityRepository for Identities {
        async fn find_by_provider_subject(&self, provider: AuthProvider, subject: &str) -> anyhow::Result<Option<AuthIdentity>> {
            Ok(self.0.lock().unwrap().iter().find(|i| i.provider == provider && i.provider_subject == subject).cloned())
        }
        async fn list_for_user(&self, user_id: &UserId) -> anyhow::Result<Vec<AuthIdentity>> {
            Ok(self.0.lock().unwrap().iter().filter(|i| &i.user_id == user_id).cloned().collect())
        }
        async fn insert(&self, identity: &AuthIdentity) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(identity.clone());
            Ok(())
        }
    }

    struct World {
        auth: AuthService,
        tenants: Arc<InMemoryTenantRepository>,
        users: Arc<InMemoryUserRepository>,
        identities: Arc<Identities>,
        invitations: Arc<invitations::InMemoryInvitations>,
        jwt: Arc<JwtService>,
        company: Tenant,
    }

    fn world() -> World {
        let company = Tenant::new("Acme".into(), "ex-acme".into(), "o@acme.test".into());
        let tenants = Arc::new(InMemoryTenantRepository::with(vec![company.clone()]));
        let users = Arc::new(InMemoryUserRepository::new());
        let identities = Arc::new(Identities::default());
        let invitations = Arc::new(invitations::InMemoryInvitations::default());
        let jwt = Arc::new(JwtService::new("test-secret-key-for-integration-tests", 3600, 86400));
        // An in-process broker, so publishing does not wait out a timeout.
        let cluster = Box::leak(Box::new(rdkafka::mocking::MockCluster::new(1).expect("mock broker")));
        let kafka = Arc::new(logisticos_events::producer::KafkaProducer::new(&cluster.bootstrap_servers()).expect("producer"));
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://test:test@localhost/test_identity").expect("lazy pool");
        let auth = AuthService::new(
            tenants.clone(),
            users.clone(),
            identities.clone(),
            Arc::new(EmptyPricingFeatureRepository),
            Arc::new(NoPartnerMembershipRepository),
            jwt.clone(),
            Arc::new(PgPasswordResetTokenRepository::new(pool.clone())),
            Arc::new(PgEmailVerificationTokenRepository::new(pool.clone())),
            Arc::new(RedisCache::new("redis://127.0.0.1:9999").expect("lazy redis")),
            Arc::new(LogEmailAdapter),
            "http://localhost".into(),
            kafka,
            Arc::new(InvitationService::new(
                invitations.clone(),
                tenants.clone(),
                Arc::new(PgAuditLogRepository::new(pool)),
            )),
        );
        World { auth, tenants, users, identities, invitations, jwt, company }
    }

    fn command(uid: &str, email: &str, role: &str) -> ExchangeFirebaseCommand {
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

    fn apply(uid: &str, email: &str, slug: &str) -> ExchangeFirebaseCommand {
        ExchangeFirebaseCommand { vendor_company: Some(slug.into()), ..command(uid, email, "merchant") }
    }

    fn refused(r: Result<ExchangeFirebaseResult, AppError>, reason: &str) {
        match r {
            Err(AppError::Forbidden { resource }) => assert_eq!(resource, reason),
            other => panic!("expected Forbidden {reason}, got {:?}", other.map(|r| r.user.roles)),
        }
    }

    impl World {
        fn user(&self, email: &str, roles: &[&str]) -> User {
            let mut user = User::new(
                self.company.id.clone(), email.into(), String::new(), "F".into(), "L".into(),
                roles.iter().map(|r| r.to_string()).collect(),
            );
            user.email_verified = true;
            self.users.users.lock().unwrap().push(user.clone());
            user
        }

        fn link(&self, user: &User, uid: &str) {
            self.identities.0.lock().unwrap().push(AuthIdentity::new(
                user.id.clone(), AuthProvider::Firebase, uid.into(), user.email.clone(),
            ));
        }

        async fn invite(&self, email: &str) {
            let now = chrono::Utc::now();
            self.invitations.create(&Invitation {
                id: uuid::Uuid::new_v4(), tenant_id: self.company.id.inner(), email: email.into(),
                role: "finance".into(), first_name: String::new(), last_name: String::new(),
                phone: None, store_name: None, token_hash: "h".into(), invited_by: uuid::Uuid::new_v4(),
                expires_at: now + chrono::Duration::days(1), accepted_at: None, accepted_by: None,
                cancelled_at: None, created_at: now, by_platform: false, void: false,
            }).await.expect("invitation");
        }

        async fn open(&self) {
            self.tenants.set_vendor_signup_enabled(&self.company.id, true).await.expect("open");
        }

        fn counts(&self) -> (usize, usize) {
            (self.tenants.tenants.lock().unwrap().len(), self.users.users.lock().unwrap().len())
        }
    }

    #[tokio::test]
    async fn a_first_sign_in_needs_a_proven_address_and_a_linked_one_does_not() {
        let w = world();
        w.open().await;
        let unproven = |c: ExchangeFirebaseCommand| ExchangeFirebaseCommand { email_verified: false, ..c };
        for c in [
            command("uid-new-1", "new@x.test", "merchant"),
            command("uid-new-1", "new@x.test", "admin"),
            command("uid-new-1", "new@x.test", "customer"),
            ExchangeFirebaseCommand { accept_invitation_id: Some(uuid::Uuid::new_v4()), ..command("uid-new-1", "new@x.test", "admin") },
            apply("uid-new-1", "new@x.test", "ex-acme"),
        ] {
            match w.auth.exchange_firebase(unproven(c)).await {
                Err(AppError::Unauthorized(m)) => assert_eq!(m, "Firebase email not verified"),
                other => panic!("{:?}", other.map(|r| r.user.roles)),
            }
        }
        assert_eq!(w.counts(), (1, 0));

        let user = w.user("old@x.test", &["finance"]);
        w.link(&user, "uid-old");
        w.auth.exchange_firebase(unproven(command("uid-old", "old@x.test", "admin"))).await.expect("linked");
    }

    #[tokio::test]
    async fn an_invited_address_is_asked_to_join_before_anything_is_created() {
        let w = world();
        w.invite("jo@x.test").await;
        for role in ["merchant", "admin", "partner"] {
            refused(w.auth.exchange_firebase(command("uid-jo-1", "Jo@X.test", role)).await, "invitation_pending");
        }
        assert_eq!(w.counts(), (1, 0));
        refused(w.auth.exchange_firebase(command("uid-jo-1", "jo@x.test", "customer")).await, "tenant_required");
    }

    #[tokio::test]
    async fn an_unlinked_staff_account_is_linked_on_the_admin_portal() {
        for role in ["tenant_admin", "dispatcher", "finance", "readonly", "hub_scanner"] {
            let w = world();
            w.user("s@x.test", &[role]);
            refused(w.auth.exchange_firebase(command("uid-staff", "s@x.test", "partner")).await, "role_mismatch");
            let r = w.auth.exchange_firebase(command("uid-staff", "s@x.test", "admin")).await.expect(role);
            assert_eq!(r.user.roles, [role]);
            assert!(w.users.users.lock().unwrap()[0].last_login_at.is_some(), "{role}");
            for portal in ["merchant", "partner", "customer"] {
                refused(w.auth.exchange_firebase(command("uid-staff", "s@x.test", portal)).await, "role_mismatch");
            }
        }
    }

    #[tokio::test]
    async fn a_closed_company_answers_company_closed() {
        for (is_active, status) in [(false, TenantStatus::Active), (true, TenantStatus::Suspended)] {
            let w = world();
            let linked = w.user("linked@x.test", &["finance"]);
            w.link(&linked, "uid-linked");
            w.user("unlinked@x.test", &["finance"]);
            {
                let mut tenants = w.tenants.tenants.lock().unwrap();
                (tenants[0].is_active, tenants[0].status) = (is_active, status);
            }
            for (uid, email) in [("uid-linked", "linked@x.test"), ("uid-unlinked", "unlinked@x.test")] {
                refused(w.auth.exchange_firebase(command(uid, email, "admin")).await, "company_closed");
            }
            assert_eq!(w.identities.0.lock().unwrap().len(), 1, "nothing was linked");
        }
    }

    #[tokio::test]
    async fn a_switched_off_account_gets_no_tokens() {
        let w = world();
        w.open().await;
        let user = w.user("off@x.test", &["vendor"]);
        w.users.users.lock().unwrap()[0].is_active = false;
        let unlinked = w.auth.exchange_firebase(command("uid-off", "off@x.test", "admin")).await;
        assert!(matches!(unlinked, Err(AppError::Unauthorized(_))));
        w.link(&user, "uid-off");
        for c in [command("uid-off", "off@x.test", "merchant"), apply("uid-off", "off@x.test", "ex-acme")] {
            assert!(matches!(w.auth.exchange_firebase(c).await, Err(AppError::Unauthorized(_))));
        }
    }

    #[tokio::test]
    async fn a_vendor_signs_up_with_a_company_that_takes_vendors() {
        let w = world();
        refused(w.auth.exchange_firebase(apply("uid-v-1", "v@x.test", "ex-acme")).await, "signup_closed");
        refused(w.auth.exchange_firebase(apply("uid-v-1", "v@x.test", "nowhere")).await, "signup_closed");
        w.open().await;
        let other_portal = ExchangeFirebaseCommand { role: "admin".into(), ..apply("uid-v-1", "v@x.test", "ex-acme") };
        refused(w.auth.exchange_firebase(other_portal).await, "role_mismatch");
        assert_eq!(w.counts(), (1, 0));

        let r = w.auth.exchange_firebase(apply("uid-v-1", "V@X.test", "ex-acme")).await.expect("signed up");
        assert_eq!((r.user.roles.clone(), r.user.tenant_slug.as_str(), r.user.email.as_str()),
                   (vec!["vendor".to_owned()], "ex-acme", "v@x.test"));
        let claims = w.jwt.validate_access_token(&r.access_token).expect("claims").claims;
        assert_eq!(claims.permissions, default_permissions_for_role("vendor"));
        let stored = w.users.users.lock().unwrap()[0].clone();
        assert_eq!((stored.first_name.as_str(), stored.last_name.as_str()), ("", ""));
        assert!(stored.last_login_at.is_some());
        refused(w.auth.exchange_firebase(apply("uid-v-2", "v@x.test", "ex-acme")).await, "email_in_use");
    }

    #[tokio::test]
    async fn a_linked_person_applying_must_already_be_that_companys_vendor() {
        let w = world();
        let vendor = w.user("v@x.test", &["vendor"]);
        w.link(&vendor, "uid-v");
        let staff = w.user("s@x.test", &["finance"]);
        w.link(&staff, "uid-s");

        // Sign-up being closed does not matter to someone already a vendor.
        w.auth.exchange_firebase(apply("uid-v", "v@x.test", "ex-acme")).await.expect("vendor");
        refused(w.auth.exchange_firebase(apply("uid-v", "v@x.test", "nowhere")).await, "email_in_use");
        refused(w.auth.exchange_firebase(apply("uid-s", "s@x.test", "ex-acme")).await, "email_in_use");
        refused(w.auth.exchange_firebase(command("uid-v", "v@x.test", "admin")).await, "role_mismatch");

        // A linked sign-in does not look at an invitation id.
        let ignored = ExchangeFirebaseCommand { accept_invitation_id: Some(uuid::Uuid::new_v4()), ..command("uid-s", "s@x.test", "admin") };
        w.auth.exchange_firebase(ignored).await.expect("as before");
    }

    #[tokio::test]
    async fn the_twenty_first_application_in_an_hour_is_refused() {
        let w = world();
        w.open().await;
        for n in 0..20 {
            w.auth.exchange_firebase(apply(&format!("uid-{n}"), &format!("v{n}@x.test"), "ex-acme")).await.expect("vendor");
        }
        refused(w.auth.exchange_firebase(apply("uid-20", "v20@x.test", "ex-acme")).await, "signup_busy");
        assert_eq!(w.counts(), (1, 20));
    }

    // ── The routes ───────────────────────────────────────────────────────────

    fn routes() -> (TestClient, Arc<JwtService>, Tenant, Arc<InMemoryTenantRepository>) {
        std::env::set_var("LOGISTICOS_INTERNAL_SECRET", SECRET);
        let company = Tenant::new("Acme".into(), "vs-acme".into(), "o@acme.test".into());
        let tenants = Arc::new(InMemoryTenantRepository::with(vec![company.clone()]));
        let (server, jwt) = build_test_server(
            tenants.clone(),
            Arc::new(InMemoryUserRepository::new()),
            Arc::new(InMemoryApiKeyRepository::new()),
        );
        (server, jwt, company, tenants)
    }

    async fn public(server: &TestClient, slug: &str, secret: bool) -> TestResponse {
        let mut r = server.get(&format!("/v1/internal/vendor-signup/{slug}"));
        if secret {
            r = r.add_header(
                axum::http::HeaderName::from_static("x-internal-secret"),
                axum::http::HeaderValue::from_static(SECRET),
            );
        }
        r.await
    }

    #[tokio::test]
    async fn vendor_sign_up_is_read_and_switched_with_vendors_manage() {
        let (server, jwt, company, _) = routes();
        let token = |permissions: &[&str]| {
            jwt.issue_access_token(Claims::new(
                uuid::Uuid::new_v4(), company.id.inner(), company.slug.clone(), "starter".into(),
                "boss@test.local".into(), vec![], permissions.iter().map(|p| p.to_string()).collect(), 3600,
            )).expect("token")
        };
        let auth = |r: RequestBuilder, t: &str| {
            r.add_header(axum::http::header::AUTHORIZATION, format!("Bearer {t}").parse().unwrap())
        };
        let uri = "/v1/tenants/me/vendor-signup";
        let boss = token(&["vendors:manage"]);
        let other = token(&["users:manage"]);

        assert_eq!(public(&server, "vs-acme", true).await.status_code(), 404);
        assert_eq!(auth(server.get(uri), &other).await.status_code(), 403);
        assert_eq!(auth(server.put(uri), &other).json(&json!({ "enabled": true })).await.status_code(), 403);
        let read = auth(server.get(uri), &boss).await;
        assert_eq!(read.json::<Value>()["data"], json!({ "enabled": false }));

        let put = auth(server.put(uri), &boss).json(&json!({ "enabled": true })).await;
        assert_eq!((put.status_code().as_u16(), put.json::<Value>()["data"].clone()), (200, json!({ "enabled": true })));
        let read = auth(server.get(uri), &boss).await;
        assert_eq!(read.json::<Value>()["data"], json!({ "enabled": true }));

        let open = public(&server, "vs-acme", true).await;
        assert_eq!(open.status_code(), 200);
        assert_eq!(open.json::<Value>()["data"], json!({ "company": "Acme" }));
        assert_eq!(public(&server, "nowhere", true).await.status_code(), 404);
        assert_ne!(public(&server, "vs-acme", false).await.status_code(), 200);
    }
}

// ── The team ────────────────────────────────────────────────────────────────

mod team {
    use super::*;

    struct World {
        server: TestClient,
        jwt: Arc<JwtService>,
        users: Arc<InMemoryUserRepository>,
        company: Tenant,
        boss: User,
    }

    fn world() -> World {
        let tenants = Arc::new(InMemoryTenantRepository::new());
        let users = Arc::new(InMemoryUserRepository::new());
        let (company, boss) = seed_tenant_and_owner(&tenants, &users, "team-co", "Correct-Horse-9!");
        let (server, jwt) = build_test_server(tenants, users.clone(), Arc::new(InMemoryApiKeyRepository::new()));
        World { server, jwt, users, company, boss }
    }

    impl World {
        fn user(&self, tenant: &TenantId, roles: &[&str]) -> User {
            let mut user = User::new(
                tenant.clone(), format!("{}@team.test", uuid::Uuid::new_v4()), String::new(),
                "Jo".into(), "Smith".into(), roles.iter().map(|r| r.to_string()).collect(),
            );
            user.email_verified = true;
            self.users.users.lock().unwrap().push(user.clone());
            user
        }

        fn stored(&self, id: &UserId) -> User {
            self.users.users.lock().unwrap().iter().find(|u| &u.id == id).cloned().expect("user")
        }

        fn token(&self, user: uuid::Uuid, permissions: &[&str]) -> String {
            self.jwt.issue_access_token(Claims::new(
                user, self.company.id.inner(), self.company.slug.clone(), "starter".into(),
                "boss@test.local".into(), vec![], permissions.iter().map(|p| p.to_string()).collect(), 3600,
            )).expect("token")
        }

        fn boss_token(&self) -> String {
            self.token(self.boss.id.inner(), &["users:manage", "vendors:manage"])
        }

        async fn put(&self, token: &str, id: &UserId, what: &str, body: Value) -> TestResponse {
            self.server.put(&format!("/v1/team/{}/{what}", id.inner()))
                .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
                .json(&body)
                .await
        }

        async fn list(&self, token: &str) -> TestResponse {
            self.server.get("/v1/team")
                .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
                .await
        }

        async fn switch(&self, token: &str, id: &UserId, active: bool) -> u16 {
            self.put(token, id, "active", json!({ "active": active })).await.status_code().as_u16()
        }

        async fn role(&self, token: &str, id: &UserId, role: &str) -> u16 {
            self.put(token, id, "role", json!({ "role": role })).await.status_code().as_u16()
        }
    }

    #[tokio::test]
    async fn the_team_lists_office_staff_only() {
        let w = world();
        let seen = w.user(&w.company.id, &["readonly", "dispatcher"]);
        w.users.users.lock().unwrap().iter_mut().find(|u| u.id == seen.id).unwrap().last_login_at = Some(chrono::Utc::now());
        for roles in [&["driver"][..], &["driver", "hub_scanner"], &["partner"], &["store_clerk"], &["customer"], &["vendor"], &["merchant"]] {
            w.user(&w.company.id, roles);
        }
        w.user(&TenantId::new(), &["admin"]);

        let r = w.list(&w.boss_token()).await;
        assert_eq!(r.status_code(), 200);
        let data = r.json::<Value>()["data"].clone();
        let rows = data.as_array().expect("list");
        assert_eq!(rows.len(), 2, "{data}");
        let other = rows.iter().find(|m| m["id"] == json!(seen.id.inner())).expect("member");
        assert_eq!(
            (other["name"].as_str(), other["role"].as_str(), other["active"].as_bool(), other["signed_in"].as_bool(), other["is_me"].as_bool()),
            (Some("Jo Smith"), Some("dispatcher"), Some(true), Some(true), Some(false)),
        );
        assert!(other["last_login_at"].is_string());
        let me = rows.iter().find(|m| m["is_me"] == json!(true)).expect("me");
        assert_eq!((me["role"].as_str(), me["signed_in"].as_bool()), (Some("admin"), Some(false)));

        assert_eq!(w.list(&w.token(w.boss.id.inner(), &["vendors:manage"])).await.status_code(), 403);
    }

    #[tokio::test]
    async fn nobody_changes_themselves() {
        let w = world();
        w.user(&w.company.id, &["admin"]);
        let t = w.boss_token();
        assert_eq!(w.role(&t, &w.boss.id, "finance").await, 409);
        assert_eq!(w.switch(&t, &w.boss.id, false).await, 409);
        assert_eq!(w.stored(&w.boss.id).roles, ["admin"]);
    }

    #[tokio::test]
    async fn the_last_active_admin_stays() {
        let w = world();
        // Someone with the permission who is not an admin.
        let t = w.token(uuid::Uuid::new_v4(), &["users:manage"]);
        let off = w.user(&w.company.id, &["tenant_admin"]);
        w.users.users.lock().unwrap().iter_mut().find(|u| u.id == off.id).unwrap().is_active = false;
        w.user(&TenantId::new(), &["admin"]);

        assert_eq!(w.role(&t, &w.boss.id, "finance").await, 409);
        assert_eq!(w.switch(&t, &w.boss.id, false).await, 409);
        assert_eq!(w.role(&t, &w.boss.id, "tenant_admin").await, 200);
        assert_eq!(w.switch(&t, &off.id, true).await, 200);
        assert_eq!(w.role(&t, &w.boss.id, "finance").await, 200);
    }

    #[tokio::test]
    async fn accounts_outside_the_callers_reach_are_not_found() {
        let w = world();
        let t = w.boss_token();
        let elsewhere = w.user(&TenantId::new(), &["finance"]);
        let mut outside = vec![elsewhere];
        for roles in [&["driver"][..], &["partner"], &["store_clerk"], &["customer"]] {
            outside.push(w.user(&w.company.id, roles));
        }
        for user in &outside {
            assert_eq!(w.role(&t, &user.id, "finance").await, 404, "{:?}", user.roles);
            assert_eq!(w.switch(&t, &user.id, false).await, 404, "{:?}", user.roles);
            assert!(w.stored(&user.id).is_active);
        }

        let vendor = w.user(&w.company.id, &["vendor"]);
        let staff = w.user(&w.company.id, &["finance"]);
        let users_only = w.token(w.boss.id.inner(), &["users:manage"]);
        let vendors_only = w.token(w.boss.id.inner(), &["vendors:manage"]);
        assert_eq!(w.switch(&users_only, &vendor.id, false).await, 404);
        assert_eq!(w.switch(&vendors_only, &staff.id, false).await, 404);
        assert_eq!(w.role(&vendors_only, &staff.id, "readonly").await, 403);
        assert_eq!(w.switch(&w.token(w.boss.id.inner(), &[]), &vendor.id, false).await, 403);
        assert_eq!(w.switch(&vendors_only, &vendor.id, false).await, 200);
        assert!(!w.stored(&vendor.id).is_active);
    }

    #[tokio::test]
    async fn only_staff_roles_can_be_given() {
        let w = world();
        let t = w.boss_token();
        let staff = w.user(&w.company.id, &["finance"]);
        for role in ["admin", "vendor", "driver", "merchant_owner", "partner", "made_up"] {
            assert_eq!(w.role(&t, &staff.id, role).await, 422, "{role}");
        }
        assert_eq!(w.role(&t, &staff.id, "hub_scanner").await, 200);
        assert_eq!(w.stored(&staff.id).roles, ["hub_scanner"]);
    }

    #[tokio::test]
    async fn a_switched_off_user_cannot_refresh() {
        let w = world();
        let staff = w.user(&w.company.id, &["finance"]);
        let claims = logisticos_auth::claims::RefreshClaims::new(staff.id.inner(), w.company.id.inner(), 3600);
        let refresh = w.jwt.issue_refresh_token(claims).expect("token");
        let body = json!({ "refresh_token": refresh });
        assert_eq!(w.server.post("/v1/auth/refresh").json(&body).await.status_code(), 200);
        assert_eq!(w.switch(&w.boss_token(), &staff.id, false).await, 200);
        assert_eq!(w.server.post("/v1/auth/refresh").json(&body).await.status_code(), 401);
    }
}

mod own_profile_phone {
    use super::*;
    use axum::http::header::AUTHORIZATION;

    struct Fixture {
        server: TestServer,
        token:  String,
        id:     UserId,
        users:  Arc<InMemoryUserRepository>,
    }

    fn fixture(slug: &str, phone: Option<&str>) -> Fixture {
        let tenants = Arc::new(InMemoryTenantRepository::new());
        let users = Arc::new(InMemoryUserRepository::new());
        let (tenant, owner) = seed_tenant_and_owner(&tenants, &users, slug, "password123");
        for user in users.users.lock().unwrap().iter_mut() {
            user.phone_number = phone.map(str::to_owned);
        }
        let (server, jwt) = build_test_server(tenants, Arc::clone(&users), Arc::new(InMemoryApiKeyRepository::new()));
        let token = mint_admin_token(&jwt, tenant.id.inner(), owner.id.inner(), slug);
        Fixture { server, token, id: owner.id, users }
    }

    impl Fixture {
        async fn put(&self, body: Value) -> TestResponse {
            self.server.put("/v1/users/me")
                .add_header(AUTHORIZATION, format!("Bearer {}", self.token).parse().unwrap())
                .json(&body).await
        }

        fn stored(&self) -> User {
            self.users.users.lock().unwrap().iter().find(|u| u.id == self.id).cloned().expect("user")
        }
    }

    #[tokio::test]
    async fn a_number_without_a_code_is_refused_and_nothing_is_saved() {
        let f = fixture("phone-nocode", Some("+639171234567"));
        for body in [
            json!({ "first_name": "New", "phone_number": "+639990000001" }),
            json!({ "first_name": "New", "phone_number": "+639990000001", "phone_code": "  " }),
        ] {
            let before = f.stored();
            let resp = f.put(body).await;
            assert_eq!(resp.status_code(), 422);
            let after = f.stored();
            assert_eq!(after.phone_number, before.phone_number);
            assert_eq!(after.first_name, before.first_name);
        }
    }

    #[tokio::test]
    async fn names_save_when_the_number_stays_the_same() {
        let f = fixture("phone-same", Some("+639171234567"));
        for (name, body) in [
            ("One", json!({ "first_name": "One", "phone_number": "+639171234567" })),
            ("Two", json!({ "first_name": "Two", "phone_number": "+63 917 123-4567" })),
            ("Three", json!({ "first_name": "Three" })),
        ] {
            assert_eq!(f.put(body).await.status_code(), 200, "{name}");
            let after = f.stored();
            assert_eq!(after.first_name, name);
            assert_eq!(after.phone_number.as_deref(), Some("+639171234567"));
            assert!(!after.phone_confirmed, "saving a name confirms nothing");
        }
    }

    #[tokio::test]
    async fn a_number_without_its_country_code_gets_no_code() {
        let f = fixture("phone-local", None);
        let resp = f.server.post("/v1/users/me/phone/code")
            .add_header(AUTHORIZATION, format!("Bearer {}", f.token).parse().unwrap())
            .json(&json!({ "phone_number": "0917 123 4567" })).await;
        assert_eq!(resp.status_code(), 422);
        let body: Value = resp.json();
        assert!(body["error"]["message"].as_str().unwrap_or_default().contains("country code"), "{body}");
    }

    #[tokio::test]
    async fn asking_for_a_code_needs_a_sign_in() {
        let f = fixture("phone-anon", None);
        let resp = f.server.post("/v1/users/me/phone/code").json(&json!({ "phone_number": "+639171234567" })).await;
        assert_eq!(resp.status_code(), 401);
    }
}

// ── Company states ──────────────────────────────────────────────────────────

mod company_states {
    use super::*;
    use logisticos_errors::AppError;
    use logisticos_identity::application::commands::FinalizeTenantCommand;
    use logisticos_events::topics::TENANT_FINALIZED;
    use rdkafka::consumer::{BaseConsumer, Consumer};
    use rdkafka::mocking::MockCluster;

    const SECRET: &str = "test-internal-secret";

    fn command() -> FinalizeTenantCommand {
        FinalizeTenantCommand { business_name: "Acme Cargo".into(), currency: "PHP".into(), region: "PH".into() }
    }

    fn published(brokers: &str) -> i64 {
        let consumer: BaseConsumer = rdkafka::ClientConfig::new()
            .set("bootstrap.servers", brokers)
            .set("group.id", "count")
            .create()
            .expect("consumer");
        let (low, high) = consumer
            .fetch_watermarks(TENANT_FINALIZED, 0, std::time::Duration::from_secs(10))
            .expect("watermarks");
        high - low
    }

    /// Sends one application and answers it with how many events went out.
    async fn finalize(tenants: Arc<InMemoryTenantRepository>, id: &TenantId) -> (Result<Tenant, AppError>, i64) {
        let cluster = MockCluster::new(1).expect("mock broker");
        cluster.create_topic(TENANT_FINALIZED, 1, 1).expect("topic");
        let brokers = cluster.bootstrap_servers();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://test:test@localhost/test_identity").expect("lazy pool");
        let service = TenantService::new(
            tenants,
            Arc::new(InMemoryUserRepository::new()),
            Arc::new(logisticos_events::producer::KafkaProducer::new(&brokers).expect("producer")),
            Arc::new(PgDriverInviteTokenRepository::new(pool)),
        );
        let result = service.finalize_self(id, command()).await;
        (result, published(&brokers))
    }

    fn draft() -> (Arc<InMemoryTenantRepository>, TenantId) {
        let tenant = Tenant::new_draft("draft-acme".into(), "o@example.test".into());
        let id = tenant.id.clone();
        (Arc::new(InMemoryTenantRepository::with(vec![tenant])), id)
    }

    #[tokio::test]
    async fn an_application_activates_and_is_announced_when_review_is_off() {
        let (tenants, id) = draft();
        let (result, events) = finalize(tenants, &id).await;
        assert_eq!(result.expect("finalize").status, TenantStatus::Active);
        assert_eq!(events, 1);
    }

    #[tokio::test]
    async fn an_application_that_waits_is_not_announced_and_is_sent_once() {
        let (tenants, id) = draft();
        tenants.review_new_companies();
        let (result, events) = finalize(tenants.clone(), &id).await;
        let tenant = result.expect("finalize");
        assert_eq!((tenant.status, tenant.name.as_str()), (TenantStatus::Draft, "Acme Cargo"));
        assert_eq!(events, 0);

        let (again, events) = finalize(tenants, &id).await;
        match again {
            Err(AppError::Conflict(m)) => assert_eq!(m, "Your application is already being reviewed."),
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert_eq!(events, 0);
    }

    #[tokio::test]
    async fn an_active_company_saving_its_details_is_announced_as_before() {
        let tenant = Tenant::new("Acme".into(), "cs-acme".into(), "o@example.test".into());
        let id = tenant.id.clone();
        let tenants = Arc::new(InMemoryTenantRepository::with(vec![tenant]));
        tenants.review_new_companies();
        tenants.restrict(&id, "Late payment");
        let (result, events) = finalize(tenants.clone(), &id).await;
        assert_eq!(result.expect("finalize").name, "Acme Cargo");
        assert_eq!(events, 1);
        assert_eq!(tenants.standing(&id).await.unwrap().unwrap().state, CompanyState::Restricted);
    }

    #[tokio::test]
    async fn a_closed_company_cannot_apply() {
        let mut tenant = Tenant::new_draft("draft-closed".into(), "o@example.test".into());
        tenant.is_active = false;
        let id = tenant.id.clone();
        let tenants = Arc::new(InMemoryTenantRepository::with(vec![tenant]));
        let (result, events) = finalize(tenants, &id).await;
        assert!(matches!(result, Err(AppError::BusinessRule(_))), "{result:?}");
        assert_eq!(events, 0);
    }

    fn routes() -> (TestClient, Arc<JwtService>, Tenant, Arc<InMemoryTenantRepository>) {
        std::env::set_var("LOGISTICOS_INTERNAL_SECRET", SECRET);
        let company = Tenant::new("Acme".into(), "st-acme".into(), "o@example.test".into());
        let tenants = Arc::new(InMemoryTenantRepository::with(vec![company.clone()]));
        let (server, jwt) = build_test_server(
            tenants.clone(),
            Arc::new(InMemoryUserRepository::new()),
            Arc::new(InMemoryApiKeyRepository::new()),
        );
        (server, jwt, company, tenants)
    }

    async fn internal(server: &TestClient, path: &str, secret: bool) -> TestResponse {
        let mut r = server.get(path);
        if secret {
            r = r.add_header(
                axum::http::HeaderName::from_static("x-internal-secret"),
                axum::http::HeaderValue::from_static(SECRET),
            );
        }
        r.await
    }

    #[tokio::test]
    async fn the_standing_of_a_company_is_read_with_the_shared_secret() {
        let (server, _, company, tenants) = routes();
        let path = format!("/v1/internal/companies/{}/standing", company.id.inner());

        let r = internal(&server, &path, true).await;
        assert_eq!(r.status_code(), 200);
        assert_eq!(r.json::<Value>(), json!({ "state": "active", "takes_new_work": true }));

        tenants.restrict(&company.id, "Late payment");
        let r = internal(&server, &path, true).await;
        assert_eq!(r.json::<Value>(), json!({ "state": "restricted", "takes_new_work": false }));

        let unknown = format!("/v1/internal/companies/{}/standing", uuid::Uuid::new_v4());
        assert_eq!(internal(&server, &unknown, true).await.status_code(), 404);
        assert_eq!(internal(&server, &path, false).await.status_code(), 401);
    }

    #[tokio::test]
    async fn a_company_reads_its_own_standing() {
        let (server, jwt, company, tenants) = routes();
        tenants.restrict(&company.id, "Late payment");
        let token = mint_admin_token(&jwt, company.id.inner(), uuid::Uuid::new_v4(), &company.slug);
        let r = server.get("/v1/tenants/me")
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
            .await;
        assert_eq!(r.status_code(), 200);
        let data = r.json::<Value>()["data"].clone();
        assert_eq!((data["slug"].as_str(), data["status"].as_str()), (Some("st-acme"), Some("active")));
        assert_eq!(data["standing"], json!({
            "state": "restricted",
            "review_note": null,
            "restriction_note": "Late payment",
            "trial_ends_at": null,
        }));
    }

    #[tokio::test]
    async fn the_founder_of_a_company_reads_why_it_was_restricted() {
        let (server, jwt, company, tenants) = routes();
        tenants.restrict(&company.id, "Late payment");
        let permissions = ["merchant", "merchant_owner"].into_iter()
            .flat_map(logisticos_auth::rbac::default_permissions_for_role)
            .map(str::to_owned).collect();
        let claims = Claims::new(
            uuid::Uuid::new_v4(), company.id.inner(), company.slug.clone(), "starter".into(),
            "founder@example.test".into(), vec!["merchant".into(), "merchant_owner".into()], permissions, 3600,
        );
        let token = jwt.issue_access_token(claims).expect("token");
        let r = server.get("/v1/tenants/me")
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
            .await;
        assert_eq!(r.status_code(), 200);
        let data = r.json::<Value>()["data"].clone();
        assert_eq!(data["standing"]["restriction_note"], "Late payment");
        assert!(data["standing"].get("trial_ends_at").is_some());
    }

    #[tokio::test]
    async fn others_in_the_company_read_only_the_state() {
        let (server, jwt, company, tenants) = routes();
        tenants.restrict(&company.id, "Late payment");
        for role in ["driver", "customer", "merchant"] {
            let permissions = logisticos_auth::rbac::default_permissions_for_role(role)
                .into_iter().map(str::to_owned).collect();
            let claims = Claims::new(
                uuid::Uuid::new_v4(), company.id.inner(), company.slug.clone(), "starter".into(),
                "person@example.test".into(), vec![role.into()], permissions, 3600,
            );
            let token = jwt.issue_access_token(claims).expect("token");
            let r = server.get("/v1/tenants/me")
                .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
                .await;
            assert_eq!(r.status_code(), 200, "{role}");
            let data = r.json::<Value>()["data"].clone();
            assert_eq!(data["standing"], json!({ "state": "restricted" }), "{role}");
        }
    }

    #[tokio::test]
    async fn a_company_under_review_cannot_change_its_name() {
        let tenant = Tenant::new_draft("draft-rename".into(), "o@example.test".into());
        let id = tenant.id.clone();
        let tenants = Arc::new(InMemoryTenantRepository::with(vec![tenant]));
        tenants.review_new_companies();
        finalize(tenants.clone(), &id).await.0.expect("sent");
        let (server, jwt) = build_test_server(
            tenants.clone(),
            Arc::new(InMemoryUserRepository::new()),
            Arc::new(InMemoryApiKeyRepository::new()),
        );
        let token = mint_admin_token(&jwt, id.inner(), uuid::Uuid::new_v4(), "draft-rename");
        let r = server.put(&format!("/v1/tenants/{}", id.inner()))
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
            .json(&json!({ "name": "Another Name" }))
            .await;
        assert_eq!(r.status_code(), 409);
        assert_eq!(r.json::<Value>()["error"]["message"], "Conflict: Your application is already being reviewed.");
        assert_eq!(tenants.find_by_id(&id).await.unwrap().unwrap().name, "Acme Cargo");
    }

    #[tokio::test]
    async fn a_restricted_company_is_closed_to_new_vendors() {
        let (server, _, company, tenants) = routes();
        tenants.set_vendor_signup_enabled(&company.id, true).await.unwrap();
        let path = "/v1/internal/vendor-signup/st-acme";
        assert_eq!(internal(&server, path, true).await.status_code(), 200);
        tenants.restrict(&company.id, "Late payment");
        assert_eq!(internal(&server, path, true).await.status_code(), 404);
    }
}

// ── Password and code sign-in to a company that is not approved ─────────────

mod unapproved_company {
    use super::*;
    use logisticos_auth::password::hash_password;

    const PASSWORD: &str = "Correct-Horse-9!";
    const PHONE: &str = "+639170000111";

    struct World {
        server: TestClient,
        jwt: Arc<JwtService>,
        users: Arc<InMemoryUserRepository>,
    }

    /// A draft company in the given review state, with an admin and a driver.
    fn world(review: Option<&'static str>) -> World {
        world_of(Tenant::new_draft("un-acme".into(), "o@example.test".into()), review)
    }

    fn world_of(company: Tenant, review: Option<&'static str>) -> World {
        std::env::set_var("AUTH__ALLOW_DEV_OTP", "true");
        let tenants = Arc::new(InMemoryTenantRepository::with(vec![company.clone()]));
        tenants.set_notes(&company.id, Notes { review, ..Default::default() });

        let mut admin = User::new(
            company.id.clone(), "boss@example.test".into(), hash_password(PASSWORD).expect("hash"),
            "F".into(), "L".into(), vec!["admin".into()],
        );
        admin.email_verified = true;
        let mut driver = User::new(
            company.id.clone(), "driver@example.test".into(), hash_password(PASSWORD).expect("hash"),
            "F".into(), "L".into(), vec!["driver".into()],
        );
        driver.email_verified = true;
        driver.phone_number = Some(PHONE.into());
        driver.phone_confirmed = true;
        let users = Arc::new(InMemoryUserRepository::with(vec![admin, driver]));

        let (server, jwt) = build_test_server(tenants, users.clone(), Arc::new(InMemoryApiKeyRepository::new()));
        World { server, jwt, users }
    }

    const REVIEWS: [Option<&str>; 3] = [None, Some("waiting"), Some("rejected")];

    async fn code(w: &World, phone: &str, role: &str) -> (StatusCode, Value) {
        let r = w.server.post("/v1/auth/otp/verify")
            .json(&json!({ "phone_number": phone, "otp_code": "123456", "tenant_slug": "un-acme", "role": role }))
            .await;
        (r.status_code(), r.json())
    }

    async fn password(w: &World, email: &str) -> (StatusCode, Value) {
        let r = w.server.post("/v1/auth/login")
            .json(&json!({ "tenant_slug": "un-acme", "email": email, "password": PASSWORD }))
            .await;
        (r.status_code(), r.json())
    }

    /// An active company, or one closed in the given way.
    fn open_company(is_active: bool, status: TenantStatus) -> Tenant {
        let mut company = Tenant::new("Acme".into(), "un-acme".into(), "o@example.test".into());
        (company.is_active, company.status) = (is_active, status);
        company
    }

    #[tokio::test]
    async fn a_closed_company_gives_no_password_code_or_refresh() {
        let open = world_of(open_company(true, TenantStatus::Active), None);
        assert_eq!(code(&open, PHONE, "driver").await.0, 200, "the same code opens an active company");
        assert_eq!(password(&open, "boss@example.test").await.0, 200);

        for (is_active, status) in [(false, TenantStatus::Active), (true, TenantStatus::Suspended)] {
            let w = world_of(open_company(is_active, status), None);
            assert_eq!(code(&w, PHONE, "driver").await.0, 401, "{status:?}");
            assert_eq!(password(&w, "boss@example.test").await.0, 422, "{status:?}");
            let user = w.users.users.lock().unwrap()[0].clone();
            let token = w.jwt
                .issue_refresh_token(logisticos_auth::claims::RefreshClaims::new(
                    user.id.inner(), user.tenant_id.inner(), 600,
                ))
                .expect("token");
            let r = w.server.post("/v1/auth/refresh").json(&json!({ "refresh_token": token })).await;
            assert_eq!(r.status_code(), 401, "{status:?}");
        }
    }

    #[tokio::test]
    async fn a_code_sign_in_to_an_unapproved_company_is_refused() {
        let active = world_of(open_company(true, TenantStatus::Active), None);
        assert_eq!(code(&active, PHONE, "driver").await.0, 200, "the same code opens an active company");

        let inactive = code(&world_of(open_company(false, TenantStatus::Active), None), PHONE, "driver").await;
        assert_eq!(inactive.0, 401);
        for review in REVIEWS {
            let w = world(review);
            for (phone, role) in [(PHONE, "driver"), ("+639170000222", "driver"), ("+639170000333", "customer")] {
                assert_eq!(code(&w, phone, role).await, inactive, "{review:?} {role}");
            }
            assert_eq!(w.users.users.lock().unwrap().len(), 2, "no account is created");
        }
    }

    #[tokio::test]
    async fn a_password_sign_in_to_an_unapproved_company_is_limited() {
        for review in REVIEWS {
            let w = world(review);
            for (email, permissions) in [
                ("boss@example.test", &["tenants:update-self", "billing:setup"][..]),
                ("driver@example.test", &[]),
            ] {
                let (status, body) = password(&w, email).await;
                assert_eq!(status, 200, "{review:?} {email}");
                let token = body["data"]["access_token"].as_str().expect("token");
                let claims = w.jwt.validate_access_token(token).expect("claims").claims;
                assert!(claims.onboarding, "{review:?} {email}");
                assert_eq!(claims.permissions, permissions, "{review:?} {email}");
                assert!(claims.enabled_features.is_empty());
            }
        }
    }
}

// ── Platform sign-in ────────────────────────────────────────────────────────

mod platform {
    use super::*;
    use logisticos_auth::claims::{Claims, RefreshClaims};

    const SECRET: &str = "test-internal-secret";

    struct World {
        server: TestClient,
        jwt: Arc<JwtService>,
        staff: Arc<InMemoryStaff>,
        company: Tenant,
    }

    /// Answers "not ended" to that many of the session store's checks, then
    /// hangs up. Every other command is acknowledged.
    fn session_store(checks: usize) -> String {
        use std::io::{BufRead, BufReader, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};

        fn command(reader: &mut impl BufRead) -> Option<String> {
            fn number(reader: &mut impl BufRead) -> Option<usize> {
                let mut line = String::new();
                reader.read_line(&mut line).ok()?;
                line.get(1..)?.trim().parse().ok()
            }
            let mut name = None;
            for _ in 0..number(reader)? {
                let mut part = vec![0; number(reader)? + 2];
                reader.read_exact(&mut part).ok()?;
                part.truncate(part.len() - 2);
                name.get_or_insert_with(|| String::from_utf8_lossy(&part).to_ascii_uppercase());
            }
            name
        }

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("redis://{}", listener.local_addr().expect("addr"));
        let asked = Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let asked = asked.clone();
                std::thread::spawn(move || {
                    let mut out = stream.try_clone().expect("clone");
                    let mut reader = BufReader::new(stream);
                    while let Some(name) = command(&mut reader) {
                        let answer: &[u8] = if name != "EXISTS" {
                            b"+OK\r\n"
                        } else if asked.fetch_add(1, Ordering::SeqCst) < checks {
                            b":0\r\n"
                        } else {
                            break;
                        };
                        if out.write_all(answer).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        url
    }

    fn world() -> World {
        world_on(&session_store(usize::MAX))
    }

    fn world_on(redis: &str) -> World {
        std::env::set_var("LOGISTICOS_INTERNAL_SECRET", SECRET);
        let company = Tenant::new("Acme".into(), "pf-acme".into(), "o@example.test".into());
        let mut admin = User::new(
            company.id.clone(), "owner@example.test".into(), String::new(),
            "F".into(), "L".into(), vec!["admin".into()],
        );
        admin.email_verified = true;
        let staff = Arc::new(InMemoryStaff::default());
        let (server, jwt) = build_app(
            redis,
            Arc::new(InMemoryTenantRepository::with(vec![company.clone()])),
            Arc::new(InMemoryUserRepository::with(vec![admin])),
            Arc::new(InMemoryApiKeyRepository::new()),
            Arc::new(NoPartnerMembershipRepository),
            Default::default(),
            staff.clone(),
        );
        World { server, jwt, staff, company }
    }

    async fn internal(w: &World, path: &str, body: Value) -> TestResponse {
        w.server
            .post(path)
            .add_header(
                axum::http::HeaderName::from_static("x-internal-secret"),
                axum::http::HeaderValue::from_static(SECRET),
            )
            .json(&body)
            .await
    }

    fn google(uid: &str, email: &str) -> Value {
        json!({ "firebase_uid": uid, "email": email, "email_verified": true, "provider": "google.com" })
    }

    async fn exchange(w: &World, body: Value) -> (StatusCode, Value) {
        let r = internal(w, "/v1/internal/auth/exchange-platform", body).await;
        (r.status_code(), r.json())
    }

    async fn sign_in(w: &World, uid: &str, email: &str) -> Value {
        let (status, body) = exchange(w, google(uid, email)).await;
        assert_eq!(status, 200, "{body}");
        body["data"].clone()
    }

    fn text(v: &Value, key: &str) -> String {
        v[key].as_str().expect(key).to_owned()
    }

    async fn refresh(w: &World, token: &str) -> (StatusCode, Value) {
        let r = w.server.post("/v1/auth/refresh").json(&json!({ "refresh_token": token })).await;
        (r.status_code(), r.json())
    }

    async fn get(w: &World, path: &str, token: &str) -> (StatusCode, Value) {
        let r = w.server.get(path)
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
            .await;
        (r.status_code(), r.json())
    }

    fn access(w: &World, v: &Value) -> Claims {
        w.jwt.validate_any_access_token(&text(v, "access_token")).expect("access token").claims
    }

    fn renewal(w: &World, v: &Value) -> RefreshClaims {
        w.jwt.validate_refresh_token(&text(v, "refresh_token")).expect("refresh token").claims
    }

    #[tokio::test]
    async fn an_owner_signs_in_with_google() {
        let w = world();
        let id = w.staff.add("owner@example.test", StaffLevel::Owner);
        let tokens = sign_in(&w, "uid-1", " Owner@Example.TEST ").await;
        assert_eq!((tokens["expires_in"].as_i64(), tokens["token_type"].as_str()), (Some(900), Some("Bearer")));

        let claims = access(&w, &tokens);
        assert!(claims.platform && claims.tenant_id.is_nil());
        assert_eq!((claims.user_id, claims.exp - claims.iat), (id, 900));
        assert_eq!(claims.permissions, ["platform:review", "platform:manage"]);
        let refresh = renewal(&w, &tokens);
        assert!(refresh.platform && refresh.tenant_id.is_nil());
        assert_eq!(refresh.exp - refresh.iat, 43_200);

        let (status, body) = get(&w, "/v1/platform/me", &text(&tokens, "access_token")).await;
        assert_eq!(status, 200);
        assert_eq!(body, json!({ "data": { "id": id, "email": "owner@example.test", "level": "owner" } }));
    }

    #[tokio::test]
    async fn every_refusal_looks_the_same() {
        let w = world();
        w.staff.add("owner@example.test", StaffLevel::Owner);
        w.staff.add("other@example.test", StaffLevel::Reviewer);
        let gone = w.staff.add("gone@example.test", StaffLevel::Reviewer);
        w.staff.change(gone, |s| s.active = false);
        sign_in(&w, "uid-1", "owner@example.test").await;

        let mut bodies = vec![
            google("uid-9", "nobody@example.test"),
            google("uid-9", "gone@example.test"),
            google("uid-2", "owner@example.test"),
            google("uid-1", "other@example.test"),
            google("", "other@example.test"),
        ];
        for provider in ["facebook.com", "password", "Google.com", ""] {
            let mut body = google("uid-1", "owner@example.test");
            body["provider"] = provider.into();
            bodies.push(body);
        }
        let mut unproven = google("uid-1", "owner@example.test");
        unproven["email_verified"] = false.into();
        bodies.push(unproven);

        let want = json!({ "error": {
            "code": "FORBIDDEN",
            "message": "Forbidden: insufficient permissions for platform_refused",
        } });
        for body in bodies {
            let sent = body.to_string();
            assert_eq!(exchange(&w, body).await, (StatusCode::FORBIDDEN, want.clone()), "{sent}");
        }
        sign_in(&w, "uid-1", "owner@example.test").await;
    }

    #[tokio::test]
    async fn an_address_with_other_than_ascii_letters_is_nobody() {
        let w = world();
        w.staff.add("kim@example.test", StaffLevel::Owner);
        // The Kelvin sign, which lower-cases to an ordinary `k`.
        let email = "\u{212A}im@example.test";
        let r = internal(&w, "/v1/internal/platform/lookup", json!({ "email": email })).await;
        assert_eq!(r.json::<Value>(), json!({ "data": { "staff": false } }));
        assert_eq!(exchange(&w, google("uid-1", email)).await.0, 403);
        sign_in(&w, "uid-1", "KIM@example.test").await;
    }

    #[tokio::test]
    async fn lookup_says_who_is_platform_staff() {
        let w = world();
        w.staff.add("owner@example.test", StaffLevel::Owner);
        let gone = w.staff.add("gone@example.test", StaffLevel::Reviewer);
        w.staff.change(gone, |s| s.active = false);
        for (email, staff) in [(" OWNER@example.test", true), ("gone@example.test", false), ("x@example.test", false)] {
            let r = internal(&w, "/v1/internal/platform/lookup", json!({ "email": email })).await;
            assert_eq!(r.status_code(), 200);
            assert_eq!(r.json::<Value>(), json!({ "data": { "staff": staff } }), "{email}");
        }
    }

    #[tokio::test]
    async fn the_platform_internal_routes_need_the_shared_secret() {
        let w = world();
        for path in ["/v1/internal/platform/lookup", "/v1/internal/auth/exchange-platform"] {
            let r = w.server.post(path).json(&google("uid-1", "owner@example.test")).await;
            assert_eq!(r.status_code(), 401, "{path}");
        }
    }

    #[tokio::test]
    async fn refresh_keeps_the_platform_and_its_end() {
        let w = world();
        let id = w.staff.add("owner@example.test", StaffLevel::Owner);
        let first = sign_in(&w, "uid-1", "owner@example.test").await;
        w.staff.change(id, |s| s.level = StaffLevel::Reviewer);

        let (status, body) = refresh(&w, &text(&first, "refresh_token")).await;
        assert_eq!(status, 200, "{body}");
        let next = body["data"].clone();
        let claims = access(&w, &next);
        assert!(claims.platform && claims.tenant_id.is_nil());
        assert_eq!(claims.permissions, ["platform:review"]);
        assert_eq!(claims.exp - claims.iat, 900);
        let (old, new) = (renewal(&w, &first), renewal(&w, &next));
        assert!(new.platform);
        assert_eq!((new.exp, new.session_id()), (old.exp, old.session_id()));
        assert_ne!(new.jti, old.jti);
    }

    #[tokio::test]
    async fn an_access_token_does_not_outlast_the_sign_in() {
        let w = world();
        let id = w.staff.add("owner@example.test", StaffLevel::Owner);
        let nearly_over = w.jwt.issue_refresh_token(RefreshClaims::for_platform(id, 100)).expect("token");
        let (status, body) = refresh(&w, &nearly_over).await;
        assert_eq!(status, 200, "{body}");
        let next = body["data"].clone();
        assert!(access(&w, &next).exp <= renewal(&w, &next).exp);
        assert!(next["expires_in"].as_i64().expect("expires_in") <= 100);

        let over = w.jwt.issue_refresh_token(RefreshClaims::for_platform(id, -5)).expect("token");
        assert_eq!(refresh(&w, &over).await.0, 401);
    }

    #[tokio::test]
    async fn a_removed_person_cannot_refresh_or_call() {
        let w = world();
        let id = w.staff.add("owner@example.test", StaffLevel::Owner);
        let tokens = sign_in(&w, "uid-1", "owner@example.test").await;
        w.staff.change(id, |s| s.active = false);
        assert_eq!(refresh(&w, &text(&tokens, "refresh_token")).await.0, 401);
        assert_eq!(get(&w, "/v1/platform/me", &text(&tokens, "access_token")).await.0, 403);
    }

    #[tokio::test]
    async fn the_company_sign_in_of_the_same_person_is_unchanged() {
        let w = world();
        w.staff.add("owner@example.test", StaffLevel::Owner);
        let platform = sign_in(&w, "uid-1", "owner@example.test").await;
        let r = internal(&w, "/v1/internal/auth/exchange-firebase", json!({
            "firebase_uid": "uid-1", "email": "owner@example.test", "email_verified": true, "role": "admin",
        })).await;
        assert_eq!(r.status_code(), 200);
        let company = r.json::<Value>()["data"].clone();
        let claims = access(&w, &company);
        assert!(!claims.platform);
        assert_eq!(claims.tenant_id, w.company.id.inner());

        let (status, body) = refresh(&w, &text(&company, "refresh_token")).await;
        assert_eq!(status, 200, "{body}");
        assert!(!access(&w, &body["data"]).platform);

        // Neither kind of token works on the other's routes.
        let (status, body) = get(&w, "/v1/platform/me", &text(&company, "access_token")).await;
        assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("COMPANY_SESSION")));
        let (status, body) = get(&w, "/v1/users/me", &text(&platform, "access_token")).await;
        assert_eq!((status, body["error"]["code"].as_str()), (StatusCode::FORBIDDEN, Some("PLATFORM_SESSION")));
    }

    #[tokio::test]
    async fn a_platform_refresh_needs_the_session_store() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let silent_url = format!("redis://{}", silent.local_addr().expect("addr"));
        // Refused, never answering, and gone between the two checks.
        for redis in ["redis://127.0.0.1:9999".to_owned(), silent_url, session_store(1)] {
            let w = world_on(&redis);
            w.staff.add("owner@example.test", StaffLevel::Owner);
            let platform = sign_in(&w, "uid-1", "owner@example.test").await;

            let (status, body) = refresh(&w, &text(&platform, "refresh_token")).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{redis}: {body}");
            assert_eq!(body["error"]["code"], "SERVICE_UNAVAILABLE");
            assert!(body.get("data").is_none(), "{body}");

            let r = internal(&w, "/v1/internal/auth/exchange-firebase", json!({
                "firebase_uid": "uid-1", "email": "owner@example.test", "email_verified": true, "role": "admin",
            })).await;
            let company = r.json::<Value>()["data"].clone();
            assert_eq!(refresh(&w, &text(&company, "refresh_token")).await.0, 200, "{redis}");
        }
    }

    // ── Companies, people and settings ──────────────────────────────────────
    // Everything here is answered before the database is asked.

    const ANY_ID: &str = "7b2f0c9e-4a1d-4f7b-9a52-2d4c1e8f6a10";

    /// Method, path, body, and whether only an owner may.
    fn routes() -> Vec<(&'static str, String, Value, bool)> {
        let company = format!("/v1/platform/companies/{ANY_ID}");
        vec![
            ("GET", "/v1/platform/me".into(), Value::Null, false),
            ("GET", "/v1/platform/companies".into(), Value::Null, false),
            ("GET", company.clone(), Value::Null, false),
            ("POST", format!("{company}/approve"), json!({}), false),
            ("POST", format!("{company}/reject"), json!({ "reason": "No licence" }), false),
            ("POST", format!("{company}/restrict"), json!({ "reason": "Unpaid" }), true),
            ("POST", format!("{company}/close"), json!({ "reason": "Asked to", "confirm_name": "Acme" }), true),
            ("POST", format!("{company}/reopen"), json!({ "reason": "Paid" }), true),
            ("PUT", format!("{company}/plan"), json!({ "plan": "growth", "trial_ends_on": null, "reason": "Agreed" }), true),
            ("GET", "/v1/platform/staff".into(), Value::Null, true),
            ("POST", "/v1/platform/staff".into(), json!({ "email": "new@example.test", "level": "owner" }), true),
            ("PUT", format!("/v1/platform/staff/{ANY_ID}"), json!({ "level": "owner", "active": true }), true),
            ("GET", "/v1/platform/settings".into(), Value::Null, false),
            ("PUT", "/v1/platform/settings".into(), json!({ "review_new_companies": true }), true),
        ]
    }

    async fn call(w: &World, method: &str, path: &str, body: &Value, token: &str) -> (StatusCode, Value) {
        let mut request = RequestBuilder::new(w.server.app.clone(), method, path)
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        if !body.is_null() {
            request = request.json(body);
        }
        let r = request.await;
        (r.status_code(), r.json())
    }

    async fn token_of(w: &World, level: StaffLevel) -> String {
        w.staff.add("staff@example.test", level);
        text(&sign_in(w, "uid-1", "staff@example.test").await, "access_token")
    }

    #[tokio::test]
    async fn a_company_token_gets_no_platform_route() {
        let w = world();
        let token = mint_admin_token(&w.jwt, w.company.id.inner(), uuid::Uuid::new_v4(), "pf-acme");
        for (method, path, body, _) in routes() {
            let (status, answer) = call(&w, method, &path, &body, &token).await;
            assert_eq!(
                (status, answer["error"]["code"].as_str()),
                (StatusCode::FORBIDDEN, Some("COMPANY_SESSION")),
                "{method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn a_reviewer_is_refused_what_only_an_owner_may() {
        let w = world();
        let token = token_of(&w, StaffLevel::Reviewer).await;
        let approve = format!("/v1/platform/companies/{ANY_ID}/approve");
        let mut refused: Vec<_> = routes()
            .into_iter()
            .filter(|r| r.3)
            .map(|(method, path, body, _)| (method, path, body))
            .collect();
        for body in [json!({ "plan": "starter" }), json!({ "trial_ends_on": "2099-01-01" }), json!({ "currency": "PHP" })] {
            refused.push(("POST", approve.clone(), body));
        }
        for (method, path, body) in refused {
            let (status, answer) = call(&w, method, &path, &body, &token).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} {body}");
            assert_eq!(
                answer["error"]["message"],
                "Forbidden: insufficient permissions for platform:manage",
                "{method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn what_is_sent_is_checked() {
        let w = world();
        let token = token_of(&w, StaffLevel::Owner).await;
        let company = format!("/v1/platform/companies/{ANY_ID}");
        let long = "x".repeat(501);
        let mut bad: Vec<(&str, String, Value)> = Vec::new();
        for reason in ["", "  ab  ", long.as_str()] {
            for action in ["reject", "restrict", "reopen"] {
                bad.push(("POST", format!("{company}/{action}"), json!({ "reason": reason })));
            }
            bad.push(("POST", format!("{company}/close"), json!({ "reason": reason, "confirm_name": "Acme" })));
            bad.push(("PUT", format!("{company}/plan"), json!({ "plan": "growth", "trial_ends_on": null, "reason": reason })));
        }
        for body in [
            json!({ "plan": "gold" }),
            json!({ "trial_ends_on": "2000-01-01" }),
            json!({ "trial_ends_on": "01/02/2099" }),
            json!({ "currency": "PESO" }),
        ] {
            bad.push(("POST", format!("{company}/approve"), body));
        }
        for body in [
            json!({ "plan": "gold", "trial_ends_on": null, "reason": "Agreed" }),
            // Leaving the date out is not the same as asking for none.
            json!({ "plan": "growth", "reason": "Agreed" }),
        ] {
            bad.push(("PUT", format!("{company}/plan"), body));
        }
        for body in [
            json!({ "email": "not an address", "level": "owner" }),
            json!({ "email": "\u{212A}im@example.test", "level": "owner" }),
            json!({ "email": "new@example.test", "level": "boss" }),
        ] {
            bad.push(("POST", "/v1/platform/staff".into(), body));
        }
        bad.push(("PUT", format!("/v1/platform/staff/{ANY_ID}"), json!({ "level": "boss", "active": true })));
        bad.push(("GET", "/v1/platform/companies?state=gone".into(), Value::Null));
        // A field nobody knows is a mistake to be told about, on every body.
        for (method, path, body, _) in routes() {
            if let Value::Object(mut fields) = body {
                fields.insert("trial_end".into(), "2099-01-01".into());
                bad.push((method, path, Value::Object(fields)));
            }
        }

        for (method, path, body) in bad {
            let mut request = RequestBuilder::new(w.server.app.clone(), method, &path)
                .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
            if !body.is_null() {
                request = request.json(&body);
            }
            assert_eq!(request.await.status_code(), StatusCode::UNPROCESSABLE_ENTITY, "{method} {path} {body}");
        }
    }
}

mod audit_log {
    use super::*;
    use logisticos_auth::rbac::default_permissions_for_role;

    // That an admin reads it is tested in platform_db.rs, which has a database.
    #[tokio::test]
    async fn only_who_manages_users_reads_it() {
        let (server, jwt) = build_test_server(
            Arc::new(InMemoryTenantRepository::new()),
            Arc::new(InMemoryUserRepository::new()),
            Arc::new(InMemoryApiKeyRepository::new()),
        );
        for role in [
            "driver", "customer", "merchant", "merchant_owner", "vendor", "partner", "dispatcher",
            "finance", "readonly", "hub_scanner", "store_manager", "store_clerk",
        ] {
            let permissions = default_permissions_for_role(role).iter().map(|p| p.to_string()).collect();
            let token = jwt.issue_access_token(Claims::new(
                uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), "audit-co".into(), "starter".into(),
                format!("{role}@audit.test"), vec![role.into()], permissions, 3600,
            )).expect("token");

            let r = server.get("/v1/audit-log")
                .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
                .await;
            assert_eq!(r.status_code(), 403, "{role}");
        }
    }
}

// ─── API keys in use ────────────────────────────────────────────────────────

mod api_keys_in_use {
    use super::*;

    struct World {
        server:  TestClient,
        jwt:     Arc<JwtService>,
        tenants: Arc<InMemoryTenantRepository>,
        users:   Arc<InMemoryUserRepository>,
        keys:    Arc<InMemoryApiKeyRepository>,
        tenant:  Tenant,
        owner:   User,
    }

    fn world() -> World {
        std::env::set_var("LOGISTICOS_INTERNAL_SECRET", SECRET);
        let tenants = Arc::new(InMemoryTenantRepository::new());
        let users = Arc::new(InMemoryUserRepository::new());
        let keys = Arc::new(InMemoryApiKeyRepository::new());
        let (tenant, owner) = seed_tenant_and_owner(&tenants, &users, "keys-tenant", "password123");
        let (server, jwt) = build_test_server(tenants.clone(), users.clone(), keys.clone());
        World { server, jwt, tenants, users, keys, tenant, owner }
    }

    const SECRET: &str = "test-internal-secret";

    impl World {
        async fn create(&self, body: Value) -> (u16, Value) {
            let token = mint_admin_token(&self.jwt, self.tenant.id.inner(), self.owner.id.inner(), "keys-tenant");
            let resp = self.server.post("/v1/api-keys")
                .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())
                .json(&body).await;
            (resp.status_code().as_u16(), resp.json())
        }

        async fn key(&self, scopes: &[&str]) -> String {
            let (status, body) = self.create(json!({ "name": "Shop", "scopes": scopes })).await;
            assert_eq!(status, 200, "{body}");
            body["data"]["raw_key"].as_str().unwrap().to_owned()
        }

        async fn exchange(&self, key: &str) -> Result<Claims, u16> {
            let resp = self.server.post("/v1/internal/auth/exchange-api-key")
                .add_header(
                    axum::http::HeaderName::from_static(logisticos_auth::internal::HEADER),
                    axum::http::HeaderValue::from_static(SECRET),
                )
                .json(&json!({ "key": key })).await;
            if resp.status_code().as_u16() != 200 {
                return Err(resp.status_code().as_u16());
            }
            let body: Value = resp.json();
            let token = body["access_token"].as_str().unwrap();
            Ok(self.jwt.validate_access_token(token).expect("a company token").claims)
        }
    }

    #[tokio::test]
    async fn a_key_works_in_its_makers_name_with_its_own_scopes_only() {
        let w = world();
        let key = w.key(&["shipments:create", "shipments:read"]).await;
        let claims = w.exchange(&key).await.expect("accepted");
        assert_eq!((claims.tenant_id, claims.user_id), (w.tenant.id.inner(), w.owner.id.inner()));
        assert_eq!(claims.permissions, ["shipments:create", "shipments:read"]);
        assert_eq!(claims.roles, ["merchant"]);
        assert!(claims.exp - claims.iat <= 120);
        assert!(w.keys.keys.lock().unwrap()[0].last_used_at.is_some());
    }

    #[tokio::test]
    async fn without_the_internal_secret_nothing_is_exchanged() {
        let w = world();
        let key = w.key(&["shipments:read"]).await;
        let resp = w.server.post("/v1/internal/auth/exchange-api-key").json(&json!({ "key": key })).await;
        assert_eq!(resp.status_code().as_u16(), 401);
    }

    #[tokio::test]
    async fn a_key_stops_when_it_its_maker_or_its_company_does() {
        let w = world();
        let key = w.key(&["shipments:read"]).await;
        assert_eq!(w.exchange("lsk_live_00000000000000000000000000000000").await.err(), Some(401));

        w.users.users.lock().unwrap()[0].is_active = false;
        assert_eq!(w.exchange(&key).await.err(), Some(401), "its maker left");
        w.users.users.lock().unwrap()[0].is_active = true;

        w.tenants.tenants.lock().unwrap()[0].is_active = false;
        assert_eq!(w.exchange(&key).await.err(), Some(401), "the company closed");
        w.tenants.tenants.lock().unwrap()[0].is_active = true;
        assert!(w.exchange(&key).await.is_ok());

        w.keys.keys.lock().unwrap()[0].expires_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
        assert_eq!(w.exchange(&key).await.err(), Some(401), "it ended");
        w.keys.keys.lock().unwrap()[0].expires_at = None;

        w.keys.keys.lock().unwrap()[0].is_active = false;
        assert_eq!(w.exchange(&key).await.err(), Some(401), "it was revoked");
    }

    #[tokio::test]
    async fn a_key_loses_what_its_maker_loses() {
        let w = world();
        let key = w.key(&["shipments:create", "shipments:read"]).await;
        w.users.users.lock().unwrap()[0].roles = vec!["dispatcher".into()];
        assert_eq!(w.exchange(&key).await.expect("accepted").permissions, ["shipments:read"]);
    }

    #[tokio::test]
    async fn a_key_from_before_makers_were_kept_does_not_work() {
        let w = world();
        let key = w.key(&["shipments:read"]).await;
        w.keys.keys.lock().unwrap()[0].created_by = None;
        assert_eq!(w.exchange(&key).await.err(), Some(401));
    }

    #[tokio::test]
    async fn a_key_cannot_be_given_more_than_keys_may_have() {
        let w = world();
        for scopes in [json!([]), json!(["*"]), json!(["users:manage"]), json!(["shipments:read", "shipments:write"])] {
            assert_eq!(w.create(json!({ "name": "K", "scopes": scopes })).await.0, 422, "{scopes}");
        }
        for body in [
            json!({ "name": "", "scopes": ["shipments:read"] }),
            json!({ "name": "K", "scopes": ["shipments:read"], "expires_in_days": 0 }),
            json!({ "name": "K", "scopes": ["shipments:read"], "expires_in_days": 4_000_000_000_u32 }),
        ] {
            assert_eq!(w.create(body.clone()).await.0, 422, "{body}");
        }
        assert!(w.keys.keys.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_stored_hash_is_not_shown() {
        let w = world();
        w.key(&["shipments:read"]).await;
        let token = mint_admin_token(&w.jwt, w.tenant.id.inner(), w.owner.id.inner(), "keys-tenant");
        let resp = w.server.get("/v1/api-keys")
            .add_header(axum::http::header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap()).await;
        let body: Value = resp.json();
        assert!(body["data"][0]["key_prefix"].is_string());
        assert!(body["data"][0].get("key_hash").is_none());
    }
}
