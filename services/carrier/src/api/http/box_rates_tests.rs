//! Saving and reading box rate cards through the real router.

use std::sync::{atomic::Ordering, Arc};

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, Method, Request, StatusCode},
    middleware::Next,
    Json,
};
use logisticos_auth::{claims::Claims, rbac::default_permissions_for_role};
use logisticos_types::TenantId;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use super::box_offers::{internal_box_offers, internal_box_sizes, InternalBoxOffers, SizesQuery};
use crate::domain::box_rates::{tests::card_json, BoxRates};
use crate::application::services::service_gate::ServiceGate;
use crate::domain::entities::{Carrier, RateCard, SlaCommitment};
use crate::domain::partner_services::Service;
use crate::infrastructure::adapters::AdapterRegistry;
use crate::test_support::{app_state, BoxRateCards, Carriers, Market, PartnerServices};

struct World {
    carriers: Arc<Carriers>,
    cards:    Arc<BoxRateCards>,
    tenant:   Uuid,
    mine:     Uuid,
    rival:    Uuid,
    foreign:  Uuid,
}

fn carrier(tenant: Uuid, code: &str) -> Carrier {
    Carrier::new(
        TenantId::from_uuid(tenant), code.into(), code.into(), format!("{code}@x.test"),
        SlaCommitment { on_time_target_pct: 90.0, max_delivery_days: 3, penalty_per_breach: 0 },
    )
}

fn world() -> World {
    let tenant = Uuid::new_v4();
    let (a, b, c) = (carrier(tenant, "MINE"), carrier(tenant, "RIVAL"), carrier(Uuid::new_v4(), "FOREIGN"));
    let (mine, rival, foreign) = (a.id.inner(), b.id.inner(), c.id.inner());
    World {
        carriers: Arc::new(Carriers(vec![a, b, c].into())),
        cards: Arc::new(BoxRateCards::default()),
        tenant, mine, rival, foreign,
    }
}

impl World {
    fn claims(&self, role: &str, pid: Option<Uuid>) -> Claims {
        Claims::new(
            Uuid::new_v4(), self.tenant, "t".into(), "enterprise".into(), "u@x.test".into(),
            vec![role.into()],
            default_permissions_for_role(role).iter().map(|p| (*p).to_string()).collect(),
            300,
        )
        .with_partner(pid)
    }

    fn partner(&self) -> Claims { self.claims("partner", Some(self.mine)) }
    fn admin(&self) -> Claims { self.claims("admin", None) }

    async fn send(&self, claims: Claims, method: Method, carrier: Uuid, body: String) -> (StatusCode, Value) {
        let mut state = app_state(
            self.carriers.clone(), Arc::new(Market::default()), AdapterRegistry::new(), "s", None,
        );
        state.box_rates = self.cards.clone();
        let app = super::router()
            .layer(axum::middleware::from_fn(move |mut req: Request<Body>, next: Next| {
                let claims = claims.clone();
                async move {
                    req.extensions_mut().insert(claims);
                    next.run(req).await
                }
            }))
            .with_state(state);
        let req = Request::builder()
            .method(method)
            .uri(format!("/v1/carriers/{carrier}/balikbayan-rates"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .expect("request");
        let resp = app.oneshot(req).await.expect("response");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn get(&self, claims: Claims, carrier: Uuid) -> (StatusCode, Value) {
        self.send(claims, Method::GET, carrier, String::new()).await
    }

    async fn put(&self, claims: Claims, carrier: Uuid, body: Value) -> (StatusCode, Value) {
        self.send(claims, Method::PUT, carrier, body.to_string()).await
    }

    fn saved(&self) -> usize { self.cards.0.lock().expect("lock").len() }
}

fn body(version: i32) -> Value {
    let mut b = card_json();
    b["version"] = json!(version);
    b
}

fn rates_of(v: &Value) -> BoxRates {
    serde_json::from_value(v.clone()).expect("rates")
}

#[tokio::test]
async fn a_partner_saves_and_reads_back_its_own_card() {
    let w = world();
    let (s, saved) = w.put(w.partner(), w.mine, body(0)).await;
    assert_eq!(s, StatusCode::OK, "{saved}");
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["carrier_id"], json!(w.mine));
    assert!(saved["updated_at"].is_string(), "{saved}");
    assert_eq!(rates_of(&saved), rates_of(&card_json()));
    assert_eq!(saved["sea_cargo"][0]["prices"]["jumbo"], 150.55);
    assert_eq!(saved["addons"][0]["rate_type"], "percent");

    let (s, read) = w.get(w.partner(), w.mine).await;
    assert_eq!(s, StatusCode::OK, "{read}");
    assert_eq!(read, saved);
}

#[tokio::test]
async fn the_next_save_uses_the_version_that_was_loaded() {
    let w = world();
    w.put(w.partner(), w.mine, body(0)).await;
    let mut next = body(1);
    next["sea_cargo"][0]["prices"]["xl"] = json!(130);
    let (s, b) = w.put(w.partner(), w.mine, next).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["version"], 2);
    let (_, read) = w.get(w.partner(), w.mine).await;
    assert_eq!(read["sea_cargo"][0]["prices"]["xl"], 130.0);
}

#[tokio::test]
async fn a_partner_cannot_read_or_write_a_rivals_card() {
    let w = world();
    let (s, _) = w.put(w.admin(), w.rival, body(0)).await;
    assert_eq!(s, StatusCode::OK);

    let (s, b) = w.get(w.partner(), w.rival).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    assert!(b.get("sea_cargo").is_none());
    let (s, b) = w.put(w.partner(), w.rival, body(1)).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    assert_eq!(w.saved(), 1);
}

#[tokio::test]
async fn an_operator_reaches_its_own_tenants_carriers_only() {
    let w = world();
    let (s, b) = w.put(w.admin(), w.mine, body(0)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = w.get(w.admin(), w.mine).await;
    assert_eq!(s, StatusCode::OK, "{b}");

    let (s, _) = w.get(w.admin(), w.foreign).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = w.put(w.admin(), w.foreign, body(0)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(w.saved(), 1);
}

#[tokio::test]
async fn nothing_saved_is_not_found() {
    let w = world();
    let (s, b) = w.get(w.partner(), w.mine).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(b["error"]["code"], "NOT_FOUND", "{b}");
}

#[tokio::test]
async fn a_stale_version_conflicts_and_changes_nothing() {
    let w = world();
    w.put(w.partner(), w.mine, body(0)).await;
    let (_, before) = w.get(w.partner(), w.mine).await;

    for stale in [0, 2] {
        let mut other = body(stale);
        other["sea_cargo"][0]["prices"]["xl"] = json!(999);
        let (s, b) = w.put(w.partner(), w.mine, other).await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
        assert_eq!(b["error"]["code"], "CONFLICT");
    }
    let (_, after) = w.get(w.partner(), w.mine).await;
    assert_eq!(after, before);
    assert_eq!(w.saved(), 1);
}

#[tokio::test]
async fn the_first_save_takes_version_zero_or_none() {
    let w = world();
    let (s, b) = w.put(w.partner(), w.mine, body(1)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(w.saved(), 0);

    let (s, b) = w.put(w.partner(), w.mine, card_json()).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["version"], 1);
}

#[tokio::test]
async fn a_broken_rule_is_refused_naming_the_row() {
    let w = world();
    let mut bad = body(0);
    bad["sea_cargo"][1]["prices"]["xl"] = json!(0);
    let (s, b) = w.put(w.partner(), w.mine, bad).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert_eq!(b["error"]["code"], "VALIDATION_ERROR");
    assert!(b["error"]["message"].as_str().is_some_and(|m| m.contains("sea_cargo row 2")), "{b}");
    assert_eq!(w.saved(), 0);
}

#[tokio::test]
async fn a_body_that_does_not_fit_the_shape_gets_the_same_error_envelope() {
    let w = world();
    let mut bad = body(0);
    bad["bundles"][0]["valid_for"] = json!("road");
    let mut partial = body(0);
    partial.as_object_mut().expect("object").remove("addons");
    for b in [bad.to_string(), partial.to_string(), "{".into()] {
        let (s, b) = w.send(w.partner(), Method::PUT, w.mine, b).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
        assert_eq!(b["error"]["code"], "VALIDATION_ERROR", "{b}");
    }
    assert_eq!(w.saved(), 0);
}

#[tokio::test]
async fn reading_permission_alone_does_not_save() {
    let w = world();
    let mut claims = w.partner();
    claims.permissions.retain(|p| p == "carriers:read");
    let (s, b) = w.put(claims, w.mine, body(0)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    assert_eq!(w.saved(), 0);
}

fn packing() -> Value {
    json!({ "currency": "USD", "box_prices": { "xl": 10.0 }, "delivery_fee": 5.0, "taken_off_shipping": true })
}

#[tokio::test]
async fn packing_is_saved_read_back_and_removed_by_null() {
    let w = world();
    let (s, b) = w.put(w.partner(), w.mine, body(0)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b.as_object().is_some_and(|o| o.get("packing") == Some(&Value::Null)), "{b}");

    let mut with = body(1);
    with["packing"] = packing();
    let (s, b) = w.put(w.partner(), w.mine, with).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["packing"], packing());
    let (_, read) = w.get(w.partner(), w.mine).await;
    assert_eq!(read["packing"], packing());

    let mut removed = body(2);
    removed["packing"] = Value::Null;
    let (s, b) = w.put(w.partner(), w.mine, removed).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["packing"], Value::Null);
    // Nothing to lose any more, so a body without the key is fine.
    let (s, b) = w.put(w.partner(), w.mine, body(3)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

#[tokio::test]
async fn an_old_page_cannot_erase_packing() {
    let w = world();
    let mut with = body(0);
    with["packing"] = packing();
    w.put(w.partner(), w.mine, with).await;

    let (s, b) = w.put(w.partner(), w.mine, body(1)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert_eq!(b["error"]["code"], "VALIDATION_ERROR");
    assert!(b["error"]["message"].as_str().is_some_and(|m| m.contains(
        "These rates have packing prices this page does not know. Reload the page and save again."
    )), "{b}");
    assert_eq!(w.saved(), 1);
}

#[tokio::test]
async fn the_sizes_of_a_saved_version_are_listed() {
    let w = world();
    w.put(w.partner(), w.mine, body(0)).await;
    let mut next = body(1);
    next["box_sizes"][0]["name"] = json!("Extra large");
    w.put(w.partner(), w.mine, next).await;

    let mut state = app_state(w.carriers.clone(), Arc::new(Market::default()), AdapterRegistry::new(), "s", None);
    state.box_rates = w.cards.clone();
    let ask = |tenant_id, rate_version| {
        internal_box_sizes(State(state.clone()), Path(w.mine), Query(SizesQuery { tenant_id, rate_version, placed_order: false }))
    };
    let Json(first) = ask(w.tenant, 1).await.expect("version 1");
    assert_eq!(serde_json::to_value(first).expect("json"), json!({ "sizes": [
        { "id": "xl", "name": "XL", "dimensions": "61×46×46 cm", "max_weight_kg": 25.0 },
        { "id": "jumbo", "name": "Jumbo", "dimensions": "61×61×61 cm", "max_weight_kg": 30.0 },
    ] }));
    let Json(second) = ask(w.tenant, 2).await.expect("version 2");
    assert_eq!(second.sizes[0].name, "Extra large");
    assert!(ask(w.tenant, 3).await.is_err());
    assert!(ask(Uuid::new_v4(), 1).await.is_err());
}

#[tokio::test]
async fn a_saved_version_keeps_its_price() {
    let w = world();
    let mut first = body(0);
    first["ph_delivery_zones"] = json!([]);
    first["province_zone_map"] = json!([]);
    let mut second = first.clone();
    second["version"] = json!(1);
    second["sea_cargo"][1]["prices"]["xl"] = json!(200);
    second["member_discounts"] = json!(true);
    w.put(w.partner(), w.mine, first).await;
    w.put(w.partner(), w.mine, second).await;

    let mut state = app_state(w.carriers.clone(), Arc::new(Market::default()), AdapterRegistry::new(), "s", None);
    state.box_rates = w.cards.clone();
    let ask = |rate_version: Option<i32>| {
        let req: InternalBoxOffers = serde_json::from_value(json!({
            "tenant_id": w.tenant, "currency": "USD", "mode": "sea", "carrier_id": w.mine,
            "rate_version": rate_version,
            "from": { "country_code": "US", "city": "Honolulu" }, "to": { "country_code": "PH" },
            "boxes": [ { "weight_grams": 1000, "size_id": "xl" } ]
        })).expect("request");
        internal_box_offers(State(state.clone()), Json(req))
    };
    let Json(old) = ask(Some(1)).await.expect("old");
    assert_eq!((old.offers[0].total_cents, old.offers[0].rate_version), (11_000, 1));
    let Json(newest) = ask(None).await.expect("newest");
    assert_eq!((newest.offers[0].total_cents, newest.offers[0].rate_version), (20_000, 2));
    assert_eq!((old.offers[0].member_discounts, newest.offers[0].member_discounts), (false, true));
    let Json(gone) = ask(Some(9)).await.expect("unknown version");
    assert!(gone.offers.is_empty());
}

// ── Only open partners are offered new work ──────────────────────────────────

const SECRET: &str = "test-internal";

/// The real internal router reads the secret from the environment.
fn internal_secret() -> String {
    static SET: std::sync::Once = std::sync::Once::new();
    SET.call_once(|| {
        if logisticos_auth::internal::secret().is_empty() {
            std::env::set_var(logisticos_auth::internal::SECRET_ENV, SECRET);
        }
    });
    logisticos_auth::internal::secret()
}

const BOXES: [Service; 2] = [Service::BalikbayanBox, Service::Pickup];

/// Two partners with the same saved card, both with the box services approved.
async fn priced() -> (World, Arc<PartnerServices>) {
    let w = world();
    let mut card = body(0);
    card["ph_delivery_zones"] = json!([]);
    card["province_zone_map"] = json!([]);
    card["packing"] = packing();
    for carrier in [w.mine, w.rival] {
        let (s, b) = w.put(w.admin(), carrier, card.clone()).await;
        assert_eq!(s, StatusCode::OK, "{b}");
    }
    let services = Arc::new(PartnerServices::default());
    services.add_partner(w.tenant, w.mine, &BOXES);
    services.add_partner(w.tenant, w.rival, &BOXES);
    (w, services)
}

/// A call on the real internal router, with the secret order-intake sends.
async fn internal(
    w: &World, services: &Arc<PartnerServices>, enforce: bool, method: Method, path: String, body: Value,
) -> (StatusCode, Value) {
    let secret = internal_secret();
    let mut state = app_state(w.carriers.clone(), Arc::new(Market::default()), AdapterRegistry::new(), "s", None);
    state.box_rates = w.cards.clone();
    state.partner_services = services.clone();
    state.gate = Arc::new(ServiceGate::new(services.clone(), enforce));
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(logisticos_auth::internal::HEADER, secret)
        .body(if body.is_null() { Body::empty() } else { Body::from(body.to_string()) })
        .expect("request");
    let resp = super::internal_router().with_state(state).oneshot(req).await.expect("response");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.expect("body");
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// `extra` adds or replaces fields of the question.
async fn box_offers(w: &World, services: &Arc<PartnerServices>, enforce: bool, extra: Value) -> (StatusCode, Value) {
    let mut q = json!({
        "tenant_id": w.tenant, "currency": "USD", "mode": "sea",
        "from": { "country_code": "US", "city": "Honolulu" }, "to": { "country_code": "PH" },
        "boxes": [ { "weight_grams": 1000, "size_id": "xl" } ]
    });
    for (k, v) in extra.as_object().expect("object") {
        q[k.as_str()] = v.clone();
    }
    internal(w, services, enforce, Method::POST, "/v1/internal/box-offers".into(), q).await
}

async fn packing_of(w: &World, services: &Arc<PartnerServices>, enforce: bool) -> (StatusCode, Value) {
    let q = json!({
        "tenant_id": w.tenant, "currency": "USD", "from": { "country_code": "US", "city": "Honolulu" }
    });
    internal(w, services, enforce, Method::POST, "/v1/internal/packing-offers".into(), q).await
}

async fn box_sizes(
    w: &World, services: &Arc<PartnerServices>, enforce: bool, carrier: Uuid, placed: &str,
) -> (StatusCode, Value) {
    let path = format!(
        "/v1/internal/carriers/{carrier}/box-sizes?tenant_id={}&rate_version=1{placed}", w.tenant,
    );
    internal(w, services, enforce, Method::GET, path, Value::Null).await
}

/// The partners in a list of offers, whatever the order.
fn offered(b: &Value, list: &str) -> std::collections::BTreeSet<String> {
    b[list].as_array().expect("list").iter()
        .map(|o| o["carrier_id"].as_str().expect("id").to_owned())
        .collect()
}

fn only(ids: &[Uuid]) -> std::collections::BTreeSet<String> {
    ids.iter().map(Uuid::to_string).collect()
}

#[tokio::test]
async fn a_closed_partner_gets_no_box_or_packing_offer() {
    let (w, services) = priced().await;
    let (s, b) = box_offers(&w, &services, true, json!({})).await;
    assert_eq!((s, offered(&b, "offers")), (StatusCode::OK, only(&[w.mine, w.rival])), "{b}");

    // Pickup closed closes the box service too.
    services.stop(w.mine, Service::Pickup);
    let (s, b) = box_offers(&w, &services, true, json!({})).await;
    assert_eq!((s, offered(&b, "offers")), (StatusCode::OK, only(&[w.rival])), "{b}");
    let (s, b) = packing_of(&w, &services, true).await;
    assert_eq!((s, offered(&b, "partners")), (StatusCode::OK, only(&[w.rival])), "{b}");

    // Naming the closed partner is not a route it does not serve.
    let asked_for_mine = json!({ "carrier_id": w.mine });
    let (_, b) = box_offers(&w, &services, true, asked_for_mine).await;
    assert_eq!(b, json!({ "has_rates": true, "offers": [], "reason": null }));

    // With none open the company still has partner rates: the customer is asked
    // to choose again and is not moved to the usual price.
    services.stop(w.rival, Service::BalikbayanBox);
    let (_, b) = box_offers(&w, &services, true, json!({})).await;
    assert_eq!(b, json!({ "has_rates": true, "offers": [], "reason": null }));
    let (_, b) = packing_of(&w, &services, true).await;
    assert_eq!(b, json!({ "partners": [] }));
}

#[tokio::test]
async fn naming_an_old_price_version_does_not_pass_the_check() {
    let (w, services) = priced().await;
    services.stop(w.mine, Service::BalikbayanBox);
    for extra in [
        json!({ "carrier_id": w.mine, "rate_version": 1 }),
        json!({ "carrier_id": w.mine, "rate_version": 1, "placed_order": false }),
    ] {
        let (s, b) = box_offers(&w, &services, true, extra).await;
        assert_eq!((s, offered(&b, "offers")), (StatusCode::OK, only(&[])), "{b}");
    }
}

#[tokio::test]
async fn box_sizes_for_a_new_order_are_refused_when_closed() {
    let (w, services) = priced().await;
    services.stop(w.mine, Service::BalikbayanBox);
    for placed in ["", "&placed_order=false"] {
        let (s, b) = box_sizes(&w, &services, true, w.mine, placed).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    }
    let (s, b) = box_sizes(&w, &services, true, w.mine, "&placed_order=true").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = box_sizes(&w, &services, true, w.rival, "").await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

#[tokio::test]
async fn a_placed_order_is_priced_for_a_stopped_partner() {
    let (w, services) = priced().await;
    services.stop(w.mine, Service::BalikbayanBox);
    services.stop(w.mine, Service::Pickup);
    for extra in [
        json!({ "carrier_id": w.mine, "placed_order": true }),
        json!({ "carrier_id": w.mine, "rate_version": 1, "placed_order": true }),
    ] {
        let (s, b) = box_offers(&w, &services, true, extra).await;
        assert_eq!((s, offered(&b, "offers")), (StatusCode::OK, only(&[w.mine])), "{b}");
    }
    // Not even asked: a placed order cannot fail on the check.
    services.reads_fail.store(true, Ordering::SeqCst);
    let (s, b) = box_offers(&w, &services, true, json!({ "carrier_id": w.mine, "placed_order": true })).await;
    assert_eq!((s, offered(&b, "offers")), (StatusCode::OK, only(&[w.mine])), "{b}");
    let (s, b) = box_sizes(&w, &services, true, w.mine, "&placed_order=true").await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

/// Every question order-intake asks, answered.
async fn every_answer(w: &World, services: &Arc<PartnerServices>, enforce: bool) -> Vec<(StatusCode, Value)> {
    vec![
        box_offers(w, services, enforce, json!({})).await,
        box_offers(w, services, enforce, json!({ "carrier_id": w.mine, "rate_version": 1 })).await,
        box_offers(w, services, enforce, json!({ "carrier_id": w.mine, "placed_order": true })).await,
        packing_of(w, services, enforce).await,
        box_sizes(w, services, enforce, w.mine, "").await,
        box_sizes(w, services, enforce, w.mine, "&placed_order=true").await,
    ]
}

#[tokio::test]
async fn report_mode_refuses_nothing() {
    let (w, services) = priced().await;
    // With every partner open, these are the answers of before there was a check.
    let today = every_answer(&w, &services, true).await;
    assert!(today.iter().all(|(s, _)| *s == StatusCode::OK), "{today:?}");

    services.stop(w.mine, Service::BalikbayanBox);
    services.stop(w.rival, Service::Pickup);
    assert_eq!(every_answer(&w, &services, false).await, today);

    // Nor when the check itself cannot be made.
    services.reads_fail.store(true, Ordering::SeqCst);
    assert_eq!(every_answer(&w, &services, false).await, today);
}

#[tokio::test]
async fn a_check_that_cannot_be_made_is_an_error_when_enforcing() {
    let (w, services) = priced().await;
    services.reads_fail.store(true, Ordering::SeqCst);
    for (s, b) in [
        box_offers(&w, &services, true, json!({})).await,
        packing_of(&w, &services, true).await,
        box_sizes(&w, &services, true, w.mine, "").await,
    ] {
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{b}");
    }
}

#[tokio::test]
async fn a_partner_sees_only_its_own_price_in_the_calculator() {
    let w = world();
    for c in w.carriers.0.lock().expect("lock").iter_mut() {
        c.activate().expect("active");
        c.rate_cards = vec![RateCard {
            service_type: "standard".into(), base_rate_cents: 500, per_kg_cents: 100,
            max_weight_kg: 30.0, coverage_zones: vec![],
        }];
    }
    let quoted = |claims: Claims| {
        let state = app_state(w.carriers.clone(), Arc::new(Market::default()), AdapterRegistry::new(), "s", None);
        async move {
            let app = super::router()
                .layer(axum::middleware::from_fn(move |mut req: Request<Body>, next: Next| {
                    let claims = claims.clone();
                    async move {
                        req.extensions_mut().insert(claims);
                        next.run(req).await
                    }
                }))
                .with_state(state);
            let req = Request::builder()
                .uri("/v1/carriers/rate-shop?service_type=standard&weight_kg=2")
                .body(Body::empty())
                .expect("request");
            let resp = app.oneshot(req).await.expect("response");
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.expect("body");
            (status, serde_json::from_slice::<Value>(&bytes).unwrap_or_default())
        }
    };
    // Refused with the rollout switch off (the default here) as with it on.
    let (status, b) = quoted(w.claims("partner", None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{b}");
    assert!(b.get("quotes").is_none(), "{b}");
    let quoted = |claims: Claims| {
        let asked = quoted(claims);
        async move {
            let (status, b) = asked.await;
            assert_eq!(status, StatusCode::OK, "{b}");
            offered(&b, "quotes")
        }
    };
    assert_eq!(quoted(w.partner()).await, only(&[w.mine]));
    assert_eq!(quoted(w.admin()).await, only(&[w.mine, w.rival]));
    // A login bound to a record that sells nothing sees no one's price.
    assert_eq!(quoted(w.claims("partner", Some(Uuid::new_v4()))).await, only(&[]));
}
