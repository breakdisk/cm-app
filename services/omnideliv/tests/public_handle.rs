//! Claiming a public storefront handle.
//!
//! Pure domain validation — no database, no broker — same as `venue_setup.rs`.
//!
//! These matter more than most validation because both values end up resolved
//! for anonymous callers: a slug from a URL a stranger typed, a domain from a
//! `Host` header. There is no tenant in scope at that moment, so the shape of
//! what gets stored is the only thing standing between a public lookup and an
//! ambiguous one.

use logisticos_omnideliv::domain::entities::{check_custom_domain, check_slug, HandleInvalid};

#[test]
fn a_slug_is_lowercased_and_trimmed() {
    assert_eq!(check_slug("  Kanto-Freestyle  ").unwrap(), "kanto-freestyle");
    assert_eq!(check_slug("KANTO123").unwrap(), "kanto123");
}

#[test]
fn a_slug_must_be_url_safe() {
    // Anything that would need escaping, split a path, or read as a different
    // URL is refused rather than mangled into something else.
    for bad in [
        "ab",                 // too short
        "-leading",
        "trailing-",
        "has space",
        "has/slash",
        "has_underscore",
        "café",
        "",
    ] {
        assert_eq!(
            check_slug(bad),
            Err(HandleInvalid::SlugShape),
            "{bad:?} should be refused",
        );
    }
    assert_eq!(check_slug(&"x".repeat(51)), Err(HandleInvalid::SlugShape));
}

#[test]
fn a_slug_is_never_silently_rewritten() {
    // The caller suggests and we verify — we do not slugify for them. A slug is
    // a permanent public URL, and quietly turning what someone typed into
    // something else is how a vendor prints a link they never chose.
    assert!(check_slug("Kanto Freestyle").is_err(), "spaces are refused, not replaced");
    assert!(check_slug("kanto_freestyle").is_err(), "underscores are refused, not replaced");
}

#[test]
fn a_custom_domain_is_normalised() {
    assert_eq!(check_custom_domain(" Menu.Kanto.PH ").unwrap(), "menu.kanto.ph");
    // A trailing dot is a legal FQDN but never what a Host header carries, so
    // storing it would mean the lookup never matches.
    assert_eq!(check_custom_domain("menu.kanto.ph.").unwrap(), "menu.kanto.ph");
}

#[test]
fn a_custom_domain_must_look_like_one() {
    for bad in ["nodot", "", "a.b", ".leading.com", "trailing.com-", "has space.com", "a..b.com"] {
        assert_eq!(
            check_custom_domain(bad),
            Err(HandleInvalid::DomainShape),
            "{bad:?} should be refused",
        );
    }
}

#[test]
fn a_vendor_cannot_claim_a_platform_domain() {
    // The one that matters. Custom domains are resolved from the `Host` header,
    // so a vendor holding `os.cargomarket.net` would have every request to the
    // main site — login included — rewritten to their storefront.
    for hijack in [
        "cargomarket.net",
        "os.cargomarket.net",
        "OS.CargoMarket.NET",
        "anything.logisticos.io",
        // A dotted localhost subdomain reaches the reserved check; bare
        // `localhost` is refused one step earlier for having no dot at all,
        // which is asserted separately below.
        "app.localhost",
    ] {
        match check_custom_domain(hijack) {
            Err(HandleInvalid::DomainReserved(_)) => {}
            other => panic!("{hijack:?} must be reserved, got {other:?}"),
        }
    }

    // Refused, but for shape rather than reservation: a bare hostname is not a
    // domain anyone can CNAME. Either way it cannot be claimed, which is the
    // property that matters.
    assert_eq!(check_custom_domain("localhost"), Err(HandleInvalid::DomainShape));

    // A domain that merely *contains* one of ours is not ours — the check is a
    // suffix match on a label boundary, not a substring. Getting this wrong in
    // the other direction would refuse legitimate domains for no reason.
    assert!(check_custom_domain("cargomarket.net.example.com").is_ok());
    assert!(check_custom_domain("notcargomarket.net").is_ok());
}

// ---------------------------------------------------------------------------
// Custom-domain ownership (migration 0032)
// ---------------------------------------------------------------------------

use logisticos_omnideliv::domain::entities::{Vendor, Vertical};
use uuid::Uuid;

fn a_vendor() -> Vendor {
    Vendor::new(Uuid::new_v4(), Vertical::Restaurant, "Kanto".into(), "1 Rizal St".into(), 14.5, 121.0)
}

#[test]
fn claiming_a_domain_mints_a_token_and_starts_unverified() {
    let mut v = a_vendor();
    v.set_custom_domain(Some("menu.kanto.ph".into()));
    let tok = v.custom_domain_token.clone().expect("token minted");
    assert!(tok.len() >= 64, "token must carry real entropy, got {} chars", tok.len());
    assert!(v.custom_domain_verified_at.is_none());
    assert!(!v.domain_verified());
    assert_eq!(v.domain_challenge_name().as_deref(), Some("_omnideliv-challenge.menu.kanto.ph"));
}

#[test]
fn changing_the_domain_resets_verification_and_rotates_the_token() {
    let mut v = a_vendor();
    v.set_custom_domain(Some("menu.kanto.ph".into()));
    let old = v.custom_domain_token.clone().unwrap();
    v.custom_domain_verified_at = Some(chrono::Utc::now());
    assert!(v.domain_verified());

    v.set_custom_domain(Some("order.kanto.ph".into()));
    assert!(!v.domain_verified(), "a new domain inherits nothing from the old proof");
    assert_ne!(v.custom_domain_token.as_deref(), Some(old.as_str()));
}

#[test]
fn resubmitting_the_same_domain_keeps_its_proof() {
    let mut v = a_vendor();
    v.set_custom_domain(Some("menu.kanto.ph".into()));
    let tok = v.custom_domain_token.clone();
    v.custom_domain_verified_at = Some(chrono::Utc::now());

    v.set_custom_domain(Some("menu.kanto.ph".into()));
    assert!(v.domain_verified(), "re-saving a form must not un-verify a live storefront");
    assert_eq!(v.custom_domain_token, tok);
}

#[test]
fn clearing_the_domain_clears_verification_and_token() {
    let mut v = a_vendor();
    v.set_custom_domain(Some("menu.kanto.ph".into()));
    v.custom_domain_verified_at = Some(chrono::Utc::now());
    v.set_custom_domain(None);
    assert!(v.custom_domain.is_none());
    assert!(v.custom_domain_verified_at.is_none());
    assert!(v.custom_domain_token.is_none());
    assert!(v.domain_challenge_name().is_none());
}

mod db {
    use super::*;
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

    /// Unique per run so reruns against a persistent database never collide on
    /// the platform-wide unique domain index.
    fn unique_domain() -> String {
        format!("menu-{}.kanto-test.ph", Uuid::new_v4().simple())
    }

    #[tokio::test]
    async fn an_unverified_domain_is_not_served_and_a_verified_one_is() {
        let Some(pool) = pool().await else { return };
        let repo = PgVendorRepository::new(pool);
        let domain = unique_domain();

        let mut v = a_vendor();
        v.public_enabled = true;
        v.slug = Some(format!("k-{}", Uuid::new_v4().simple()));
        v.set_custom_domain(Some(domain.clone()));
        repo.save(&v).await.expect("save");
        assert!(repo.set_public_handle(v.tenant_id, &v).await.expect("handle"));

        // Claimed but unproven: absent by domain, still present by slug.
        assert!(repo.find_public_storefront(&domain).await.unwrap().is_none());
        assert!(!repo.is_verified_domain(&domain).await.unwrap());
        assert!(!repo.list_verified_domains().await.unwrap().contains(&domain));
        assert!(repo.find_public_storefront(v.slug.as_deref().unwrap()).await.unwrap().is_some());

        // A stale token (domain changed mid-lookup) must not verify.
        assert!(!repo.mark_domain_verified(v.tenant_id, v.id, &domain, "wrong").await.unwrap());
        // Another tenant cannot verify it either.
        let token = v.custom_domain_token.clone().unwrap();
        assert!(!repo.mark_domain_verified(Uuid::new_v4(), v.id, &domain, &token).await.unwrap());
        assert!(repo.find_public_storefront(&domain).await.unwrap().is_none());

        assert!(repo.mark_domain_verified(v.tenant_id, v.id, &domain, &token).await.unwrap());
        let got = repo.find_public_storefront(&domain).await.unwrap().expect("served once verified");
        assert_eq!(got.id, v.id);
        assert!(got.domain_verified());
        assert!(repo.is_verified_domain(&domain.to_uppercase()).await.unwrap());
        assert!(repo.list_verified_domains().await.unwrap().contains(&domain));

        // Unpublishing removes it from TLS even though it stays verified.
        let mut off = got.clone();
        off.public_enabled = false;
        repo.set_public_handle(v.tenant_id, &off).await.unwrap();
        assert!(!repo.is_verified_domain(&domain).await.unwrap());
        assert!(!repo.list_verified_domains().await.unwrap().contains(&domain));

        // Changing the domain through the entity + repo drops the proof.
        let mut moved = off.clone();
        moved.public_enabled = true;
        let new_domain = unique_domain();
        moved.set_custom_domain(Some(new_domain.clone()));
        repo.set_public_handle(v.tenant_id, &moved).await.unwrap();
        assert!(repo.find_public_storefront(&new_domain).await.unwrap().is_none());
        assert!(repo.find_public_storefront(&domain).await.unwrap().is_none());
    }
}
