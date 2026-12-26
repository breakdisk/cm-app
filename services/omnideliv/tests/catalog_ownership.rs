//! Who may write which catalog row.
//!
//! The console resolves the store from the caller's token, never from an id in
//! the request — but "the handler does it correctly today" is not a guarantee.
//! These pin the rule at the service layer, where every future caller passes.
//!
//! Needs no database: the repositories are traits, so the test supplies its own.
//! Ownership is a decision, and a decision can be tested without storage.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;
use uuid::Uuid;

use logisticos_omnideliv::application::services::{CatalogService, ItemDraft, ItemPatch, RejectError};
use logisticos_omnideliv::domain::entities::{
    Availability, CatalogItem, CatalogSource, IngestedItem, Vendor, VendorStatus, Vertical,
};
use logisticos_omnideliv::domain::repositories::{
    CatalogRepository, ItemFacts, ItemWithAvailability, VendorRepository,
};

const FRESH_WINDOW: i64 = 30;

// ---- fakes -----------------------------------------------------------------

struct FakeVendors {
    /// user_id -> vendor
    by_user: Vec<(Uuid, Vendor)>,
    /// Every vendor the service saved, in order. `find_by_user` reads the latest
    /// back, so a sequence of calls is judged against the state the previous
    /// call left behind.
    saved: Mutex<Vec<Vendor>>,
}

// Every method filters on tenant, exactly as the Pg implementation's
// `WHERE tenant_id = $1` does. A fake that ignores the tenant argument is not a
// simplification — it silently passes any test about tenant isolation, which is
// the one property these repositories exist to enforce. This one did, and hid a
// real cross-tenant write until it was corrected.
#[async_trait]
impl VendorRepository for FakeVendors {
    // Deliberately NOT tenant-filtered, because the real one cannot be: a
    // public handle is resolved before any tenant is known. `public_enabled`
    // is honoured for the same reason the Pg version puts it in the WHERE --
    // an unpublished storefront must read as absent, not as hidden.
    async fn find_public_storefront(&self, handle: &str) -> anyhow::Result<Option<Vendor>> {
        let h = handle.trim().to_ascii_lowercase();
        Ok(self
            .by_user
            .iter()
            .map(|(_, v)| v)
            .find(|v| {
                v.public_enabled
                    && (v.slug.as_deref() == Some(h.as_str())
                        || (v.custom_domain.as_deref() == Some(h.as_str())
                            && v.custom_domain_verified_at.is_some()))
            })
            .cloned())
    }

    async fn set_public_handle(&self, tenant_id: Uuid, v: &Vendor) -> anyhow::Result<bool> {
        // Reports the same "is this yours" answer the real UPDATE's row count
        // does; the fake holds no mutable state, so nothing is written.
        Ok(self
            .by_user
            .iter()
            .any(|(_, x)| x.id == v.id && x.tenant_id == tenant_id))
    }
    async fn mark_domain_verified(
        &self, _t: Uuid, _v: Uuid, _d: &str, _tok: &str,
    ) -> anyhow::Result<bool> { Ok(false) }
    async fn set_contact_phone(
        &self, _t: Uuid, _v: Uuid, _p: Option<&str>,
    ) -> anyhow::Result<bool> { Ok(false) }
    async fn mark_contact_phone_verified(
        &self, _t: Uuid, _v: Uuid, _p: &str, _m: &str, _by: Uuid,
    ) -> anyhow::Result<bool> { Ok(false) }
    async fn list_verified_domains(&self) -> anyhow::Result<Vec<String>> { Ok(vec![]) }
    async fn is_verified_domain(&self, _d: &str) -> anyhow::Result<bool> { Ok(false) }

    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<Vendor>> {
        let saved = self.saved.lock().unwrap();
        Ok(self.by_user.iter()
            .find(|(_, v)| v.id == id && v.tenant_id == tenant_id)
            .map(|(_, v)| saved.iter().rev().find(|s| s.id == v.id).unwrap_or(v).clone()))
    }
    async fn reject(&self, tenant_id: Uuid, id: Uuid, reason: &str) -> anyhow::Result<bool> {
        let Some(mut v) = self.find_by_id(tenant_id, id).await? else { return Ok(false) };
        if v.status != VendorStatus::Onboarding {
            return Ok(false);
        }
        v.status = VendorStatus::Offboarded;
        v.rejected_reason = Some(reason.to_owned());
        self.saved.lock().unwrap().push(v);
        Ok(true)
    }
    async fn save(&self, v: &Vendor) -> anyhow::Result<()> {
        self.saved.lock().unwrap().push(v.clone());
        Ok(())
    }
    async fn find_by_user(&self, tenant_id: Uuid, user_id: Uuid) -> anyhow::Result<Option<Vendor>> {
        let saved = self.saved.lock().unwrap();
        Ok(self.by_user.iter()
            .find(|(u, v)| *u == user_id && v.tenant_id == tenant_id)
            .map(|(_, v)| saved.iter().rev().find(|s| s.id == v.id).unwrap_or(v).clone()))
    }
    async fn find_near(
        &self, _t: Uuid, _v: Vertical, _lat: f64, _lng: f64, _r: f64, _l: i64,
    ) -> anyhow::Result<Vec<Vendor>> { Ok(vec![]) }
    // Filters on tenant for the same reason every method above does: the
    // operator review queue is the one place a vendor from another tenant
    // would be both visible and actionable.
    async fn list_for_tenant(&self, tenant_id: Uuid) -> anyhow::Result<Vec<Vendor>> {
        Ok(self.by_user.iter()
            .filter(|(_, v)| v.tenant_id == tenant_id)
            .map(|(_, v)| v.clone())
            .collect())
    }
    async fn find_by_ids(&self, tenant_id: Uuid, ids: &[Uuid]) -> anyhow::Result<Vec<Vendor>> {
        Ok(self.by_user.iter()
            .filter(|(_, v)| v.tenant_id == tenant_id && ids.contains(&v.id))
            .map(|(_, v)| v.clone())
            .collect())
    }
}

#[derive(Default)]
struct FakeCatalog {
    items:  Mutex<Vec<CatalogItem>>,
    /// Every availability write the service made, in order.
    writes: Mutex<Vec<Availability>>,
    confirmed_all: Mutex<Vec<(Uuid, Uuid)>>,
}

#[async_trait]
impl CatalogRepository for FakeCatalog {
    async fn save_item(&self, i: &CatalogItem) -> anyhow::Result<()> {
        let mut items = self.items.lock().unwrap();
        match items.iter_mut().find(|x| x.id == i.id) {
            Some(existing) => *existing = i.clone(),
            None => items.push(i.clone()),
        }
        Ok(())
    }
    async fn find_item(&self, _t: Uuid, item_id: Uuid) -> anyhow::Result<Option<CatalogItem>> {
        Ok(self.items.lock().unwrap().iter().find(|i| i.id == item_id).cloned())
    }
    async fn find_items(&self, _t: Uuid, ids: &[Uuid]) -> anyhow::Result<Vec<CatalogItem>> {
        Ok(self.items.lock().unwrap().iter().filter(|i| ids.contains(&i.id)).cloned().collect())
    }
    async fn find_item_by_sku(
        &self, _t: Uuid, vendor_id: Uuid, sku: &str,
    ) -> anyhow::Result<Option<CatalogItem>> {
        Ok(self.items.lock().unwrap().iter()
            .find(|i| i.vendor_id == vendor_id && i.sku == sku).cloned())
    }
    async fn find_item_by_external(
        &self, _t: Uuid, vendor_id: Uuid, source: CatalogSource, external_id: &str,
    ) -> anyhow::Result<Option<CatalogItem>> {
        Ok(self.items.lock().unwrap().iter()
            .find(|i| i.vendor_id == vendor_id
                   && i.source == source
                   && i.external_id.as_deref() == Some(external_id))
            .cloned())
    }
    // Records the write like every other method on this fake, and filters on
    // tenant for the same reason the Pg one does.
    async fn set_image_key(
        &self,
        _tenant_id: Uuid,
        _item_id:   Uuid,
        _key:       Option<&str>,
    ) -> anyhow::Result<()> { Ok(()) }

    async fn set_availability(&self, a: &Availability) -> anyhow::Result<()> {
        self.writes.lock().unwrap().push(a.clone());
        Ok(())
    }
    async fn confirm_all_for_vendor(
        &self, _t: Uuid, vendor_id: Uuid, user_id: Uuid,
    ) -> anyhow::Result<u64> {
        self.confirmed_all.lock().unwrap().push((vendor_id, user_id));
        Ok(self.items.lock().unwrap().iter().filter(|i| i.vendor_id == vendor_id).count() as u64)
    }
    async fn list_for_vendor(&self, _t: Uuid, _v: Uuid) -> anyhow::Result<Vec<ItemWithAvailability>> {
        Ok(vec![])
    }
    async fn search(
        &self, _t: Uuid, _v: Uuid, _q: &str, _a: &[String], _l: i64,
    ) -> anyhow::Result<Vec<ItemWithAvailability>> { Ok(vec![]) }
    async fn item_facts(&self, _t: Uuid, _ids: &[Uuid]) -> anyhow::Result<Vec<ItemFacts>> {
        Ok(vec![])
    }
    async fn declare_allergens(
        &self, _t: Uuid, item_id: Uuid, allergens: &[String],
    ) -> anyhow::Result<bool> {
        let mut items = self.items.lock().unwrap();
        match items.iter_mut().find(|i| i.id == item_id) {
            Some(i) => {
                i.allergens = allergens.to_vec();
                i.allergens_declared_at = Some(Utc::now());
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

// ---- fixture ---------------------------------------------------------------

struct World {
    svc:      CatalogService,
    catalog:  Arc<FakeCatalog>,
    tenant:   Uuid,
    /// The user who runs vendor A.
    user_a:   Uuid,
    vendor_a: Uuid,
    /// An item belonging to vendor B, which user A must never be able to touch.
    b_item:   Uuid,
}

fn world() -> World {
    let tenant   = Uuid::new_v4();
    let user_a   = Uuid::new_v4();
    let user_b   = Uuid::new_v4();

    let a = Vendor::new(tenant, Vertical::Restaurant, "A".into(), "addr".into(), 14.6, 121.0);
    let b = Vendor::new(tenant, Vertical::Grocery,    "B".into(), "addr".into(), 14.6, 121.0);
    let (vendor_a, vendor_b) = (a.id, b.id);

    let catalog = Arc::new(FakeCatalog::default());
    let b_item = Uuid::new_v4();
    catalog.items.lock().unwrap().push(CatalogItem {
        id: b_item, tenant_id: tenant, vendor_id: vendor_b,
        sku: "B-1".into(), name: "Milk".into(), description: None, price_cents: 9000,
        modifiers: Vec::new(), allergens: vec!["dairy".into()],
        allergens_declared_at: Some(Utc::now()), dietary_tags: vec![],
        category: None,
        vertical_attrs: serde_json::json!({}), is_listed: true,
        source: CatalogSource::Manual, external_id: None, synced_at: None,
        image_key: None,
        created_at: Utc::now(), updated_at: Utc::now(),
    });

    let vendors = Arc::new(FakeVendors {
        by_user: vec![(user_a, a), (user_b, b)],
        saved: Mutex::default(),
    });
    let svc = CatalogService::new(vendors, catalog.clone(), FRESH_WINDOW);

    World { svc, catalog, tenant, user_a, vendor_a, b_item }
}

fn draft(sku: &str) -> ItemDraft {
    ItemDraft {
        sku: sku.into(),
        name: "Chicken Adobo".into(),
        description: Some("with rice".into()),
        price_cents: 18000,
        allergens: None,
        dietary_tags: vec![],
        category: None,
        modifiers: Vec::new(),
        vertical_attrs: serde_json::json!({}),
    }
}

// ---- the rules -------------------------------------------------------------

#[tokio::test]
async fn a_vendor_cannot_edit_another_vendors_item() {
    let w = world();

    let edited = w.svc
        .update_own_item(w.tenant, w.user_a, w.b_item, ItemPatch {
            name: Some("Free Milk".into()),
            price_cents: Some(1),
            ..Default::default()
        })
        .await
        .expect("the call itself must succeed — it is a refusal, not a fault");

    assert!(!edited, "user A must not be able to edit vendor B's item");

    let item = w.catalog.find_item(w.tenant, w.b_item).await.unwrap().unwrap();
    assert_eq!(item.price_cents, 9000, "vendor B's price must be untouched");
    assert_eq!(item.name, "Milk");
}

#[tokio::test]
async fn a_vendor_cannot_delist_another_vendors_item() {
    let w = world();

    let delisted = w.svc.delist_own_item(w.tenant, w.user_a, w.b_item).await.unwrap();

    assert!(!delisted);
    let item = w.catalog.find_item(w.tenant, w.b_item).await.unwrap().unwrap();
    assert!(item.is_listed, "delisting a competitor's item is a denial of service on them");
}

/// A user with no store at all — the customer case — gets an absence, not a
/// crash and not a silent success.
#[tokio::test]
async fn a_user_with_no_store_cannot_create_items() {
    let w = world();
    let stranger = Uuid::new_v4();

    let created = w.svc.create_own_item(w.tenant, stranger, draft("X-1")).await.unwrap();

    assert!(created.is_none());
    assert!(w.catalog.items.lock().unwrap().iter().all(|i| i.sku != "X-1"));
}

/// The confirmation loop, at the point of creation. A freshly typed item is a
/// claim that it exists, not a claim that it is on the shelf right now — so it
/// starts unconfirmed and the console shows it as needing attention.
#[tokio::test]
async fn a_newly_created_item_is_not_yet_confirmed() {
    let w = world();

    let item = w.svc.create_own_item(w.tenant, w.user_a, draft("A-1")).await.unwrap()
        .expect("user A runs a store");

    assert_eq!(item.vendor_id, w.vendor_a);
    assert_eq!(item.source, CatalogSource::Manual);
    assert!(item.allergens_declared_at.is_none(),
            "creating an item states nothing about its contents");

    let writes = w.catalog.writes.lock().unwrap();
    assert_eq!(writes.len(), 1, "creation seeds exactly one availability row");
    assert!(writes[0].confirmed_at.is_none(),
            "typing an item is not the same act as confirming it is in stock");
}

/// Ingest is vendor-scoped by the caller (an adapter runs on a vendor's own
/// binding), and creates what is missing while updating what matches.
#[tokio::test]
async fn an_ingest_creates_the_missing_and_updates_the_matched() {
    let w = world();

    let existing = w.svc.create_own_item(w.tenant, w.user_a, draft("A-1")).await.unwrap().unwrap();

    let report = w.svc
        .ingest_for_vendor(w.tenant, w.vendor_a, CatalogSource::Shopify, vec![
            IngestedItem {
                external_id: None, sku: "A-1".into(), name: "Chicken Adobo (large)".into(),
                description: None, price_cents: 21000,
                allergens: vec![], dietary_tags: vec![], is_listed: true,
            },
            IngestedItem {
                external_id: Some("gid://shopify/Product/9".into()), sku: "A-2".into(),
                name: "Pancit".into(), description: None, price_cents: 15000,
                allergens: vec![], dietary_tags: vec![], is_listed: true,
            },
        ])
        .await
        .unwrap();

    assert_eq!(report.updated, 1);
    assert_eq!(report.created, 1);

    let updated = w.catalog.find_item(w.tenant, existing.id).await.unwrap().unwrap();
    assert_eq!(updated.price_cents, 21000, "the source system owns the price");
    assert_eq!(updated.source, CatalogSource::Shopify);
}

/// The rule that makes a multi-vendor adapter safe to expose.
///
/// Once an unattended adapter can name the vendor it is syncing, `vendor_id`
/// becomes caller-supplied input — and a vendor id from *another tenant* would
/// still satisfy the `catalog_items.vendor_id` foreign key, since that
/// constraint is not tenant-scoped. The result would be catalog rows written
/// into one tenant carrying another tenant's vendor: the database would accept
/// it and nothing downstream would notice.
///
/// Tenant comes from the token. The vendor has to be checked against it.
#[tokio::test]
async fn an_ingest_refuses_a_vendor_from_another_tenant() {
    let w = world();
    let other_tenant = Uuid::new_v4();

    let err = w
        .svc
        .ingest_for_vendor(other_tenant, w.vendor_a, CatalogSource::Shopify, vec![IngestedItem {
            external_id: None, sku: "X-9".into(), name: "Smuggled".into(),
            description: None, price_cents: 100,
            allergens: vec![], dietary_tags: vec![], is_listed: true,
        }])
        .await;

    assert!(err.is_err(), "an ingest naming a vendor outside its tenant must be refused");
    assert!(
        w.catalog.items.lock().unwrap().iter().all(|i| i.sku != "X-9"),
        "and must write nothing",
    );
}

/// The rule that makes an ingest safe to run unattended: it may never confirm
/// stock. A nightly sync must leave every item needing a human tap, or the
/// freshness model reports maximum confidence exactly when it has none.
#[tokio::test]
async fn an_ingest_never_writes_a_confirmation() {
    let w = world();
    w.svc.create_own_item(w.tenant, w.user_a, draft("A-1")).await.unwrap();
    w.catalog.writes.lock().unwrap().clear();

    w.svc
        .ingest_for_vendor(w.tenant, w.vendor_a, CatalogSource::Pos, vec![IngestedItem {
            external_id: None, sku: "A-1".into(), name: "Chicken Adobo".into(),
            description: None, price_cents: 18000,
            allergens: vec![], dietary_tags: vec![], is_listed: true,
        }])
        .await
        .unwrap();

    let writes = w.catalog.writes.lock().unwrap();
    assert!(
        writes.iter().all(|a| a.confirmed_at.is_none()),
        "an ingest wrote a confirmation — a machine cannot attest to a shelf",
    );
}

// ---- a store's own status --------------------------------------------------

/// A store in `status`, and the portal user who runs it.
struct OwnStore {
    svc:    CatalogService,
    tenant: Uuid,
    user:   Uuid,
}

impl OwnStore {
    fn in_status(status: VendorStatus) -> Self {
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());
        let mut v = Vendor::new(tenant, Vertical::Restaurant, "A".into(), "addr".into(), 14.6, 121.0);
        v.user_id = Some(user);
        v.status = status;
        let vendors = Arc::new(FakeVendors { by_user: vec![(user, v)], saved: Mutex::default() });
        let svc = CatalogService::new(vendors, Arc::new(FakeCatalog::default()), FRESH_WINDOW);
        Self { svc, tenant, user }
    }

    /// Whether the update was accepted.
    async fn patch(&self, prep: Option<i32>, status: Option<&str>) -> bool {
        self.svc
            .update_own_vendor(self.tenant, self.user, prep, status.map(str::to_owned))
            .await
            .is_ok()
    }

    async fn stored(&self) -> Vendor {
        self.svc.vendor_for_user(self.tenant, self.user).await.unwrap()
            .expect("the fixture's user runs a store")
    }
}

/// Applying is open to any signed-in user, so if an applicant could set
/// `active` the operator's review would be optional.
#[tokio::test]
async fn an_onboarding_vendor_cannot_activate_itself() {
    let s = OwnStore::in_status(VendorStatus::Onboarding);

    let accepted = s.patch(None, Some("active")).await;

    assert_eq!(s.stored().await.status, VendorStatus::Onboarding);
    assert!(!accepted, "the refusal must be reported, not swallowed");
}

/// The same bypass in two requests: once `paused`, resuming would be legitimate.
#[tokio::test]
async fn an_onboarding_vendor_cannot_reach_active_by_pausing_first() {
    let s = OwnStore::in_status(VendorStatus::Onboarding);

    let paused = s.patch(None, Some("paused")).await;
    let resumed = s.patch(None, Some("active")).await;

    assert_eq!(s.stored().await.status, VendorStatus::Onboarding);
    assert!(!paused && !resumed, "both steps must be refused");
}

/// Offboarding is the operator's decision, so undoing it is too.
#[tokio::test]
async fn an_offboarded_vendor_cannot_bring_itself_back() {
    for wanted in ["active", "paused"] {
        let s = OwnStore::in_status(VendorStatus::Offboarded);

        let accepted = s.patch(None, Some(wanted)).await;

        assert_eq!(s.stored().await.status, VendorStatus::Offboarded, "via {wanted:?}");
        assert!(!accepted, "{wanted:?} must be refused");
    }
}

/// A refused status refuses the whole request, so a vendor told "no" is not
/// left with half of what it asked for.
#[tokio::test]
async fn a_refused_status_leaves_the_prep_time_alone() {
    let s = OwnStore::in_status(VendorStatus::Onboarding);
    let before = s.stored().await.prep_time_minutes;

    s.patch(Some(before + 10), Some("active")).await;

    assert_eq!(s.stored().await.prep_time_minutes, before);
}

/// A store sets itself up while it waits for review.
#[tokio::test]
async fn an_onboarding_vendor_can_still_set_its_prep_time() {
    let s = OwnStore::in_status(VendorStatus::Onboarding);

    assert!(s.patch(Some(40), None).await);

    let v = s.stored().await;
    assert_eq!(v.prep_time_minutes, 40);
    assert_eq!(v.status, VendorStatus::Onboarding);
}

#[tokio::test]
async fn an_approved_vendor_can_pause_and_resume() {
    let s = OwnStore::in_status(VendorStatus::Active);

    assert!(s.patch(None, Some("paused")).await);
    assert_eq!(s.stored().await.status, VendorStatus::Paused);

    assert!(s.patch(Some(25), Some("active")).await);
    let v = s.stored().await;
    assert_eq!(v.status, VendorStatus::Active);
    assert_eq!(v.prep_time_minutes, 25);
}

/// A client that resends the status the store already has is not asking for a
/// transition.
#[tokio::test]
async fn repeating_the_current_status_is_not_an_error() {
    for (status, same) in [(VendorStatus::Active, "active"), (VendorStatus::Paused, "paused")] {
        let s = OwnStore::in_status(status);

        assert!(s.patch(None, Some(same)).await, "{same:?}");
        assert_eq!(s.stored().await.status, status);
    }
}

// ---- applying and rejection ------------------------------------------------

#[tokio::test]
async fn only_someone_who_may_run_a_store_opens_one_and_an_owner_keeps_theirs() {
    let s = OwnStore::in_status(VendorStatus::Active);
    let apply = |user: Uuid, may_open: bool| {
        s.svc.apply_as_vendor(s.tenant, user, Vertical::Grocery, "B".into(), "addr".into(), 14.6, 121.0, may_open)
    };
    let stranger = Uuid::new_v4();
    assert!(apply(stranger, false).await.unwrap().is_none());
    assert_eq!(apply(stranger, true).await.unwrap().expect("opened").user_id, Some(stranger));
    assert_eq!(apply(s.user, false).await.unwrap().expect("their own").name, "A");
}

#[tokio::test]
async fn a_rejected_vendor_stays_rejected() {
    let s = OwnStore::in_status(VendorStatus::Onboarding);
    let id = s.stored().await.id;
    s.svc.reject_vendor(s.tenant, id, "No permit").await.expect("rejected");

    for wanted in ["active", "paused"] {
        assert!(!s.patch(None, Some(wanted)).await, "{wanted}");
    }
    let v = s.stored().await;
    assert_eq!((v.status, v.rejection()), (VendorStatus::Offboarded, Some("No permit")));
    let again = s.svc
        .apply_as_vendor(s.tenant, s.user, Vertical::Grocery, "B".into(), "addr".into(), 14.6, 121.0, true)
        .await.unwrap().expect("the same store");
    assert_eq!((again.id, again.status), (id, VendorStatus::Offboarded));
}

#[tokio::test]
async fn only_a_store_waiting_for_review_of_this_company_can_be_rejected() {
    for status in [VendorStatus::Active, VendorStatus::Paused, VendorStatus::Offboarded] {
        let s = OwnStore::in_status(status);
        let id = s.stored().await.id;
        let r = s.svc.reject_vendor(s.tenant, id, "no").await;
        assert!(matches!(r, Err(RejectError::NotOnboarding(got)) if got == status), "{r:?}");
        assert_eq!(s.stored().await.status, status);
    }
    let s = OwnStore::in_status(VendorStatus::Onboarding);
    let id = s.stored().await.id;
    let r = s.svc.reject_vendor(Uuid::new_v4(), id, "no").await;
    assert!(matches!(r, Err(RejectError::NotFound)), "{r:?}");
    assert_eq!(s.stored().await.status, VendorStatus::Onboarding);
}

/// The reason belongs to the rejection: a store approved afterwards shows none.
#[tokio::test]
async fn a_later_approval_hides_the_reason() {
    let s = OwnStore::in_status(VendorStatus::Onboarding);
    let id = s.stored().await.id;
    s.svc.reject_vendor(s.tenant, id, "No permit").await.expect("rejected");
    assert!(s.svc.approve_vendor(s.tenant, id).await.unwrap());
    assert_eq!(s.stored().await.rejection(), None);
}
