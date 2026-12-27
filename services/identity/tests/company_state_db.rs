//! Company states against a real database: sending an application, and what
//! saving a company leaves alone. Skipped locally when DATABASE_URL is unset;
//! fatal in CI.

use std::sync::Arc;
use std::time::Duration;

use logisticos_events::{producer::KafkaProducer, topics::TENANT_FINALIZED};
use logisticos_identity::application::{commands::FinalizeTenantCommand, services::TenantService};
use logisticos_identity::domain::entities::{CompanyState, Tenant, TenantStatus};
use logisticos_identity::domain::repositories::{SubmitOutcome, TenantRepository};
use logisticos_identity::infrastructure::db::*;
use logisticos_types::{SubscriptionTier, TenantId};
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::mocking::MockCluster;
use sqlx::PgPool;
use tokio::sync::{Mutex, MutexGuard};

/// The review switch is one row for the whole database.
static SWITCH: Mutex<()> = Mutex::const_new(());

struct World {
    tenants: PgTenantRepository,
    pool:    PgPool,
    _switch: MutexGuard<'static, ()>,
}

async fn world(review_new_companies: bool) -> Option<World> {
    let Ok(db) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set; these tests must not be skipped here.");
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let switch = SWITCH.lock().await;
    let pool = PgPool::connect(&db).await.expect("connect");
    sqlx::query("UPDATE identity.platform_settings SET review_new_companies = $1")
        .bind(review_new_companies).execute(&pool).await.expect("switch");
    Some(World { tenants: PgTenantRepository::new(pool.clone()), pool, _switch: switch })
}

impl World {
    async fn draft(&self) -> TenantId {
        let id = TenantId::new();
        let mut tenant = Tenant::new_draft(format!("t-{}", id.inner().simple()), "o@example.test".into());
        tenant.id = id.clone();
        self.tenants.save(&tenant).await.expect("insert");
        id
    }

    async fn submit(&self, id: &TenantId, name: &str) -> SubmitOutcome {
        self.tenants.submit(id, name, "PHP", "PH").await.expect("submit")
    }

    async fn load(&self, id: &TenantId) -> Tenant {
        self.tenants.find_by_id(id).await.expect("find").expect("company")
    }

    async fn state(&self, id: &TenantId) -> CompanyState {
        self.tenants.standing(id).await.expect("standing").expect("company").state
    }

    async fn run(&self, sql: &str, id: &TenantId) {
        sqlx::query(sql).bind(id.inner()).execute(&self.pool).await.expect("sql");
    }

    /// The switch is off for every other test.
    async fn done(self) {
        sqlx::query("UPDATE identity.platform_settings SET review_new_companies = FALSE")
            .execute(&self.pool).await.expect("switch off");
    }
}

#[tokio::test]
async fn submit_waits_when_review_is_on() {
    let Some(w) = world(true).await else { return };
    let id = w.draft().await;
    assert_eq!(w.state(&id).await, CompanyState::Draft);

    assert_eq!(w.submit(&id, "Acme").await, SubmitOutcome::Sent);
    assert_eq!(w.state(&id).await, CompanyState::UnderReview);
    let sent = w.load(&id).await;
    assert_eq!((sent.status, sent.name.as_str()), (TenantStatus::Draft, "Acme"));
    assert_eq!((sent.currency.as_deref(), sent.region.as_deref()), (Some("PHP"), Some("PH")));

    assert_eq!(w.submit(&id, "Other").await, SubmitOutcome::AlreadySent);
    let same = w.load(&id).await;
    assert_eq!((same.name.as_str(), same.updated_at), ("Acme", sent.updated_at));

    w.run("UPDATE identity.tenants SET review = 'rejected', review_note = 'No licence' WHERE id = $1", &id).await;
    let standing = w.tenants.standing(&id).await.expect("standing").expect("company");
    assert_eq!((standing.state, standing.review_note.as_deref()), (CompanyState::Rejected, Some("No licence")));
    assert_eq!(w.submit(&id, "Acme").await, SubmitOutcome::Sent);
    let standing = w.tenants.standing(&id).await.expect("standing").expect("company");
    assert_eq!((standing.state, standing.review_note), (CompanyState::UnderReview, None));
    w.done().await;
}

#[tokio::test]
async fn a_rejected_company_waits_again_with_review_off() {
    let Some(w) = world(false).await else { return };
    let id = w.draft().await;
    w.run("UPDATE identity.tenants SET review = 'rejected', review_note = 'No licence' WHERE id = $1", &id).await;
    assert_eq!(w.submit(&id, "Acme").await, SubmitOutcome::Sent);
    let standing = w.tenants.standing(&id).await.expect("standing").expect("company");
    assert_eq!((standing.state, standing.review_note), (CompanyState::UnderReview, None));
    let sent = w.load(&id).await;
    assert_eq!((sent.status, sent.name.as_str()), (TenantStatus::Draft, "Acme"));
    w.done().await;
}

#[tokio::test]
async fn a_waiting_company_keeps_waiting_with_review_off() {
    let Some(w) = world(false).await else { return };
    let id = w.draft().await;
    w.run("UPDATE identity.tenants SET review = 'waiting' WHERE id = $1", &id).await;
    let before = w.load(&id).await;
    assert_eq!(w.submit(&id, "Acme").await, SubmitOutcome::AlreadySent);
    let after = w.load(&id).await;
    assert_eq!(
        (after.name, after.status, after.currency, after.updated_at),
        (before.name, TenantStatus::Draft, None, before.updated_at)
    );
    assert_eq!(w.state(&id).await, CompanyState::UnderReview);
    w.done().await;
}

#[tokio::test]
async fn a_company_under_review_cannot_be_renamed() {
    let Some(w) = world(true).await else { return };
    let id = w.draft().await;
    assert!(w.tenants.rename(&id, Some("Before")).await.expect("rename"));
    assert_eq!(w.submit(&id, "Acme").await, SubmitOutcome::Sent);
    assert!(!w.tenants.rename(&id, Some("Other")).await.expect("rename"));
    assert!(!w.tenants.rename(&id, None).await.expect("rename"));
    assert_eq!(w.load(&id).await.name, "Acme");

    // Approved by an older version, which leaves the review word behind.
    w.run("UPDATE identity.tenants SET status = 'active' WHERE id = $1", &id).await;
    assert!(w.tenants.rename(&id, Some("Other")).await.expect("rename"));
    let after = w.load(&id).await;
    assert_eq!(
        (after.name.as_str(), after.currency.as_deref(), after.region.as_deref()),
        ("Other", Some("PHP"), Some("PH"))
    );
    assert!(w.tenants.rename(&id, None).await.expect("rename"));
    assert_eq!(w.load(&id).await.name, "Other");
    w.done().await;
}

#[tokio::test]
async fn two_submits_at_once_send_one() {
    let Some(w) = world(true).await else { return };
    for _ in 0..5 {
        let id = w.draft().await;
        let (a, b) = tokio::join!(w.submit(&id, "A"), w.submit(&id, "B"));
        assert!(
            matches!(
                (a, b),
                (SubmitOutcome::Sent, SubmitOutcome::AlreadySent) | (SubmitOutcome::AlreadySent, SubmitOutcome::Sent)
            ),
            "{a:?} / {b:?}"
        );
    }
    w.done().await;
}

#[tokio::test]
async fn submit_activates_when_review_is_off() {
    let Some(w) = world(false).await else { return };
    let id = w.draft().await;
    let cluster = MockCluster::new(1).expect("mock broker");
    cluster.create_topic(TENANT_FINALIZED, 1, 1).expect("topic");
    let brokers = cluster.bootstrap_servers();
    let service = TenantService::new(
        Arc::new(PgTenantRepository::new(w.pool.clone())),
        Arc::new(PgUserRepository::new(w.pool.clone())),
        Arc::new(KafkaProducer::new(&brokers).expect("producer")),
        Arc::new(PgDriverInviteTokenRepository::new(w.pool.clone())),
    );
    let tenant = service
        .finalize_self(&id, FinalizeTenantCommand {
            business_name: "Acme".into(), currency: "PHP".into(), region: "PH".into(),
        })
        .await
        .expect("finalize");
    assert_eq!((tenant.status, tenant.name.as_str()), (TenantStatus::Active, "Acme"));
    assert_eq!(w.state(&id).await, CompanyState::Active);
    assert_eq!(w.submit(&id, "Acme Two").await, SubmitOutcome::Updated);
    assert_eq!(w.load(&id).await.name, "Acme Two");

    let consumer: BaseConsumer = rdkafka::ClientConfig::new()
        .set("bootstrap.servers", &brokers)
        .set("group.id", "count")
        .create()
        .expect("consumer");
    let (low, high) = consumer
        .fetch_watermarks(TENANT_FINALIZED, 0, Duration::from_secs(10))
        .expect("watermarks");
    assert_eq!(high - low, 1);
    w.done().await;
}

#[tokio::test]
async fn submit_does_not_wake_a_closed_company() {
    let Some(w) = world(false).await else { return };
    for close in [
        "UPDATE identity.tenants SET is_active = FALSE WHERE id = $1",
        "UPDATE identity.tenants SET status = 'suspended' WHERE id = $1",
    ] {
        let id = w.draft().await;
        w.run(close, &id).await;
        let before = w.load(&id).await;
        assert_eq!(w.submit(&id, "Acme").await, SubmitOutcome::Closed);
        let after = w.load(&id).await;
        assert_eq!(
            (after.name, after.status, after.is_active, after.currency),
            (before.name, before.status, before.is_active, None)
        );
        assert_eq!(w.state(&id).await, CompanyState::Closed);
    }
    w.done().await;
}

#[tokio::test]
async fn a_restricted_company_stays_restricted_when_it_saves_its_details() {
    let Some(w) = world(true).await else { return };
    let id = w.draft().await;
    w.run(
        "UPDATE identity.tenants SET status = 'active', restricted_at = now(),
                restriction_note = 'Late payment', trial_ends_at = now() WHERE id = $1",
        &id,
    ).await;
    assert_eq!(w.submit(&id, "Acme").await, SubmitOutcome::Updated);
    let standing = w.tenants.standing(&id).await.expect("standing").expect("company");
    assert_eq!(standing.state, CompanyState::Restricted);
    assert_eq!(standing.restriction_note.as_deref(), Some("Late payment"));
    assert!(standing.trial_ends_at.is_some());
    assert!(w.tenants.standing(&TenantId::new()).await.expect("standing").is_none());
    w.done().await;
}

#[tokio::test]
async fn a_rename_cannot_reopen_a_closed_company() {
    let Some(w) = world(false).await else { return };
    let id = w.draft().await;
    let mut loaded = w.load(&id).await;
    w.run(
        "UPDATE identity.tenants SET is_active = FALSE, status = 'suspended',
                subscription_tier = 'business' WHERE id = $1",
        &id,
    ).await;

    loaded.name = "Renamed".into();
    w.tenants.save(&loaded).await.expect("save");

    let after = w.load(&id).await;
    assert_eq!(after.name, "Renamed");
    assert_eq!(
        (after.is_active, after.status, after.subscription_tier),
        (false, TenantStatus::Suspended, SubscriptionTier::Business)
    );

    w.tenants.set_tier(&id, SubscriptionTier::Enterprise).await.expect("tier");
    let after = w.load(&id).await;
    assert_eq!(
        (after.is_active, after.status, after.subscription_tier),
        (false, TenantStatus::Suspended, SubscriptionTier::Enterprise)
    );
    w.done().await;
}
