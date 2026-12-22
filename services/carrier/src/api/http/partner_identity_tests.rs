//! Which carrier a partner token operates, and what keeps that stable.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
    middleware::Next,
    Router,
};
use logisticos_auth::{claims::Claims, rbac::default_permissions_for_role};
use logisticos_types::TenantId;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use crate::domain::entities::{Carrier, ComplianceStatus, SlaCommitment};
use crate::infrastructure::adapters::AdapterRegistry;
use crate::test_support::{app_state, Carriers, Market};

const MINE: &str = "ops@mine.test";
const RIVAL: &str = "ops@rival.test";

struct World {
    carriers: Arc<Carriers>,
    tenant:   Uuid,
    mine:     Uuid,
    rival:    Uuid,
}

fn carrier(tenant: Uuid, code: &str, email: &str) -> Carrier {
    Carrier::new(
        TenantId::from_uuid(tenant), code.into(), code.into(), email.into(),
        SlaCommitment { on_time_target_pct: 90.0, max_delivery_days: 3, penalty_per_breach: 0 },
    )
}

fn world() -> World {
    let tenant = Uuid::new_v4();
    let (a, b) = (carrier(tenant, "MINE", MINE), carrier(tenant, "RIVAL", RIVAL));
    let (mine, rival) = (a.id.inner(), b.id.inner());
    World { carriers: Arc::new(Carriers(vec![a, b].into())), tenant, mine, rival }
}

impl World {
    fn claims(&self, role: &str, email: &str, pid: Option<Uuid>) -> Claims {
        Claims::new(
            Uuid::new_v4(), self.tenant, "t".into(), "enterprise".into(), email.into(),
            vec![role.into()],
            default_permissions_for_role(role).iter().map(|p| (*p).to_string()).collect(),
            300,
        )
        .with_partner(pid)
    }

    fn partner(&self, pid: Option<Uuid>) -> Claims { self.claims("partner", MINE, pid) }

    fn admin(&self) -> Claims { self.claims("admin", "admin@t.test", None) }

    fn app(&self, claims: Claims) -> Router {
        let state = app_state(
            self.carriers.clone(), Arc::new(Market::default()), AdapterRegistry::new(), "s", None,
        );
        super::router()
            .layer(axum::middleware::from_fn(move |mut req: Request<Body>, next: Next| {
                let claims = claims.clone();
                async move {
                    req.extensions_mut().insert(claims);
                    next.run(req).await
                }
            }))
            .with_state(state)
    }

    async fn send(&self, claims: Claims, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
            .expect("request");
        let resp = self.app(claims).oneshot(req).await.expect("response");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn stored(&self, id: Uuid) -> Carrier {
        self.carriers.0.lock().expect("lock").iter().find(|c| c.id.inner() == id).cloned().expect("carrier")
    }
}

fn onboard(code: &str, email: &str) -> Option<Value> {
    Some(json!({ "name": code, "code": code, "contact_email": email, "sla_target": 90.0, "max_delivery_days": 3 }))
}

/// Every route that acts as "my carrier" without naming one in the path.
fn own_carrier_routes() -> Vec<(Method, String, Option<Value>)> {
    let booking = Uuid::new_v4();
    let b = |verb: &str| format!("/v1/marketplace/bookings/{booking}/{verb}");
    vec![
        (Method::GET, "/v1/carriers".into(), None),
        (Method::GET, "/v1/carriers/me".into(), None),
        (Method::GET, "/v1/marketplace/listings".into(), None),
        (Method::DELETE, format!("/v1/marketplace/listings/{booking}"), None),
        (Method::GET, "/v1/marketplace/bookings".into(), None),
        (Method::POST, b("accept"), None),
        (Method::POST, b("driver"), Some(json!({}))),
        (Method::POST, b("reject"), None),
    ]
}

#[tokio::test]
async fn the_partner_claim_decides_the_carrier_not_the_login_email() {
    let w = world();
    // Signed in with the rival's contact address, bound to MINE.
    let claims = w.claims("partner", RIVAL, Some(w.mine));
    let (s, b) = w.send(claims.clone(), Method::GET, "/v1/carriers/me", None).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["code"], "MINE");

    let (_, b) = w.send(claims, Method::GET, "/v1/carriers", None).await;
    assert_eq!(b["count"], 1);
    assert_eq!(b["carriers"][0]["code"], "MINE");
}

#[tokio::test]
async fn a_partner_without_the_claim_is_refused_with_a_stable_code() {
    let w = world();
    for (method, uri, body) in own_carrier_routes() {
        let (s, b) = w.send(w.partner(None), method.clone(), &uri, body).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{method} {uri}: {b}");
        assert_eq!(b["error"]["code"], "PARTNER_CONTEXT_REQUIRED", "{method} {uri}");
    }
    let uri = format!("/v1/carriers/{}", w.mine);
    let (s, b) = w.send(w.partner(None), Method::GET, &uri, None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    assert_eq!(b["error"]["code"], "PARTNER_CONTEXT_REQUIRED");
}

#[tokio::test]
async fn a_claim_for_another_tenants_carrier_reaches_nothing() {
    let w = world();
    let foreign = carrier(Uuid::new_v4(), "FOREIGN", MINE);
    let id = foreign.id.inner();
    w.carriers.0.lock().expect("lock").push(foreign);

    let (s, _) = w.send(w.partner(Some(id)), Method::GET, "/v1/carriers/me", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = w.send(w.partner(Some(id)), Method::GET, &format!("/v1/carriers/{id}"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, b) = w.send(w.partner(Some(id)), Method::GET, "/v1/carriers", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["count"], 0);
}

#[tokio::test]
async fn changing_a_contact_email_does_not_move_anyones_login() {
    let w = world();
    // An operator hands RIVAL the address MINE used to have.
    let (s, b) = w.send(w.admin(), Method::PUT, &format!("/v1/carriers/{}", w.mine),
        Some(json!({ "contact_email": "new@mine.test" }))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = w.send(w.admin(), Method::PUT, &format!("/v1/carriers/{}", w.rival),
        Some(json!({ "contact_email": MINE }))).await;
    assert_eq!(s, StatusCode::OK, "{b}");

    let (_, b) = w.send(w.partner(Some(w.mine)), Method::GET, "/v1/carriers/me", None).await;
    assert_eq!(b["code"], "MINE");
    let (s, _) = w.send(w.partner(Some(w.mine)), Method::GET, &format!("/v1/carriers/{}", w.rival), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_contact_email_in_use_is_refused_on_create() {
    let w = world();
    let (s, b) = w.send(w.admin(), Method::POST, "/v1/carriers", onboard("NEW", "OPS@Rival.Test")).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(w.carriers.0.lock().expect("lock").len(), 2);

    let (s, b) = w.send(w.admin(), Method::POST, "/v1/carriers", onboard("NEW", "ops@new.test")).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
}

#[tokio::test]
async fn another_tenants_contact_email_is_not_in_use_here() {
    let w = world();
    w.carriers.0.lock().expect("lock").push(carrier(Uuid::new_v4(), "FOREIGN", "shared@x.test"));
    let (s, b) = w.send(w.admin(), Method::POST, "/v1/carriers", onboard("NEW", "shared@x.test")).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
}

#[tokio::test]
async fn a_contact_email_in_use_is_refused_on_update() {
    let w = world();
    let uri = format!("/v1/carriers/{}", w.mine);
    for claims in [w.admin(), w.partner(Some(w.mine))] {
        let (s, b) = w.send(claims, Method::PUT, &uri, Some(json!({ "contact_email": "Ops@RIVAL.test" }))).await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
        assert_eq!(w.stored(w.mine).contact_email, MINE);
    }
}

#[tokio::test]
async fn an_unchanged_contact_email_is_not_rechecked() {
    let w = world();
    // Duplicates already stored must not block every later save.
    w.carriers.0.lock().expect("lock").push(carrier(w.tenant, "TWIN", MINE));
    let (s, b) = w.send(w.partner(Some(w.mine)), Method::PUT, &format!("/v1/carriers/{}", w.mine),
        Some(json!({ "name": "Renamed", "contact_email": "OPS@mine.test" }))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(w.stored(w.mine).name, "Renamed");
}

#[tokio::test]
async fn a_partner_cannot_set_its_own_compliance_status() {
    let w = world();
    let (s, _) = w.send(w.partner(Some(w.mine)), Method::PUT, &format!("/v1/carriers/{}", w.mine),
        Some(json!({ "compliance_status": "compliant" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(w.stored(w.mine).compliance_status, ComplianceStatus::PendingSubmission);
}
