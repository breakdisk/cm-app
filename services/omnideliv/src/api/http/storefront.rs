//! A vendor's public, shareable storefront.
//!
//! Unauthenticated by design. This is the page a vendor puts in an Instagram
//! bio, prints on a takeaway counter, or serves on their own domain — so it has
//! to work for someone with no account, no app and no prior relationship with
//! the platform.
//!
//! Mounted under `/v1/omnideliv/public/`, which the API gateway already treats
//! as skipping authentication (the same prefix product photos use). Nothing
//! here reads a principal, because there is never one.
//!
//! ## What it will and will not say
//!
//! It returns exactly what a menu and an order need: the vendor's name, tagline,
//! address, position, items, delivery price and whether it takes web orders. It
//! does **not** return the vendor's id-bearing internals — `commission_bps`,
//! `payout_account`, `user_id` — because this response is world-readable and
//! those are the terms of a commercial contract.
//!
//! An unpublished storefront is a plain 404, indistinguishable from one that
//! does not exist. `public_enabled` is in the repository's WHERE clause rather
//! than checked here, so "this vendor exists but is not published" is not a
//! distinction this endpoint can leak.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use serde::Serialize;
use uuid::Uuid;

use crate::api::http::catalog::MAX_SEARCH_LIMIT;
use crate::api::http::AppState;
use crate::domain::entities::{ModifierGroup, Vendor, VendorStatus};

#[derive(Debug, Serialize)]
pub struct PublicItem {
    pub item_id:     Uuid,
    pub name:        String,
    pub price_cents: i64,
    pub category:    Option<String>,
    pub has_photo:   bool,
    /// The same shape a catalog search answers with.
    pub modifiers:   Vec<ModifierGroup>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct OrderingState {
    pub enabled: bool,
    /// `None` when enabled, otherwise `"off"` or `"closed"`.
    pub reason:  Option<&'static str>,
}

/// Closed wins over switched off: it is the thing the customer can wait out.
fn ordering_state(v: &Vendor) -> OrderingState {
    let reason = if v.status != VendorStatus::Active {
        Some("closed")
    } else if !v.takes_web_orders() {
        Some("off")
    } else {
        None
    };
    OrderingState { enabled: reason.is_none(), reason }
}

#[derive(Debug, Serialize)]
pub struct PublicStorefront {
    pub vendor_id:   Uuid,
    /// Needed by the client to build public photo URLs, which are tenant-scoped.
    pub tenant_id:   Uuid,
    pub name:        String,
    pub tagline:     Option<String>,
    pub address:     String,
    pub vertical:    String,
    pub slug:        Option<String>,
    /// Whether the store is taking orders at all right now. A menu is worth
    /// showing either way — a closed restaurant still wants its menu findable —
    /// so this is a flag on the response, not a reason to 404.
    pub open:        bool,
    pub currency:    String,
    /// What a web customer signs in under. `None` while web ordering is off.
    pub tenant_slug: Option<String>,
    pub lat:         f64,
    pub lng:         f64,
    /// For an order from this one store.
    pub delivery_fee_cents: i64,
    pub max_delivery_km:    f64,
    pub ordering:    OrderingState,
    pub items:       Vec<PublicItem>,
}

fn storefront_of(
    vendor: Vendor,
    items: Vec<PublicItem>,
    currency: String,
    delivery_fee_cents: i64,
    max_delivery_km: f64,
) -> PublicStorefront {
    let ordering = ordering_state(&vendor);
    PublicStorefront {
        vendor_id: vendor.id,
        tenant_id: vendor.tenant_id,
        name:      vendor.name,
        tagline:   vendor.tagline,
        address:   vendor.address,
        vertical:  vendor.vertical.as_str().to_string(),
        slug:      vendor.slug,
        open:      vendor.status == VendorStatus::Active,
        currency,
        tenant_slug: vendor
            .web_ordering_tenant_slug
            .filter(|_| vendor.web_ordering_enabled),
        lat:       vendor.lat,
        lng:       vendor.lng,
        delivery_fee_cents,
        max_delivery_km,
        ordering,
        items,
    }
}

#[derive(Debug, Serialize)]
pub struct PublicConfig {
    pub currency: String,
}

/// `GET /v1/omnideliv/public/config` — what an app needs before anyone signs in.
async fn get_config(State(st): State<Arc<AppState>>) -> Json<PublicConfig> {
    Json(PublicConfig { currency: st.currency.clone() })
}

pub fn public_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/omnideliv/public/storefront/:handle", get(get_storefront))
        .route("/v1/omnideliv/public/config", get(get_config))
}

/// `GET /v1/omnideliv/public/storefront/:handle`
///
/// `handle` is either a slug (`kanto-freestyle`) or a custom domain
/// (`menu.kanto.ph`). One endpoint for both, because to a caller they are the
/// same thing: the public name of a storefront. The landing app's middleware
/// passes whichever it has.
async fn get_storefront(
    State(st): State<Arc<AppState>>,
    Path(handle): Path<String>,
) -> Result<Json<PublicStorefront>, StatusCode> {
    let vendor = st
        .vendors
        .find_public_storefront(&handle)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, "public storefront lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)?;

    // Tenant comes from the vendor row this lookup returned, never from the
    // caller — the same re-scoping every tenant-less lookup on this platform
    // does. An empty query lists the whole menu.
    let hits = st
        .catalog
        .search(vendor.tenant_id, vendor.id, "", &[], MAX_SEARCH_LIMIT)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, vendor_id = %vendor.id, "public menu load failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    let items = hits
        .into_iter()
        // Out-of-stock lines are dropped rather than greyed out: this is a
        // shareable menu, and a permanent link full of things you cannot buy
        // reads as a neglected store.
        // `is_listed` first: a delisted item is one the vendor has taken off
        // sale, and this menu is the most public place it could possibly
        // reappear.
        .filter(|s| s.item_with_availability.item.is_listed)
        .filter(|s| {
            s.item_with_availability.availability.state.as_str() != "out_of_stock"
        })
        .map(|s| {
            let it = s.item_with_availability.item;
            PublicItem {
                item_id:     it.id,
                name:        it.name,
                price_cents: it.price_cents,
                category:    it.category,
                // A flag, not a URL — the client derives the public photo path
                // from (tenant, item), so a moved backing store cannot strand
                // links in a page someone shared months ago.
                has_photo:   it.image_key.is_some(),
                modifiers:   it.modifiers,
            }
        })
        .collect();


    Ok(Json(storefront_of(
        vendor,
        items,
        st.currency.clone(),
        st.tariff.customer_fee(1),
        st.max_delivery_km,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::Vertical;

    fn a_vendor() -> Vendor {
        let mut v = Vendor::new(
            Uuid::new_v4(), Vertical::Restaurant, "Kanto".into(), "1 Rizal St".into(), 24.5, 54.37,
        );
        v.activate();
        v.public_enabled = true;
        v.commission_bps = 1_234;
        v.payout_account = Some("payout-secret".into());
        v.user_id = Some(Uuid::new_v4());
        v
    }

    fn switched_on(mut v: Vendor) -> Vendor {
        v.web_ordering_enabled = true;
        v.web_ordering_tenant_slug = Some("acme".into());
        v
    }

    fn state(enabled: bool, reason: Option<&'static str>) -> OrderingState {
        OrderingState { enabled, reason }
    }

    #[test]
    fn ordering_says_why_it_is_not_available() {
        assert_eq!(ordering_state(&a_vendor()), state(false, Some("off")));
        let mut on = switched_on(a_vendor());
        assert_eq!(ordering_state(&on), state(true, None));

        on.pause();
        assert_eq!(ordering_state(&on), state(false, Some("closed")));
        let mut off = a_vendor();
        off.pause();
        assert_eq!(ordering_state(&off), state(false, Some("closed")));

        let mut nameless = switched_on(a_vendor());
        nameless.web_ordering_tenant_slug = Some(String::new());
        assert_eq!(ordering_state(&nameless), state(false, Some("off")));
    }

    fn answer(v: Vendor) -> serde_json::Value {
        serde_json::to_value(storefront_of(v, Vec::new(), "AED".into(), 4_900, 10.0)).unwrap()
    }

    #[test]
    fn the_answer_has_the_agreed_shape() {
        let v = answer(switched_on(a_vendor()));
        assert_eq!(v["currency"], "AED");
        assert_eq!(v["tenant_slug"], "acme");
        assert_eq!(v["lat"], 24.5);
        assert_eq!(v["lng"], 54.37);
        assert_eq!(v["delivery_fee_cents"], 4_900);
        assert_eq!(v["max_delivery_km"], 10.0);
        assert_eq!(v["ordering"], serde_json::json!({ "enabled": true, "reason": null }));
    }

    /// World-readable: no commercial terms, and no company name while off.
    #[test]
    fn the_answer_keeps_private_fields_private() {
        let off = answer(a_vendor());
        assert!(off["tenant_slug"].is_null());
        for body in [off, answer(switched_on(a_vendor()))] {
            let text = body.to_string();
            for private in ["commission", "payout", "user_id", "1234"] {
                assert!(!text.contains(private), "{private} is in {text}");
            }
        }
    }
}
