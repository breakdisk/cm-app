//! A vendor's alert phone (migration 0033, ADR-0017 tier 2).
//!
//! Two halves. The shape check and the "only a verified phone is usable" rule
//! are pure. The rest run against a real Postgres, because what they protect --
//! that a changed number can never keep its predecessor's verification, and
//! that the database refuses a verified-but-absent phone -- lives in SQL.
//!
//! The database half needs a running Postgres: skipped locally when
//! DATABASE_URL is unset, fatal in CI where a missing database means the
//! harness broke.

use uuid::Uuid;

use logisticos_omnideliv::domain::entities::{check_contact_phone, Vendor, Vertical};
use logisticos_omnideliv::domain::repositories::VendorRepository;
use logisticos_omnideliv::infrastructure::db::PgVendorRepository;

fn a_vendor(tenant: Uuid) -> Vendor {
    Vendor::new(
        tenant, Vertical::Restaurant, "Kanto Freestyle".into(),
        "123 Mabini St".into(), 14.5995, 120.9842,
    )
}

// ---- pure ------------------------------------------------------------------

#[test]
fn a_phone_is_normalised_to_e164() {
    for raw in ["+639171234567", " +63 917 123 4567 ", "+63-917-123-4567", "+63 (917) 123.4567"] {
        assert_eq!(check_contact_phone(raw).as_deref(), Ok("+639171234567"), "{raw:?}");
    }
}

#[test]
fn a_phone_that_is_not_e164_is_refused_rather_than_guessed() {
    // A local number is refused, not given a country code: guessing one would
    // send a store's orders to somebody else's phone.
    for bad in [
        "", "+", "09171234567", "639171234567", "+0917123456", "+123456",
        "+1234567890123456", "+63917123456a", "+63+9171234567", "call the counter",
    ] {
        assert!(check_contact_phone(bad).is_err(), "{bad:?} should be refused");
    }
}

#[test]
fn a_new_vendor_has_no_phone_and_no_verified_phone() {
    let v = a_vendor(Uuid::new_v4());
    assert_eq!(v.contact_phone, None);
    assert_eq!(v.verified_contact_phone(), None);
}

#[test]
fn only_a_verified_phone_is_usable_for_alerts() {
    let mut v = a_vendor(Uuid::new_v4());
    v.contact_phone = Some("+639171234567".into());
    assert_eq!(v.verified_contact_phone(), None, "set is not verified");

    v.contact_phone_verified_at = Some(chrono::Utc::now());
    assert_eq!(v.verified_contact_phone(), Some("+639171234567"));
}

// ---- against Postgres ------------------------------------------------------

fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set — Postgres provisioning failed."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

async fn connect(url: &str) -> sqlx::PgPool {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO omnideliv, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(url).await.expect("connect");

    logisticos_common::migrations::run(&pool, "omnideliv", &sqlx::migrate!("./migrations"))
        .await.expect("migrate");
    pool
}

async fn a_saved_vendor(pool: &sqlx::PgPool, tenant: Uuid) -> (PgVendorRepository, Vendor) {
    let repo = PgVendorRepository::new(pool.clone());
    let v = a_vendor(tenant);
    repo.save(&v).await.expect("save vendor");
    (repo, v)
}

async fn reload(repo: &PgVendorRepository, v: &Vendor) -> Vendor {
    repo.find_by_id(v.tenant_id, v.id).await.expect("read").expect("vendor exists")
}

const PHONE: &str = "+639171234567";

#[tokio::test]
async fn a_vendor_that_predates_the_migration_has_no_phone() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    // `save` names none of the 0033 columns, which is exactly what the
    // previous release's INSERT does while both are running.
    let (repo, v) = a_saved_vendor(&pool, Uuid::new_v4()).await;

    let got = reload(&repo, &v).await;
    assert_eq!(got.contact_phone, None);
    assert_eq!(got.contact_phone_verified_at, None);
    assert_eq!(got.contact_phone_verification_method, None);
}

#[tokio::test]
async fn setting_a_phone_stores_it_unverified_and_verifying_it_sticks() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let (repo, v) = a_saved_vendor(&pool, Uuid::new_v4()).await;

    assert!(repo.set_contact_phone(v.tenant_id, v.id, Some(PHONE)).await.unwrap());
    let got = reload(&repo, &v).await;
    assert_eq!(got.contact_phone.as_deref(), Some(PHONE));
    assert_eq!(got.verified_contact_phone(), None);

    let operator = Uuid::new_v4();
    assert!(repo
        .mark_contact_phone_verified(v.tenant_id, v.id, PHONE, "operator", operator)
        .await
        .unwrap());
    let got = reload(&repo, &v).await;
    assert_eq!(got.verified_contact_phone(), Some(PHONE));
    // ADR-0017: how it was verified is recorded, so a verification made through
    // a weaker path stays distinguishable from a real one.
    assert_eq!(got.contact_phone_verification_method.as_deref(), Some("operator"));
    let by: Option<Uuid> = sqlx::query_scalar(
        "SELECT contact_phone_verified_by FROM omnideliv.vendors WHERE id = $1",
    )
    .bind(v.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(by, Some(operator));
}

#[tokio::test]
async fn a_changed_phone_loses_its_verification() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let (repo, v) = a_saved_vendor(&pool, Uuid::new_v4()).await;
    repo.set_contact_phone(v.tenant_id, v.id, Some(PHONE)).await.unwrap();
    repo.mark_contact_phone_verified(v.tenant_id, v.id, PHONE, "operator", Uuid::new_v4())
        .await
        .unwrap();

    repo.set_contact_phone(v.tenant_id, v.id, Some("+639990000000")).await.unwrap();

    let got = reload(&repo, &v).await;
    assert_eq!(got.contact_phone.as_deref(), Some("+639990000000"));
    assert_eq!(got.verified_contact_phone(), None);
    assert_eq!(got.contact_phone_verification_method, None);
}

#[tokio::test]
async fn resending_the_same_phone_keeps_its_verification() {
    // Re-submitting a form must not silently switch a working store's alerts off.
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let (repo, v) = a_saved_vendor(&pool, Uuid::new_v4()).await;
    repo.set_contact_phone(v.tenant_id, v.id, Some(PHONE)).await.unwrap();
    repo.mark_contact_phone_verified(v.tenant_id, v.id, PHONE, "operator", Uuid::new_v4())
        .await
        .unwrap();

    repo.set_contact_phone(v.tenant_id, v.id, Some(PHONE)).await.unwrap();

    assert_eq!(reload(&repo, &v).await.verified_contact_phone(), Some(PHONE));
}

#[tokio::test]
async fn clearing_the_phone_clears_its_verification() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let (repo, v) = a_saved_vendor(&pool, Uuid::new_v4()).await;
    repo.set_contact_phone(v.tenant_id, v.id, Some(PHONE)).await.unwrap();
    repo.mark_contact_phone_verified(v.tenant_id, v.id, PHONE, "operator", Uuid::new_v4())
        .await
        .unwrap();

    assert!(repo.set_contact_phone(v.tenant_id, v.id, None).await.unwrap());

    let got = reload(&repo, &v).await;
    assert_eq!(got.contact_phone, None);
    assert_eq!(got.contact_phone_verified_at, None);
}

#[tokio::test]
async fn verifying_a_number_the_vendor_has_since_changed_does_nothing() {
    // The operator rang the old number. The vendor changed it meanwhile; the
    // new one was never rung.
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let (repo, v) = a_saved_vendor(&pool, Uuid::new_v4()).await;
    repo.set_contact_phone(v.tenant_id, v.id, Some("+639990000000")).await.unwrap();

    assert!(!repo
        .mark_contact_phone_verified(v.tenant_id, v.id, PHONE, "operator", Uuid::new_v4())
        .await
        .unwrap());
    assert_eq!(reload(&repo, &v).await.verified_contact_phone(), None);
}

#[tokio::test]
async fn another_tenant_can_neither_set_nor_verify_the_phone() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let (repo, v) = a_saved_vendor(&pool, Uuid::new_v4()).await;
    let stranger = Uuid::new_v4();

    assert!(!repo.set_contact_phone(stranger, v.id, Some(PHONE)).await.unwrap());
    assert_eq!(reload(&repo, &v).await.contact_phone, None);

    repo.set_contact_phone(v.tenant_id, v.id, Some(PHONE)).await.unwrap();
    assert!(!repo
        .mark_contact_phone_verified(stranger, v.id, PHONE, "operator", Uuid::new_v4())
        .await
        .unwrap());
    assert_eq!(reload(&repo, &v).await.verified_contact_phone(), None);
}

#[tokio::test]
async fn an_ordinary_profile_save_leaves_the_phone_alone() {
    // `save` writes a whole vendor last-write-wins. If it carried the phone, a
    // prep-time edit holding a stale copy could restore an old number together
    // with its old verification.
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let (repo, stale) = a_saved_vendor(&pool, Uuid::new_v4()).await;
    repo.set_contact_phone(stale.tenant_id, stale.id, Some(PHONE)).await.unwrap();
    repo.mark_contact_phone_verified(stale.tenant_id, stale.id, PHONE, "operator", Uuid::new_v4())
        .await
        .unwrap();

    repo.save(&stale).await.unwrap();

    assert_eq!(reload(&repo, &stale).await.verified_contact_phone(), Some(PHONE));
}

#[tokio::test]
async fn the_database_refuses_a_malformed_or_half_verified_phone() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let (_repo, v) = a_saved_vendor(&pool, Uuid::new_v4()).await;

    for (why, set) in [
        ("a local number is not E.164", "contact_phone = '09171234567'"),
        ("a country code never starts with 0", "contact_phone = '+0917123456'"),
        (
            "verified with no phone",
            "contact_phone_verified_at = NOW(), contact_phone_verification_method = 'operator'",
        ),
        (
            "verified with no recorded method",
            "contact_phone = '+639171234567', contact_phone_verified_at = NOW()",
        ),
    ] {
        let r = sqlx::query(&format!("UPDATE omnideliv.vendors SET {set} WHERE id = $1"))
            .bind(v.id)
            .execute(&pool)
            .await;
        assert!(r.is_err(), "the database accepted: {why}");
    }
}

// ---- rejection (migration 0040) --------------------------------------------

#[tokio::test]
async fn rejecting_is_only_for_a_waiting_store_of_this_company() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let tenant = Uuid::new_v4();
    let (repo, v) = a_saved_vendor(&pool, tenant).await;

    assert!(!repo.reject(Uuid::new_v4(), v.id, "no").await.expect("another company"));
    assert!(repo.reject(tenant, v.id, "No permit").await.expect("reject"));
    assert!(!repo.reject(tenant, v.id, "again").await.expect("already"));
    let stored = reload(&repo, &v).await;
    assert_eq!(stored.rejection(), Some("No permit"));

    // Saving the whole vendor leaves the reason where it is.
    repo.save(&stored).await.expect("save");
    assert_eq!(reload(&repo, &v).await.rejection(), Some("No permit"));
}
