//! Proving a vendor controls the custom domain they claimed.
//!
//! The vendor publishes `custom_domain_token` as a TXT record at
//! `_omnideliv-challenge.<domain>`. We look it up and, if an exact (trimmed)
//! match is present, stamp the domain verified. Only verified domains are
//! served by the storefront lookup and listed for TLS issuance.
//!
//! The DNS lookup sits behind [`DomainTxtLookup`] so tests need no network.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::domain::entities::Vendor;
use crate::domain::repositories::VendorRepository;

/// Narrow permission carried by the service token the edge uses to read the
/// verified-domain list. Held by nothing else.
pub const TLS_DOMAINS_PERMISSION: &str = "omnideliv:tls_domains:read";

#[async_trait]
pub trait DomainTxtLookup: Send + Sync {
    /// All TXT strings at `name`. A name with no records (NXDOMAIN / NODATA) is
    /// `Ok(vec![])`, not an error: that is the vendor's "not yet" answer. `Err`
    /// is reserved for resolver failures (timeout, SERVFAIL).
    async fn txt(&self, name: &str) -> anyhow::Result<Vec<String>>;
}

#[derive(Debug, thiserror::Error)]
pub enum DomainVerifyError {
    #[error("no custom domain is set on this storefront")]
    NoDomain,
    #[error("no TXT record found at {name} -- add it and allow DNS a few minutes to propagate")]
    RecordMissing { name: String },
    #[error("a TXT record exists at {name} but none matches your verification token")]
    TokenMismatch { name: String },
    #[error("domain changed while it was being verified -- try again")]
    Changed,
    #[error("DNS lookup failed: {0}")]
    Lookup(String),
    #[error(transparent)]
    Store(#[from] anyhow::Error),
}

/// Check the TXT challenge for `vendor`'s current domain and, on a match,
/// record the proof. Returns the verification time.
///
/// Idempotent: re-verifying an already verified domain re-checks DNS (so a
/// vendor can confirm the record is still there) and refreshes the stamp.
pub async fn verify_vendor_domain(
    repo:   &Arc<dyn VendorRepository>,
    lookup: &Arc<dyn DomainTxtLookup>,
    tenant_id: Uuid,
    vendor: &Vendor,
) -> Result<DateTime<Utc>, DomainVerifyError> {
    let (Some(domain), Some(token), Some(name)) = (
        vendor.custom_domain.as_deref(),
        vendor.custom_domain_token.as_deref(),
        vendor.domain_challenge_name(),
    ) else {
        return Err(DomainVerifyError::NoDomain);
    };

    let records = lookup
        .txt(&name)
        .await
        .map_err(|e| DomainVerifyError::Lookup(e.to_string()))?;
    if records.is_empty() {
        return Err(DomainVerifyError::RecordMissing { name });
    }
    if !records.iter().any(|r| r.trim() == token) {
        return Err(DomainVerifyError::TokenMismatch { name });
    }

    if !repo.mark_domain_verified(tenant_id, vendor.id, domain, token).await? {
        return Err(DomainVerifyError::Changed);
    }
    Ok(Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::Vertical;
    use std::sync::Mutex;

    struct StubLookup(Result<Vec<String>, String>);
    #[async_trait]
    impl DomainTxtLookup for StubLookup {
        async fn txt(&self, _name: &str) -> anyhow::Result<Vec<String>> {
            self.0.clone().map_err(|e| anyhow::anyhow!(e))
        }
    }

    /// Records `mark_domain_verified` calls; every other method is unused here.
    #[derive(Default)]
    struct RecRepo { marked: Mutex<Vec<(String, String)>>, accept: bool }
    #[async_trait]
    impl VendorRepository for RecRepo {
        async fn find_by_id(&self, _t: Uuid, _i: Uuid) -> anyhow::Result<Option<Vendor>> { Ok(None) }
        async fn save(&self, _v: &Vendor) -> anyhow::Result<()> { Ok(()) }
        async fn find_public_storefront(&self, _h: &str) -> anyhow::Result<Option<Vendor>> { Ok(None) }
        async fn set_public_handle(&self, _t: Uuid, _v: &Vendor) -> anyhow::Result<bool> { Ok(true) }
        async fn mark_domain_verified(
            &self, _t: Uuid, _v: Uuid, d: &str, tok: &str,
        ) -> anyhow::Result<bool> {
            self.marked.lock().unwrap().push((d.into(), tok.into()));
            Ok(self.accept)
        }
        async fn set_contact_phone(
            &self, _t: Uuid, _v: Uuid, _p: Option<&str>,
        ) -> anyhow::Result<bool> { Ok(false) }
        async fn mark_contact_phone_verified(
            &self, _t: Uuid, _v: Uuid, _p: &str, _m: &str, _by: Uuid,
        ) -> anyhow::Result<bool> { Ok(false) }
        async fn list_verified_domains(&self) -> anyhow::Result<Vec<String>> { Ok(vec![]) }
        async fn is_verified_domain(&self, _d: &str) -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_user(&self, _t: Uuid, _u: Uuid) -> anyhow::Result<Option<Vendor>> { Ok(None) }
        async fn list_for_tenant(&self, _t: Uuid) -> anyhow::Result<Vec<Vendor>> { Ok(vec![]) }
        async fn find_near(
            &self, _t: Uuid, _v: Vertical, _a: f64, _b: f64, _r: f64, _l: i64,
        ) -> anyhow::Result<Vec<Vendor>> { Ok(vec![]) }
        async fn find_by_ids(&self, _t: Uuid, _i: &[Uuid]) -> anyhow::Result<Vec<Vendor>> { Ok(vec![]) }
    }

    fn vendor_with_domain() -> Vendor {
        let mut v = Vendor::new(Uuid::new_v4(), Vertical::Restaurant, "K".into(), "a".into(), 0.0, 0.0);
        v.set_custom_domain(Some("menu.kanto.ph".into()));
        v
    }

    async fn run(
        v: &Vendor, lookup: Result<Vec<String>, String>, accept: bool,
    ) -> (Result<DateTime<Utc>, DomainVerifyError>, Arc<RecRepo>) {
        let repo = Arc::new(RecRepo { accept, ..Default::default() });
        let r: Arc<dyn VendorRepository> = repo.clone();
        let l: Arc<dyn DomainTxtLookup> = Arc::new(StubLookup(lookup));
        (verify_vendor_domain(&r, &l, v.tenant_id, v).await, repo)
    }

    #[tokio::test]
    async fn matching_record_verifies_even_with_surrounding_whitespace() {
        let v = vendor_with_domain();
        let tok = v.custom_domain_token.clone().unwrap();
        let (out, repo) = run(&v, Ok(vec!["other".into(), format!("  {tok}\n")]), true).await;
        assert!(out.is_ok());
        assert_eq!(repo.marked.lock().unwrap()[0], ("menu.kanto.ph".into(), tok));
    }

    #[tokio::test]
    async fn mismatching_record_is_rejected_and_nothing_is_written() {
        let v = vendor_with_domain();
        let (out, repo) = run(&v, Ok(vec!["v=spf1 -all".into()]), true).await;
        assert!(matches!(out, Err(DomainVerifyError::TokenMismatch { .. })));
        assert!(repo.marked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_token_that_is_only_a_substring_does_not_match() {
        let v = vendor_with_domain();
        let tok = v.custom_domain_token.clone().unwrap();
        let (out, _) = run(&v, Ok(vec![format!("x{tok}")]), true).await;
        assert!(matches!(out, Err(DomainVerifyError::TokenMismatch { .. })));
    }

    #[tokio::test]
    async fn missing_record_is_reported_with_the_record_name() {
        let v = vendor_with_domain();
        let (out, repo) = run(&v, Ok(vec![]), true).await;
        match out {
            Err(DomainVerifyError::RecordMissing { name }) => {
                assert_eq!(name, "_omnideliv-challenge.menu.kanto.ph")
            }
            other => panic!("expected RecordMissing, got {other:?}"),
        }
        assert!(repo.marked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn no_domain_is_its_own_error_and_never_queries_dns() {
        let mut v = vendor_with_domain();
        v.set_custom_domain(None);
        // A lookup that would verify anything -- must not be reached.
        let (out, _) = run(&v, Ok(vec!["anything".into()]), true).await;
        assert!(matches!(out, Err(DomainVerifyError::NoDomain)));
    }

    #[tokio::test]
    async fn resolver_failure_is_not_reported_as_a_missing_record() {
        let v = vendor_with_domain();
        let (out, _) = run(&v, Err("timeout".into()), true).await;
        assert!(matches!(out, Err(DomainVerifyError::Lookup(_))));
    }

    #[tokio::test]
    async fn domain_changed_mid_lookup_is_not_marked() {
        let v = vendor_with_domain();
        let tok = v.custom_domain_token.clone().unwrap();
        let (out, _) = run(&v, Ok(vec![tok]), false).await;
        assert!(matches!(out, Err(DomainVerifyError::Changed)));
    }
}
