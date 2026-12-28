//! Platform changes to companies, people and switches against a real database.
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use http_body_util::BodyExt;
use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::default_permissions_for_role};
use logisticos_errors::{AppError, AppResult};
use logisticos_events::{producer::KafkaProducer, topics::TENANT_FINALIZED};
use redis::AsyncCommands;
use logisticos_identity::api::http::{router, AppState};
use logisticos_identity::application::commands::{
    AddStaffCommand, ApproveCompanyCommand, ChangeStaffCommand, CloseCompanyCommand, ReasonCommand,
    SetPlanCommand,
};
use logisticos_identity::application::services::{
    ApiKeyService, AuthService, InvitationService, PlatformAuthService, PlatformService, ProfileService,
    TenantService,
};
use logisticos_identity::domain::entities::{Company, CompanyState, PlatformActor, StaffLevel};
use logisticos_identity::domain::repositories::PlatformStaffRepository;
use logisticos_identity::infrastructure::{
    cache::{company_blocks::{CompanyBlocks, BLOCKED_COMPANIES}, RedisCache},
    db::*,
    external::email::LogEmailAdapter,
};
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::mocking::MockCluster;
use sqlx::PgPool;
use tokio::sync::{Mutex, MutexGuard};
use tower::ServiceExt;
use uuid::Uuid;

/// People and switches are shared by the whole database.
static PEOPLE: Mutex<()> = Mutex::const_new(());

use CompanyState::{Active, Closed, Draft, Rejected, Restricted, UnderReview};

const STATES: [CompanyState; 6] = [Draft, UnderReview, Rejected, Active, Restricted, Closed];
const CHANGES: [&str; 6] = ["approve", "reject", "restrict", "close", "reopen", "plan"];

struct World {
    service: PlatformService,
    pool:    PgPool,
    brokers: String,
    _broker: MockCluster<'static, rdkafka::producer::DefaultProducerContext>,
}

const NO_REDIS: &str = "redis://127.0.0.1:9999";

fn blocks(pool: &PgPool, url: &str) -> Arc<CompanyBlocks> {
    Arc::new(CompanyBlocks::new(Arc::new(PlatformRepo::new(pool.clone())), url).expect("redis url"))
}

/// Unset is allowed on a developer's machine only.
fn redis_url() -> Option<String> {
    let url = std::env::var("REDIS_URL").ok();
    assert!(url.is_some() || std::env::var("CI").is_err(), "REDIS_URL is unset while CI is set.");
    url
}

async fn world() -> Option<World> {
    let Ok(db) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set; these tests must not be skipped here.");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = PgPool::connect(&db).await.expect("connect");
    let broker = MockCluster::new(1).expect("mock broker");
    broker.create_topic(TENANT_FINALIZED, 1, 1).expect("topic");
    let brokers = broker.bootstrap_servers();
    let service = PlatformService::new(
        Arc::new(PlatformRepo::new(pool.clone())),
        Arc::new(KafkaProducer::new(&brokers).expect("producer")),
        blocks(&pool, &redis_url().unwrap_or_else(|| NO_REDIS.into())),
    );
    Some(World { service, pool, brokers, _broker: broker })
}

fn actor(level: StaffLevel) -> PlatformActor {
    PlatformActor {
        id: Uuid::new_v4(),
        email: "staff@example.test".into(),
        level,
        ip: Some("203.0.113.9".into()),
    }
}

fn approval(plan: Option<&str>, trial_ends_on: Option<&str>, currency: Option<&str>) -> ApproveCompanyCommand {
    ApproveCompanyCommand {
        plan: plan.map(Into::into),
        trial_ends_on: trial_ends_on.map(Into::into),
        currency: currency.map(Into::into),
    }
}

fn because(reason: &str) -> ReasonCommand {
    ReasonCommand { reason: reason.into() }
}

fn address() -> String {
    format!("s-{}@example.test", Uuid::new_v4().simple())
}

/// The service as it is served. Nothing here reaches Redis or Kafka, so neither
/// has to be running.
fn app(pool: &PgPool, jwt: Arc<JwtService>) -> Arc<AppState> {
    let cache = Arc::new(RedisCache::new("redis://127.0.0.1:9999").expect("redis url"));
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
            blocks(pool, NO_REDIS),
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

/// Everything a change could touch, as one comparable value.
async fn row(w: &World, id: Uuid) -> serde_json::Value {
    sqlx::query_scalar("SELECT to_jsonb(t) FROM identity.tenants t WHERE id = $1")
        .bind(id).fetch_one(&w.pool).await.expect("row")
}

impl World {
    /// An owner with a row of their own, who has not signed in.
    async fn owner(&self) -> PlatformActor {
        let owner = PlatformActor { email: address(), ..actor(StaffLevel::Owner) };
        sqlx::query("INSERT INTO identity.platform_staff (id, email, level) VALUES ($1, $2, 'owner')")
            .bind(owner.id).bind(&owner.email).execute(&self.pool).await.expect("owner");
        owner
    }

    async fn signed_in(&self, person: &PlatformActor) {
        let linked = PgPlatformStaffRepository::new(self.pool.clone())
            .bind_sign_in(person.id, &Uuid::new_v4().to_string()).await.expect("bind");
        assert!(linked);
    }

    async fn company_named(&self, name: &str, state: CompanyState) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO identity.tenants (id, name, slug, owner_email) VALUES ($1, $2, $3, 'o@example.test')")
            .bind(id).bind(name).bind(format!("t-{}", id.simple()))
            .execute(&self.pool).await.expect("tenant");
        let set = match state {
            Draft       => "status = 'draft'",
            UnderReview => "status = 'draft', review = 'waiting', submitted_at = now()",
            Rejected    => "status = 'draft', review = 'rejected', review_note = 'No licence'",
            Active      => "status = 'active'",
            Restricted  => "restricted_at = now(), restriction_note = 'Unpaid'",
            Closed      => "is_active = FALSE",
        };
        sqlx::query(&format!("UPDATE identity.tenants SET {set} WHERE id = $1"))
            .bind(id).execute(&self.pool).await.expect("state");
        id
    }

    async fn company(&self, state: CompanyState) -> Uuid {
        self.company_named("Acme", state).await
    }

    async fn user(&self, tenant: Uuid, role: &str, active: bool) {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO identity.users
                 (id, tenant_id, email, password_hash, first_name, last_name, roles, email_verified, is_active)
             VALUES ($1, $2, $3, 'x', 'F', 'L', ARRAY[$4], TRUE, $5)",
        )
        .bind(id).bind(tenant).bind(format!("u-{}@example.test", id.simple())).bind(role).bind(active)
        .execute(&self.pool).await.expect("user");
    }

    async fn read(&self, id: Uuid) -> Company {
        self.service.company(id).await.expect("company").0
    }

    async fn log_rows(&self, id: Uuid) -> usize {
        self.service.company(id).await.expect("company").1.len()
    }

    async fn apply(&self, change: &str, actor: &PlatformActor, id: Uuid) -> AppResult<Company> {
        let s = &self.service;
        match change {
            "approve"  => s.approve(actor, id, approval(None, None, None)).await,
            "reject"   => s.reject(actor, id, because("No licence")).await,
            "restrict" => s.restrict(actor, id, because("Unpaid")).await,
            "close"    => {
                let cmd = CloseCompanyCommand { reason: "Asked to".into(), confirm_name: "Acme".into() };
                s.close(actor, id, cmd).await
            }
            "reopen"   => s.reopen(actor, id, because("Paid")).await,
            _          => {
                let cmd = SetPlanCommand {
                    plan: "growth".into(),
                    trial_ends_on: Some("2099-01-31".into()),
                    reason: "Agreed".into(),
                };
                s.set_plan(actor, id, cmd).await
            }
        }
    }

    fn finalized_events(&self) -> i64 {
        let consumer: BaseConsumer = rdkafka::ClientConfig::new()
            .set("bootstrap.servers", &self.brokers)
            .set("group.id", "count")
            .create()
            .expect("consumer");
        let (low, high) = consumer
            .fetch_watermarks(TENANT_FINALIZED, 0, Duration::from_secs(10))
            .expect("watermarks");
        high - low
    }
}

#[tokio::test]
async fn every_change_only_from_its_state() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    for change in CHANGES {
        for state in STATES {
            let id = w.company(state).await;
            let before = row(&w, id).await;
            let result = w.apply(change, &owner, id).await;
            let target = match (change, state) {
                ("approve", UnderReview) => Some(Active),
                ("reject", UnderReview) => Some(Rejected),
                ("restrict", Active) => Some(Restricted),
                ("close", Active | Restricted) => Some(Closed),
                ("reopen", Restricted | Closed) => Some(Active),
                ("plan", Active | Restricted) => Some(state),
                _ => None,
            };
            match (target, result) {
                (Some(target), Ok(company)) => {
                    assert_eq!(company.summary.state, target, "{change} from {state:?}");
                    assert_eq!(w.log_rows(id).await, 1, "{change} from {state:?}");
                }
                (None, Err(AppError::Conflict(message))) => {
                    assert!(message.ends_with(&format!(" {}.", state.as_str())), "{message}");
                    assert_eq!(row(&w, id).await, before, "{change} from {state:?}");
                    assert_eq!(w.log_rows(id).await, 0);
                }
                (_, other) => panic!("{change} from {state:?}: {other:?}"),
            }
        }
    }
    let missing = w.apply("approve", &owner, Uuid::new_v4()).await;
    assert!(matches!(missing, Err(AppError::NotFound { .. })), "{missing:?}");
}

#[tokio::test]
async fn each_change_writes_its_columns_and_its_history() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;

    let company = w.apply("restrict", &owner, id).await.expect("restrict");
    assert_eq!(company.restriction_note.as_deref(), Some("Unpaid"));

    let wrong = CloseCompanyCommand { reason: "Asked to".into(), confirm_name: "acme".into() };
    let refused = w.service.close(&owner, id, wrong).await;
    assert!(matches!(refused, Err(AppError::Validation(_))), "{refused:?}");
    assert_eq!(w.log_rows(id).await, 1);

    let before = row(&w, id).await;
    let spaced = CloseCompanyCommand { reason: "Asked to".into(), confirm_name: " Acme ".into() };
    w.service.close(&owner, id, spaced).await.expect("close");
    let after = row(&w, id).await;
    assert_eq!(after["is_active"], false);
    for column in ["status", "review", "restricted_at", "restriction_note", "trial_ends_at"] {
        assert_eq!(after[column], before[column], "{column}");
    }

    let company = w.apply("reopen", &owner, id).await.expect("reopen");
    assert_eq!((company.summary.state, company.restriction_note), (Active, None));

    let (_, history) = w.service.company(id).await.expect("company");
    let actions: Vec<&str> = history.iter().map(|h| h.action.as_str()).collect();
    assert_eq!(actions, ["company.reopened", "company.closed", "company.restricted"]);
    let closed = &history[1];
    assert_eq!(closed.actor_email, owner.email);
    assert_eq!((closed.reason.as_deref(), closed.ip.as_deref()), (Some("Asked to"), Some("203.0.113.9")));
    let (old, new) = (closed.old_value.as_ref().expect("old"), closed.new_value.as_ref().expect("new"));
    assert_eq!(old, &serde_json::json!({ "state": "restricted", "is_active": true }));
    assert_eq!(new, &serde_json::json!({ "state": "closed", "is_active": false }));
    let staff_id: Uuid = sqlx::query_scalar("SELECT staff_id FROM identity.platform_log WHERE id = $1")
        .bind(closed.id).fetch_one(&w.pool).await.expect("staff id");
    assert_eq!(staff_id, owner.id);
}

#[tokio::test]
async fn reopening_forgets_the_review_note() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Rejected).await;
    sqlx::query("UPDATE identity.tenants SET is_active = FALSE WHERE id = $1")
        .bind(id).execute(&w.pool).await.expect("close");
    let company = w.apply("reopen", &owner, id).await.expect("reopen");
    assert_eq!((company.summary.state, company.review_note), (Active, None));
}

#[tokio::test]
async fn a_trial_that_has_ended_keeps_its_date_when_the_plan_changes() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;
    sqlx::query("UPDATE identity.tenants SET trial_ends_at = '2020-05-05T23:59:59Z' WHERE id = $1")
        .bind(id).execute(&w.pool).await.expect("ended");
    let plan = |date: &str| SetPlanCommand {
        plan: "growth".into(),
        trial_ends_on: Some(date.into()),
        reason: "Agreed".into(),
    };

    let refused = w.service.set_plan(&owner, id, plan("2020-05-06")).await;
    assert!(matches!(refused, Err(AppError::Validation(_))), "{refused:?}");
    assert_eq!(w.log_rows(id).await, 0);

    let company = w.service.set_plan(&owner, id, plan("2020-05-05")).await.expect("plan");
    assert_eq!(company.summary.plan, "growth");
    assert!(company.summary.trial_ended);
}

#[tokio::test]
async fn two_reviewers_at_once() {
    let Some(w) = world().await else { return };
    let (a, b) = (actor(StaffLevel::Reviewer), actor(StaffLevel::Reviewer));
    for _ in 0..5 {
        let id = w.company(UnderReview).await;
        let (x, y) = tokio::join!(w.apply("approve", &a, id), w.apply("reject", &b, id));
        assert!(x.is_ok() != y.is_ok(), "{x:?} / {y:?}");
        assert!(matches!(x.and(y), Err(AppError::Conflict(_))));
        assert_eq!(w.log_rows(id).await, 1);
    }
}

#[tokio::test]
async fn approve_sets_plan_and_trial() {
    let Some(w) = world().await else { return };
    let id = w.company(UnderReview).await;
    sqlx::query("UPDATE identity.tenants SET subscription_tier = 'growth' WHERE id = $1")
        .bind(id).execute(&w.pool).await.expect("tier");
    let today = chrono::Utc::now().date_naive();

    let company = w.apply("approve", &actor(StaffLevel::Reviewer), id).await.expect("approve");

    assert_eq!(company.summary.plan, "starter");
    let ends = company.summary.trial_ends_at.expect("trial");
    assert_eq!(ends.date_naive(), today + chrono::Days::new(30));
    assert_eq!(ends.format("%H:%M:%S").to_string(), "23:59:59");
    assert!(!company.summary.trial_ended);
    assert_eq!(company.review_note, None);
    let (_, history) = w.service.company(id).await.expect("company");
    assert_eq!(history[0].reason, None);
    assert_eq!(history[0].old_value.as_ref().expect("old")["plan"], "growth");
    assert_eq!(history[0].new_value.as_ref().expect("new")["plan"], "starter");
    assert_eq!(row(&w, id).await["subscription_tier"], "starter");
    assert_eq!(w.finalized_events(), 1);

    let second = w.company(UnderReview).await;
    let cmd = approval(Some("business"), Some("2099-03-05"), Some("AED"));
    let by = w.owner().await;
    let company = w.service.approve(&by, second, cmd).await.expect("approve");
    assert_eq!((company.summary.plan.as_str(), company.currency.as_deref()), ("business", Some("AED")));
    assert_eq!(company.summary.trial_ends_at.expect("trial").to_rfc3339(), "2099-03-05T23:59:59+00:00");
    assert_eq!(w.finalized_events(), 2);

    // A second approval changes nothing and announces nothing.
    assert!(w.apply("approve", &by, second).await.is_err());
    assert_eq!(w.finalized_events(), 2);
}

#[tokio::test]
async fn a_reviewer_is_refused() {
    let Some(w) = world().await else { return };
    let reviewer = actor(StaffLevel::Reviewer);
    let active = w.company(Active).await;
    for change in ["restrict", "close", "reopen", "plan"] {
        let r = w.apply(change, &reviewer, active).await;
        assert!(matches!(r, Err(AppError::Forbidden { .. })), "{change}: {r:?}");
    }
    let waiting = w.company(UnderReview).await;
    let r = w.service.approve(&reviewer, waiting, approval(Some("starter"), None, None)).await;
    assert!(matches!(r, Err(AppError::Forbidden { .. })), "{r:?}");
    assert!(matches!(w.service.staff(&reviewer).await, Err(AppError::Forbidden { .. })));
    let add = AddStaffCommand { email: address(), level: "owner".into() };
    assert!(matches!(w.service.add_staff(&reviewer, add).await, Err(AppError::Forbidden { .. })));
    let change = ChangeStaffCommand { level: "owner".into(), active: true };
    let r = w.service.change_staff(&reviewer, Uuid::new_v4(), change).await;
    assert!(matches!(r, Err(AppError::Forbidden { .. })), "{r:?}");
    let r = w.service.set_review_new_companies(&reviewer, true).await;
    assert!(matches!(r, Err(AppError::Forbidden { .. })), "{r:?}");
    assert_eq!(w.log_rows(active).await + w.log_rows(waiting).await, 0);
}

fn switch(level: &str, active: bool) -> ChangeStaffCommand {
    ChangeStaffCommand { level: level.into(), active }
}

impl World {
    async fn add_owner(&self, by: &PlatformActor) -> PlatformActor {
        let cmd = AddStaffCommand { email: address(), level: "owner".into() };
        let staff = self.service.add_staff(by, cmd).await.expect("add");
        PlatformActor { id: staff.id, email: staff.email, level: StaffLevel::Owner, ip: None }
    }

    async fn add_signed_in_owner(&self, by: &PlatformActor) -> PlatformActor {
        let owner = self.add_owner(by).await;
        self.signed_in(&owner).await;
        owner
    }

    async fn only(&self, _guard: &MutexGuard<'_, ()>) {
        sqlx::query("UPDATE identity.platform_staff SET active = FALSE")
            .execute(&self.pool).await.expect("clear");
    }

    async fn signed_in_owners(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM identity.platform_staff
              WHERE active AND level = 'owner' AND firebase_uid IS NOT NULL",
        )
        .fetch_one(&self.pool).await.expect("count")
    }
}

#[tokio::test]
async fn the_last_owner_stays() {
    let Some(w) = world().await else { return };
    let guard = PEOPLE.lock().await;
    for _ in 0..5 {
        w.only(&guard).await;
        let by = w.owner().await;
        let (a, b) = (w.add_signed_in_owner(&by).await, w.add_signed_in_owner(&by).await);
        let (x, y) = tokio::join!(
            w.service.change_staff(&a, b.id, switch("owner", false)),
            w.service.change_staff(&b, a.id, switch("owner", false)),
        );
        assert!(x.is_ok() != y.is_ok(), "{x:?} / {y:?}");
        // The one removed first is no longer an owner when their turn comes.
        assert!(matches!(x.and(y), Err(AppError::Forbidden { .. })));
        assert_eq!(w.signed_in_owners().await, 1);
    }

    w.only(&guard).await;
    let by = w.owner().await;
    let last = w.add_signed_in_owner(&by).await;
    for change in [switch("reviewer", true), switch("owner", false), switch("reviewer", false)] {
        let r = w.service.change_staff(&last, last.id, change).await;
        assert!(matches!(r, Err(AppError::Conflict(_))), "{r:?}");
    }
    assert_eq!(w.signed_in_owners().await, 1);
    // Keeping what they are is no loss.
    w.service.change_staff(&last, last.id, switch("owner", true)).await.expect("unchanged");
}

#[tokio::test]
async fn an_owner_who_never_signed_in_does_not_let_the_last_one_step_down() {
    let Some(w) = world().await else { return };
    let guard = PEOPLE.lock().await;
    w.only(&guard).await;
    let by = w.owner().await;
    let first = w.add_signed_in_owner(&by).await;
    let second = w.add_owner(&first).await;

    for change in [switch("reviewer", true), switch("owner", false)] {
        match w.service.change_staff(&first, first.id, change).await {
            Err(AppError::Conflict(message)) => {
                assert_eq!(message, "The platform needs at least one owner who has signed in.");
            }
            other => panic!("{other:?}"),
        }
    }
    // Removing someone who never signed in takes nothing away.
    w.service.change_staff(&first, second.id, switch("owner", false)).await.expect("remove");

    w.add_signed_in_owner(&first).await;
    w.service.change_staff(&first, first.id, switch("reviewer", true)).await.expect("step down");
    assert_eq!(w.signed_in_owners().await, 1);
}

#[tokio::test]
async fn an_owner_removed_in_the_meantime_can_no_longer_change_anything() {
    let Some(w) = world().await else { return };
    let _guard = PEOPLE.lock().await;
    let removed = w.owner().await;
    sqlx::query("UPDATE identity.platform_staff SET active = FALSE WHERE id = $1")
        .bind(removed.id).execute(&w.pool).await.expect("remove");
    let before = w.service.review_new_companies().await.expect("read");
    let email = address();

    let add = AddStaffCommand { email: email.clone(), level: "owner".into() };
    let added = w.service.add_staff(&removed, add).await;
    assert!(matches!(added, Err(AppError::Forbidden { .. })), "{added:?}");
    let changed = w.service.change_staff(&removed, removed.id, switch("owner", true)).await;
    assert!(matches!(changed, Err(AppError::Forbidden { .. })), "{changed:?}");
    let set = w.service.set_review_new_companies(&removed, !before).await;
    assert!(matches!(set, Err(AppError::Forbidden { .. })), "{set:?}");

    assert_eq!(w.service.review_new_companies().await.expect("read"), before);
    let written: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM identity.platform_staff WHERE email = $1)
              + (SELECT COUNT(*) FROM identity.platform_log WHERE staff_id = $2)",
    )
    .bind(&email).bind(removed.id).fetch_one(&w.pool).await.expect("count");
    assert_eq!(written, 0);
}

#[tokio::test]
async fn a_person_added_again_is_new_to_every_old_sign_in() {
    let Some(w) = world().await else { return };
    let _guard = PEOPLE.lock().await;
    let people = PgPlatformStaffRepository::new(w.pool.clone());
    let by = w.owner().await;
    let email = address();
    let add = |email: &str| AddStaffCommand { email: email.into(), level: "reviewer".into() };

    let first = w.service.add_staff(&by, add(&format!(" {} ", email.to_uppercase()))).await.expect("add");
    assert_eq!((first.email.as_str(), first.level.as_str(), first.active), (email.as_str(), "reviewer", true));
    let again = w.service.add_staff(&by, add(&email)).await;
    assert!(matches!(again, Err(AppError::Conflict(_))), "{again:?}");

    let mut id = first.id;
    assert!(people.bind_sign_in(id, &Uuid::new_v4().to_string()).await.expect("bind"));
    for through_add in [true, false] {
        w.service.change_staff(&by, id, switch("reviewer", false)).await.expect("remove");
        let back = if through_add {
            w.service.add_staff(&by, add(&email)).await.expect("add again")
        } else {
            w.service.change_staff(&by, id, switch("reviewer", true)).await.expect("switch on")
        };
        assert_ne!(back.id, id);
        assert!(back.active);
        assert!(people.find_active(id).await.expect("old").is_none());
        // Another account may now be linked.
        assert!(people.bind_sign_in(back.id, &Uuid::new_v4().to_string()).await.expect("bind"));
        id = back.id;
    }

    let logged: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM identity.platform_log
          WHERE tenant_id IS NULL AND new_value->>'email' = $1 AND old_value IS DISTINCT FROM new_value
          ORDER BY created_at",
    )
    .bind(&email).fetch_all(&w.pool).await.expect("log");
    assert_eq!(logged, ["staff.added", "staff.changed", "staff.added", "staff.changed", "staff.changed"]);
    assert!(w.service.staff(&by).await.expect("list").iter().any(|s| s.id == id));
    let unknown = w.service.change_staff(&by, Uuid::new_v4(), switch("reviewer", true)).await;
    assert!(matches!(unknown, Err(AppError::NotFound { .. })), "{unknown:?}");
}

#[tokio::test]
async fn the_switch_is_stored_and_logged() {
    let Some(w) = world().await else { return };
    let _guard = PEOPLE.lock().await;
    let by = w.owner().await;
    for on in [true, false] {
        w.service.set_review_new_companies(&by, on).await.expect("set");
        assert_eq!(w.service.review_new_companies().await.expect("read"), on);
    }
    let values: Vec<(serde_json::Value, serde_json::Value)> = sqlx::query_as(
        "SELECT old_value, new_value FROM identity.platform_log
          WHERE action = 'settings.changed' AND staff_id = $1 ORDER BY created_at",
    )
    .bind(by.id).fetch_all(&w.pool).await.expect("log");
    let on = |v: bool| serde_json::json!({ "review_new_companies": v });
    assert_eq!(values.len(), 2);
    assert_eq!(values[1], (on(true), on(false)));
}

#[tokio::test]
async fn the_list_agrees_with_each_state() {
    let Some(w) = world().await else { return };
    let tag = Uuid::new_v4().simple().to_string();
    let mut ids = Vec::new();
    for state in STATES {
        ids.push(w.company_named(&format!("{tag} {}", state.as_str()), state).await);
    }
    // Closed the other way.
    let suspended = w.company_named(&format!("{tag} suspended"), Active).await;
    sqlx::query("UPDATE identity.tenants SET status = 'suspended' WHERE id = $1")
        .bind(suspended).execute(&w.pool).await.expect("suspend");
    // Sent earlier than the other one under review.
    let older = w.company_named(&format!("{tag} older"), UnderReview).await;
    sqlx::query("UPDATE identity.tenants SET submitted_at = now() - interval '1 day' WHERE id = $1")
        .bind(older).execute(&w.pool).await.expect("older");

    for (state, id) in STATES.into_iter().zip(&ids) {
        let rows = w.service.companies(Some(state.as_str()), Some(&tag), None, None).await.expect("list");
        let mut got: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        assert!(rows.iter().all(|r| r.state == state), "{state:?}");
        let mut want = vec![*id];
        match state {
            Closed => want.push(suspended),
            UnderReview => want.push(older),
            _ => {}
        }
        got.sort();
        want.sort();
        assert_eq!(got, want, "{state:?}");
    }

    let all = w.service.companies(None, Some(&tag), None, None).await.expect("list");
    assert_eq!(all.len(), 8);
    assert_eq!((all[0].id, all[1].id), (older, ids[1]));
    let page = w.service.companies(None, Some(&tag), Some(2), Some(1)).await.expect("page");
    assert_eq!(page.iter().map(|r| r.id).collect::<Vec<_>>(), [all[1].id, all[2].id]);
    for wildcard in ["%", "_"] {
        let search = format!("{tag}{wildcard}");
        let rows = w.service.companies(None, Some(&search), None, None).await.expect("list");
        assert!(rows.is_empty(), "{wildcard} is matched as written");
    }

    let id = ids[3];
    for (role, active) in [
        ("admin", true), ("finance", true), ("hub_scanner", true),
        ("admin", false), ("driver", true), ("customer", true),
    ] {
        w.user(id, role, active).await;
    }
    let company = w.read(id).await;
    assert_eq!(company.summary.staff_count, 3);
    assert_eq!(company.owner_email, "o@example.test");
}

#[tokio::test]
async fn the_company_cannot_read_the_platform_log() {
    let Some(w) = world().await else { return };
    let id = w.company(Active).await;
    let by = w.owner().await;
    w.apply("restrict", &by, id).await.expect("restrict");
    // One entry of its own, so that an empty answer proves nothing.
    PgAuditLogRepository::new(w.pool.clone())
        .append(&NewAuditEntry {
            tenant_id:   id,
            actor_id:    Uuid::new_v4(),
            actor_email: "admin@example.test".into(),
            action:      "tenant.updated".into(),
            resource:    "Acme".into(),
        })
        .await
        .expect("own entry");
    let jwt = Arc::new(JwtService::new("test-only-signing-key-0123456789abcdef", 3600, 86_400));
    let permissions = default_permissions_for_role("admin").iter().map(|p| p.to_string()).collect();
    let claims = Claims::new(
        Uuid::new_v4(), id, "acme".into(), "starter".into(), "admin@example.test".into(),
        vec!["admin".into()], permissions, 3600,
    );
    let token = jwt.issue_access_token(claims).expect("token");

    let request = Request::builder()
        .uri("/v1/audit-log")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .expect("request");
    let response = router(app(&w.pool, jwt)).oneshot(request).await.expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    let actions: Vec<&str> = body["data"]
        .as_array().expect("entries").iter()
        .map(|e| e["action"].as_str().expect("action"))
        .collect();
    assert_eq!(actions, ["tenant.updated"]);
}

#[tokio::test]
async fn publish_rebuilds_a_lost_hash() {
    let (Some(w), Some(url)) = (world().await, redis_url()) else { return };
    let owner = w.owner().await;
    let (restricted, closed) = (w.company(Restricted).await, w.company(Closed).await);
    let (active, draft) = (w.company(Active).await, w.company(Draft).await);
    let suspended = w.company(Active).await;
    sqlx::query("UPDATE identity.tenants SET status = 'suspended', restricted_at = now() WHERE id = $1")
        .bind(suspended).execute(&w.pool).await.expect("suspend");

    let redis = redis::Client::open(url.as_str()).expect("redis url");
    let mut conn = redis.get_multiplexed_async_connection().await.expect("redis");
    let publisher = blocks(&w.pool, &url);
    let word = |id: Uuid| {
        let mut conn = conn.clone();
        async move {
            conn.hget::<_, _, Option<String>>(BLOCKED_COMPANIES, id.to_string()).await.expect("hget")
        }
    };

    publisher.publish().await.expect("publish");
    conn.clone().del::<_, ()>(BLOCKED_COMPANIES).await.expect("lose the hash");
    publisher.publish().await.expect("publish again");
    for (id, expected) in [
        (restricted, Some("restricted")),
        (closed, Some("closed")),
        (suspended, Some("closed")),
        (active, None),
        (draft, None),
    ] {
        assert_eq!(word(id).await.as_deref(), expected);
    }

    // A change publishes by itself and says so.
    let reopened = w.service.reopen(&owner, restricted, because("Paid")).await.expect("reopen");
    assert_eq!(reopened.in_effect, Some(true));
    assert_eq!(word(restricted).await, None);
    conn.del::<_, ()>(BLOCKED_COMPANIES).await.expect("clear");
}

#[tokio::test]
async fn a_change_is_kept_when_it_cannot_be_published() {
    let Some(w) = world().await else { return };
    let owner = w.owner().await;
    let id = w.company(Active).await;
    let pool = &w.pool;
    let service = PlatformService::new(
        Arc::new(PlatformRepo::new(pool.clone())),
        Arc::new(KafkaProducer::new(&w.brokers).expect("producer")),
        blocks(pool, NO_REDIS),
    );
    let company = service.restrict(&owner, id, because("Unpaid")).await.expect("restrict");
    assert_eq!(company.in_effect, Some(false));
    assert_eq!(w.read(id).await.summary.state, Restricted);
}

/// A database number of its own, so no other test's publish restores the hash.
fn other_keyspace(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").expect("redis url");
    let host = rest.split('/').next().unwrap_or(rest);
    format!("{scheme}://{host}/7")
}

#[tokio::test]
async fn the_loop_brings_a_lost_hash_back() {
    let (Some(w), Some(url)) = (world().await, redis_url()) else { return };
    let url = other_keyspace(&url);
    let id = w.company(Restricted).await;
    let redis = redis::Client::open(url.as_str()).expect("redis url");
    let mut conn = redis.get_multiplexed_async_connection().await.expect("redis");
    conn.del::<_, ()>(BLOCKED_COMPANIES).await.expect("clear");

    let running = tokio::spawn(blocks(&w.pool, &url).keep_published(Duration::from_millis(50)));
    // Twice: the first write, then again after the hash is lost.
    for _ in 0..2 {
        let back = async {
            while conn.hget::<_, _, Option<String>>(BLOCKED_COMPANIES, id.to_string()).await.expect("hget")
                .as_deref() != Some("restricted")
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), back).await.expect("not published");
        conn.del::<_, ()>(BLOCKED_COMPANIES).await.expect("lose the hash");
    }
    running.abort();
}
