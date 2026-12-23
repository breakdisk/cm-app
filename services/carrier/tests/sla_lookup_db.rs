//! The SLA record a delivery event updates, against a real database. Needs
//! carrier's migrations applied; skipped locally without DATABASE_URL, fatal in CI.

use chrono::{Duration, Utc};
use logisticos_carrier::domain::entities::{Carrier, SlaCommitment, SlaRecord};
use logisticos_carrier::domain::repositories::{CarrierRepository, SlaRecordRepository};
use logisticos_carrier::infrastructure::db::{PgCarrierRepository, PgSlaRecordRepository};
use logisticos_types::TenantId;
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

async fn record(pool: &PgPool, tenant: Uuid, shipment: Uuid, age_hours: i64) -> Uuid {
    let carrier = Carrier::new(
        TenantId::from_uuid(tenant),
        "Sample".into(),
        Uuid::new_v4().simple().to_string()[..8].to_uppercase(),
        format!("{}@example.test", Uuid::new_v4().simple()),
        SlaCommitment { on_time_target_pct: 90.0, max_delivery_days: 3, penalty_per_breach: 0 },
    );
    PgCarrierRepository::new(pool.clone()).save(&carrier).await.expect("save carrier");
    let mut sla = SlaRecord::new(
        tenant, carrier.id.inner(), shipment, "zone".into(), "standard".into(), Utc::now() + Duration::days(1),
    );
    sla.created_at = Utc::now() - Duration::hours(age_hours);
    PgSlaRecordRepository::new(pool.clone()).create(&sla).await.expect("create sla");
    sla.id
}

#[tokio::test]
async fn the_lookup_stays_in_the_tenant_and_takes_its_latest_record() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return;
    };
    let pool = PgPoolOptions::new().max_connections(2).connect(&url).await.expect("connect");
    let (tenant, other, shipment) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let foreign = record(&pool, other, shipment, 0).await;
    record(&pool, tenant, shipment, 5).await;
    let latest = record(&pool, tenant, shipment, 1).await;

    let repo = PgSlaRecordRepository::new(pool);
    let found = |t| {
        let repo = &repo;
        async move { repo.find_for_tenant(t, shipment).await.expect("query").map(|r| r.id) }
    };
    assert_eq!(found(tenant).await, Some(latest));
    assert_eq!(found(other).await, Some(foreign));
    assert_eq!(found(Uuid::new_v4()).await, None);
}
