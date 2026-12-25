//! Saving and reading box rate cards through the real router.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
    middleware::Next,
};
use logisticos_auth::{claims::Claims, rbac::default_permissions_for_role};
use logisticos_types::TenantId;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use crate::domain::box_rates::{tests::card_json, BoxRates};
use crate::domain::entities::{Carrier, SlaCommitment};
use crate::infrastructure::adapters::AdapterRegistry;
use crate::test_support::{app_state, BoxRateCards, Carriers, Market};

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
