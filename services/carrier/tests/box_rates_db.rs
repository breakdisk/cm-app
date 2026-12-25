//! Box rate cards against a real database. Needs carrier's migrations applied;
//! skipped locally without DATABASE_URL, fatal in CI.

use logisticos_carrier::domain::box_rates::BoxRates;
use logisticos_carrier::domain::entities::{Carrier, CarrierStatus, SlaCommitment};
use logisticos_carrier::domain::repositories::CarrierRepository;
use logisticos_carrier::infrastructure::db::{BoxRateRepository, PgBoxRateRepository, PgCarrierRepository};
use logisticos_types::TenantId;
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

/// A pool, a new tenant and a carrier of it.
async fn setup() -> Option<(PgPool, Uuid, Uuid)> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return None;
    };
    let pool = PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect");
    let tenant = Uuid::new_v4();
    let carrier = Carrier::new(
        TenantId::from_uuid(tenant), "Rates".into(), "RATES".into(), "ops@rates.test".into(),
        SlaCommitment { on_time_target_pct: 90.0, max_delivery_days: 3, penalty_per_breach: 0 },
    );
    PgCarrierRepository::new(pool.clone()).save(&carrier).await.expect("carrier");
    Some((pool, tenant, carrier.id.inner()))
}

fn card_json(xl: f64) -> Value {
    json!({
        "box_sizes": [ { "id": "xl", "name": "XL", "dimensions": "61×46×46 cm", "max_weight_kg": 25.5, "sort_order": 0.0 } ],
        "sea_cargo": [ { "origin": "Hawaii", "currency": "USD", "transit_days": "25–35", "prices": { "xl": xl } } ],
        "air_cargo_zones": [ { "zone_name": "Zone 1", "currency": "USD", "origins": "Japan", "rate_per_kg_usd": 10.5,
            "distance_surcharge_per_km": 0.0175, "transit_days": "2–5" } ],
        "air_cargo_fixed": { "currency": "USD", "awb_fee_usd": 25.0, "fuel_surcharge_pct": 0.18, "thc_usd": 1250.5,
            "customs_clearance_usd": 9999999.99, "min_weight_kg": 0.1, "volumetric_divisor": 5000.0 },
        "ph_delivery_zones": [], "ph_delivery_currency": "PHP", "province_zone_map": [],
        "volumetric_groups": [], "bundles": [], "addons": [], "packing": null
    })
}

fn card(xl: f64) -> BoxRates {
    serde_json::from_value(card_json(xl)).expect("card")
}

#[tokio::test]
async fn a_saved_card_reads_back_with_the_same_numbers() {
    let Some((pool, tenant, carrier)) = setup().await else { return };
    let repo = PgBoxRateRepository::new(pool.clone());
    assert!(repo.latest(tenant, carrier).await.expect("read").is_none());

    let saved = repo.append(tenant, carrier, 0, &card(120.07), Uuid::new_v4()).await.expect("save")
        .expect("version 0 is current");
    assert_eq!(saved.version, 1);

    let read = repo.latest(tenant, carrier).await.expect("read").expect("card");
    assert_eq!(read.version, 1);
    assert_eq!(serde_json::to_value(&read.rates).expect("json"), card_json(120.07));
    assert_eq!(read.saved_at, saved.saved_at);
}

#[tokio::test]
async fn saving_again_keeps_the_earlier_version() {
    let Some((pool, tenant, carrier)) = setup().await else { return };
    let repo = PgBoxRateRepository::new(pool.clone());
    let by = Uuid::new_v4();
    repo.append(tenant, carrier, 0, &card(100.0), by).await.expect("save").expect("first");
    repo.append(tenant, carrier, 1, &card(200.0), by).await.expect("save").expect("second");
    assert!(repo.append(tenant, carrier, 1, &card(300.0), by).await.expect("stale").is_none());

    let history: Vec<(i32, f64)> = sqlx::query_as(
        "SELECT version, (rates #>> '{sea_cargo,0,prices,xl}')::float8 FROM carrier.box_rate_cards
         WHERE carrier_id = $1 ORDER BY version",
    )
    .bind(carrier)
    .fetch_all(&pool)
    .await
    .expect("history");
    assert_eq!(history, vec![(1, 100.0), (2, 200.0)]);
    assert_eq!(repo.latest(tenant, carrier).await.expect("read").expect("card").version, 2);

    let changed = sqlx::query("UPDATE carrier.box_rate_cards SET version = 9 WHERE carrier_id = $1")
        .bind(carrier)
        .execute(&pool)
        .await;
    assert!(changed.is_err(), "saved versions must not change");
}

#[tokio::test]
async fn two_saves_at_once_give_one_success_and_one_conflict() {
    let Some((pool, tenant, carrier)) = setup().await else { return };
    let repo = PgBoxRateRepository::new(pool);
    let (first, second) = (card(1.0), card(2.0));
    let (a, b) = tokio::join!(
        repo.append(tenant, carrier, 0, &first, Uuid::new_v4()),
        repo.append(tenant, carrier, 0, &second, Uuid::new_v4()),
    );
    let (a, b) = (a.expect("no error"), b.expect("no error"));
    assert_ne!(a.is_some(), b.is_some(), "exactly one save wins");
}

#[tokio::test]
async fn a_save_beaten_to_its_version_is_a_conflict_not_an_error() {
    let Some((pool, tenant, carrier)) = setup().await else { return };
    let repo = PgBoxRateRepository::new(pool.clone());

    // Version 1 is written but not committed, so the save below passes its
    // version check and then meets the UNIQUE constraint.
    let mut other = pool.begin().await.expect("begin");
    sqlx::query(
        "INSERT INTO carrier.box_rate_cards (id, tenant_id, carrier_id, version, rates, created_by)
         VALUES ($1, $2, $3, 1, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(tenant)
    .bind(carrier)
    .bind(card_json(1.0))
    .bind(Uuid::new_v4())
    .execute(&mut *other)
    .await
    .expect("insert");

    let save = tokio::spawn(async move { repo.append(tenant, carrier, 0, &card(2.0), Uuid::new_v4()).await });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    other.commit().await.expect("commit");

    assert!(save.await.expect("task").expect("no error").is_none());
}

#[tokio::test]
async fn another_tenant_reads_nothing() {
    let Some((pool, tenant, carrier)) = setup().await else { return };
    let repo = PgBoxRateRepository::new(pool);
    repo.append(tenant, carrier, 0, &card(1.0), Uuid::new_v4()).await.expect("save").expect("first");
    assert!(repo.latest(Uuid::new_v4(), carrier).await.expect("read").is_none());
}

async fn partner(pool: &PgPool, tenant: Uuid, name: &str, status: CarrierStatus) -> Uuid {
    let mut carrier = Carrier::new(
        TenantId::from_uuid(tenant), name.into(), name.into(), format!("{name}@rates.test"),
        SlaCommitment { on_time_target_pct: 90.0, max_delivery_days: 3, penalty_per_breach: 0 },
    );
    carrier.status = status;
    PgCarrierRepository::new(pool.clone()).save(&carrier).await.expect("carrier");
    carrier.id.inner()
}

async fn offering(repo: &PgBoxRateRepository, tenant: Uuid) -> Vec<(Uuid, String, i32)> {
    let mut all: Vec<_> = repo.latest_for_tenant(tenant).await.expect("cards").into_iter()
        .map(|(id, name, card)| (id, name, card.version))
        .collect();
    all.sort_by(|a, b| a.1.cmp(&b.1));
    all
}

/// A card as an older release might have left it.
async fn unreadable(pool: &PgPool, tenant: Uuid, carrier: Uuid) {
    sqlx::query(
        "INSERT INTO carrier.box_rate_cards (id, tenant_id, carrier_id, version, rates, created_by)
         VALUES ($1, $2, $3, 1, '{}'::jsonb, $1)",
    )
    .bind(Uuid::new_v4())
    .bind(tenant)
    .bind(carrier)
    .execute(pool)
    .await
    .expect("insert");
}

#[tokio::test]
async fn only_the_tenants_active_partners_offer_their_latest_card() {
    let Some((pool, tenant, first)) = setup().await else { return };
    let repo = PgBoxRateRepository::new(pool.clone());
    let by = Uuid::new_v4();
    let second = partner(&pool, tenant, "SECOND", CarrierStatus::Active).await;
    let suspended = partner(&pool, tenant, "SUSPENDED", CarrierStatus::Suspended).await;
    let elsewhere = Uuid::new_v4();
    let foreign = partner(&pool, elsewhere, "FOREIGN", CarrierStatus::Active).await;
    // `setup` leaves its carrier pending verification.
    sqlx::query("UPDATE carrier.carriers SET status = 'active' WHERE id = $1")
        .bind(first).execute(&pool).await.expect("activate");
    for (t, c) in [(tenant, first), (tenant, second), (tenant, suspended), (elsewhere, foreign)] {
        repo.append(t, c, 0, &card(100.0), by).await.expect("save").expect("first");
    }
    repo.append(tenant, first, 1, &card(90.0), by).await.expect("save").expect("second");

    assert_eq!(offering(&repo, tenant).await, [
        (first, "Rates".to_owned(), 2),
        (second, "SECOND".to_owned(), 1),
    ]);
}

#[tokio::test]
async fn an_unreadable_card_does_not_hide_the_others_but_is_not_no_rates() {
    let Some((pool, tenant, _)) = setup().await else { return };
    let repo = PgBoxRateRepository::new(pool.clone());
    assert!(offering(&repo, tenant).await.is_empty());
    let broken = partner(&pool, tenant, "BROKEN", CarrierStatus::Active).await;
    unreadable(&pool, tenant, broken).await;
    assert!(repo.latest_for_tenant(tenant).await.is_err());

    let good = partner(&pool, tenant, "GOOD", CarrierStatus::Active).await;
    repo.append(tenant, good, 0, &card(1.0), Uuid::new_v4()).await.expect("save").expect("first");
    assert_eq!(offering(&repo, tenant).await, [(good, "GOOD".to_owned(), 1)]);
}

#[tokio::test]
async fn an_earlier_version_is_read_for_an_active_partner_only() {
    let Some((pool, tenant, _)) = setup().await else { return };
    let repo = PgBoxRateRepository::new(pool.clone());
    let by = Uuid::new_v4();
    let id = partner(&pool, tenant, "VERSIONS", CarrierStatus::Active).await;
    repo.append(tenant, id, 0, &card(100.0), by).await.expect("save").expect("first");
    repo.append(tenant, id, 1, &card(200.0), by).await.expect("save").expect("second");

    let (name, old) = repo.active_version(tenant, id, 1).await.expect("read").expect("version 1");
    assert_eq!((name.as_str(), old.version), ("VERSIONS", 1));
    assert_eq!(old.rates, card(100.0));
    assert!(repo.active_version(tenant, id, 3).await.expect("read").is_none());
    assert!(repo.active_version(Uuid::new_v4(), id, 1).await.expect("read").is_none());

    sqlx::query("UPDATE carrier.carriers SET status = 'suspended' WHERE id = $1")
        .bind(id).execute(&pool).await.expect("suspend");
    assert!(repo.active_version(tenant, id, 1).await.expect("read").is_none());
}
