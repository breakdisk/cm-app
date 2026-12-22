//! The contact email lookup against a real database. Needs carrier's migrations
//! applied; skipped locally without DATABASE_URL, fatal in CI.

use logisticos_carrier::domain::entities::{Carrier, SlaCommitment};
use logisticos_carrier::domain::repositories::CarrierRepository;
use logisticos_carrier::infrastructure::db::PgCarrierRepository;
use logisticos_types::TenantId;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

async fn repo() -> Option<PgCarrierRepository> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return None;
    };
    let pool = PgPoolOptions::new().max_connections(2).connect(&url).await.expect("connect");
    Some(PgCarrierRepository::new(pool))
}

#[tokio::test]
async fn a_contact_email_is_matched_within_the_tenant_ignoring_case() {
    let Some(repo) = repo().await else { return };
    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let carrier = Carrier::new(
        tenant.clone(), "Mail".into(), "MAIL".into(), "Ops@Mail.test".into(),
        SlaCommitment { on_time_target_pct: 90.0, max_delivery_days: 3, penalty_per_breach: 0 },
    );
    repo.save(&carrier).await.expect("save");

    let in_use = |t: TenantId, email: &'static str, except| {
        let repo = &repo;
        async move { repo.contact_email_in_use(&t, email, except).await.expect("query") }
    };
    assert!(in_use(tenant.clone(), " ops@MAIL.test ", None).await);
    assert!(!in_use(tenant.clone(), "ops@mail.test", Some(&carrier.id)).await);
    assert!(!in_use(tenant.clone(), "other@mail.test", None).await);
    assert!(!in_use(TenantId::from_uuid(Uuid::new_v4()), "ops@mail.test", None).await);
}
