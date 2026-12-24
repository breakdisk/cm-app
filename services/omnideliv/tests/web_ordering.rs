//! Web ordering against a real Postgres (migration 0039).
//!
//! Requires a running Postgres: skipped locally when DATABASE_URL is unset,
//! fatal in CI where a missing database means the harness broke.

use uuid::Uuid;

use logisticos_omnideliv::domain::entities::{Vendor, Vertical};
use logisticos_omnideliv::domain::repositories::VendorRepository;
use logisticos_omnideliv::infrastructure::db::PgVendorRepository;

async fn pool() -> Option<sqlx::PgPool> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL is unset while CI is set — Postgres provisioning failed."
        );
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO omnideliv, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(&url).await.expect("connect");
    logisticos_common::migrations::run(&pool, "omnideliv", &sqlx::migrate!("./migrations"))
        .await.expect("migrate");
    Some(pool)
}

async fn a_vendor(repo: &PgVendorRepository, tenant: Uuid) -> Vendor {
    let mut v = Vendor::new(
        tenant, Vertical::Restaurant, "Kanto".into(), "1 Rizal St".into(), 14.5, 121.0,
    );
    v.activate();
    repo.save(&v).await.expect("save vendor");
    v
}

async fn switch_of(repo: &PgVendorRepository, v: &Vendor) -> (bool, Option<String>) {
    let got = repo.find_by_id(v.tenant_id, v.id).await.expect("query").expect("exists");
    (got.web_ordering_enabled, got.web_ordering_tenant_slug)
}

#[tokio::test]
async fn a_new_vendor_does_not_take_web_orders() {
    let Some(pool) = pool().await else { return };
    let repo = PgVendorRepository::new(pool);
    let v = a_vendor(&repo, Uuid::new_v4()).await;
    assert_eq!(switch_of(&repo, &v).await, (false, None));
}

#[tokio::test]
async fn the_switch_is_set_and_cleared_by_its_own_tenant_only() {
    let Some(pool) = pool().await else { return };
    let repo = PgVendorRepository::new(pool);
    let v = a_vendor(&repo, Uuid::new_v4()).await;

    assert!(repo.set_web_ordering(v.tenant_id, v.id, Some("acme")).await.unwrap());
    assert_eq!(switch_of(&repo, &v).await, (true, Some("acme".into())));

    assert!(!repo.set_web_ordering(Uuid::new_v4(), v.id, None).await.unwrap());
    assert_eq!(switch_of(&repo, &v).await, (true, Some("acme".into())));

    assert!(repo.set_web_ordering(v.tenant_id, v.id, None).await.unwrap());
    assert_eq!(switch_of(&repo, &v).await, (false, None));
}

/// `v` was read before the switch, so any save that wrote it would undo it.
#[tokio::test]
async fn other_vendor_saves_leave_the_switch_alone() {
    let Some(pool) = pool().await else { return };
    let repo = PgVendorRepository::new(pool);
    let mut v = a_vendor(&repo, Uuid::new_v4()).await;
    assert!(repo.set_web_ordering(v.tenant_id, v.id, Some("acme")).await.unwrap());

    v.pause();
    repo.save(&v).await.unwrap();
    v.public_enabled = true;
    v.slug = Some(format!("k-{}", Uuid::new_v4().simple()));
    assert!(repo.set_public_handle(v.tenant_id, &v).await.unwrap());

    assert_eq!(switch_of(&repo, &v).await, (true, Some("acme".into())));
}
