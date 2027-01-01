//! A partner applying for services, through the real router.

use std::sync::{atomic::Ordering, Arc};

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
    middleware::Next,
};
use chrono::{Duration, Utc};
use logisticos_auth::{claims::Claims, rbac::default_permissions_for_role};
use logisticos_types::TenantId;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use crate::domain::entities::{Carrier, SlaCommitment};
use crate::domain::partner_services::{Country, Facts, PartnerService, ProofRule, Service, Status};
use crate::infrastructure::adapters::AdapterRegistry;
use crate::infrastructure::compliance_client::PartnerDocument;
use crate::test_support::{app_state, Carriers, Market, PartnerDocs, PartnerServices};

const LICENCE: &str = "UAE_PARTNER_TRADE_LICENSE";
const INSURANCE: &str = "UAE_PARTNER_GOODS_INSURANCE";

struct World {
    carriers: Arc<Carriers>,
    services: Arc<PartnerServices>,
    docs:     Arc<PartnerDocs>,
    tenant:   Uuid,
    mine:     Uuid,
    rival:    Uuid,
    foreign:  Uuid,
    /// A MicroHub: a carrier record that is not a partner.
    hub:      Uuid,
}

fn carrier(tenant: Uuid, code: &str) -> Carrier {
    Carrier::new(
        TenantId::from_uuid(tenant), code.into(), code.into(), format!("{code}@x.test"),
        SlaCommitment { on_time_target_pct: 90.0, max_delivery_days: 3, penalty_per_breach: 0 },
    )
}

fn world() -> World {
    let (tenant, other) = (Uuid::new_v4(), Uuid::new_v4());
    let records = vec![
        carrier(tenant, "MINE"), carrier(tenant, "RIVAL"), carrier(other, "FOREIGN"), carrier(tenant, "HUB"),
    ];
    let [mine, rival, foreign, hub] = [0, 1, 2, 3].map(|i| records[i].id.inner());

    let services = PartnerServices::default();
    for (t, id) in [(tenant, mine), (tenant, rival), (other, foreign)] {
        services.partners.lock().expect("lock").push((t, Facts {
            carrier_id: id, name: "Partner".into(), active: true, has_price_card: true, services: vec![],
        }));
    }
    let rule = |code: &str, name: &str| ProofRule { code: code.into(), name: name.into(), needs_end_date: true };
    for (service, codes) in [
        (Service::BalikbayanBox, &[LICENCE][..]),
        (Service::Pickup, &[INSURANCE, LICENCE][..]),
    ] {
        for code in codes {
            let name = if *code == LICENCE { "Trade licence" } else { "Goods in transit insurance" };
            services.rules.lock().expect("lock").push((service, Country::Uae, rule(code, name)));
        }
    }

    World {
        carriers: Arc::new(Carriers(records.into())),
        services: Arc::new(services),
        docs: Arc::new(PartnerDocs::default()),
        tenant, mine, rival, foreign, hub,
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

    async fn send(&self, claims: Claims, method: Method, path: String, body: Value) -> (StatusCode, Value) {
        let mut state = app_state(
            self.carriers.clone(), Arc::new(Market::default()), AdapterRegistry::new(), "s", None,
        );
        state.partner_services = self.services.clone();
        state.partner_documents = self.docs.clone();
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
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(if body.is_null() { Body::empty() } else { Body::from(body.to_string()) })
            .expect("request");
        let resp = app.oneshot(req).await.expect("response");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn list(&self, claims: Claims, carrier: Uuid) -> (StatusCode, Value) {
        self.send(claims, Method::GET, format!("/v1/carriers/{carrier}/services"), Value::Null).await
    }

    async fn put(&self, claims: Claims, carrier: Uuid, service: &str, body: Value) -> (StatusCode, Value) {
        let path = format!("/v1/carriers/{carrier}/services/{service}");
        self.send(claims, Method::PUT, path, body).await
    }

    /// `pause` or `resume`.
    async fn switch(&self, claims: Claims, carrier: Uuid, service: &str, to: &str, version: i32) -> (StatusCode, Value) {
        let path = format!("/v1/carriers/{carrier}/services/{service}/{to}");
        self.send(claims, Method::POST, path, json!({ "version": version })).await
    }

    async fn events(&self, claims: Claims, carrier: Uuid, service: &str) -> (StatusCode, Value) {
        let path = format!("/v1/carriers/{carrier}/services/{service}/events");
        self.send(claims, Method::GET, path, Value::Null).await
    }

    /// One service as the partner's list shows it.
    async fn view(&self, service: &str) -> Value {
        let (status, body) = self.list(self.partner(), self.mine).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        entry(&body, service)
    }

    /// A document of `mine`, sent `age_days` ago.
    fn upload(&self, code: &str, status: &str, expires_in_days: i64, age_days: i64) -> Uuid {
        let id = Uuid::new_v4();
        self.docs.docs.lock().expect("lock").push((self.tenant, self.mine, PartnerDocument {
            id,
            code: code.into(),
            name: code.into(),
            status: status.into(),
            expiry_date: Some((Utc::now() + Duration::days(expires_in_days)).date_naive()),
            rejection_reason: (status == "rejected").then(|| "blurred".into()),
            submitted_at: Utc::now() - Duration::days(age_days),
        }));
        id
    }

    fn approved(&self, service: Service) {
        self.services.rows.lock().expect("lock").push(PartnerService {
            status: Status::Approved,
            version: 1,
            ..PartnerService::new(self.tenant, self.mine, service)
        });
    }

    fn rows(&self) -> usize { self.services.rows.lock().expect("lock").len() }
}

fn entry(list: &Value, service: &str) -> Value {
    list["data"]["services"]
        .as_array()
        .expect("services")
        .iter()
        .find(|s| s["service"] == service)
        .expect("listed")
        .clone()
}

fn save(version: i32, submit: bool) -> Value {
    json!({ "version": version, "submit": submit, "details": { "country": "UAE", "cities": ["Dubai"] } })
}

fn message(body: &Value) -> &str {
    body["error"]["message"].as_str().expect("message")
}

#[tokio::test]
async fn all_eight_services_are_listed_and_four_cannot_be_applied_for() {
    let w = world();
    let (status, body) = w.list(w.partner(), w.mine).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["partner_active"], true);
    assert_eq!(body["data"]["enforced"], false);
    assert_eq!(body["data"]["documents_available"], true);
    let listed: Vec<(&str, bool)> = body["data"]["services"].as_array().expect("services").iter()
        .map(|s| (s["service"].as_str().expect("name"), s["can_apply"].as_bool().expect("flag")))
        .collect();
    assert_eq!(listed, [
        ("balikbayan_box", true), ("pickup", true), ("last_mile", true), ("freight", true),
        ("microhub", false), ("hub", false), ("relocation", false), ("fulfillment", false),
    ]);
    assert_eq!(entry(&body, "pickup"), json!({
        "service": "pickup", "can_apply": true, "state": "not_offered", "paused": false,
        "details": { "country": null, "cities": [], "modes": [], "routes": "" },
        "pending_details": null, "valid_until": null, "carried_over": false, "reason": null,
        "version": 0, "closed_because": "not_offered", "documents": [],
    }));

    let (status, body) = w.put(w.partner(), w.mine, "microhub", save(0, false)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(message(&body).ends_with("This service is not open yet."), "{body}");
    let (status, _) = w.put(w.partner(), w.mine, "teleport", save(0, false)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(w.rows(), 0);
}

#[tokio::test]
async fn a_partner_saves_a_draft_and_then_sends_it() {
    let w = world();
    let (status, draft) = w.put(w.partner(), w.mine, "pickup", save(0, false)).await;
    assert_eq!(status, StatusCode::OK, "{draft}");
    assert_eq!((&draft["state"], &draft["version"]), (&json!("draft"), &json!(1)));
    assert_eq!(draft["closed_because"], "not_approved");
    assert_eq!(draft["documents"], json!([
        { "code": INSURANCE, "name": "Goods in transit insurance", "needs_end_date": true,
          "state": "missing", "document_id": null, "expiry_date": null, "rejection_reason": null },
        { "code": LICENCE, "name": "Trade licence", "needs_end_date": true,
          "state": "missing", "document_id": null, "expiry_date": null, "rejection_reason": null },
    ]));

    let licence = w.upload(LICENCE, "approved", 90, 1);
    w.upload(INSURANCE, "submitted", 90, 1);
    let (status, sent) = w.put(w.partner(), w.mine, "pickup", save(1, true)).await;
    assert_eq!(status, StatusCode::OK, "{sent}");
    assert_eq!((&sent["state"], &sent["version"]), (&json!("waiting"), &json!(2)));
    assert_eq!(sent["documents"][0]["state"], "waiting");
    assert_eq!(sent["documents"][1]["state"], "approved");
    assert_eq!(sent["documents"][1]["document_id"], json!(licence));
    assert_eq!(w.view("pickup").await, sent);

    let (status, history) = w.events(w.partner(), w.mine, "pickup").await;
    assert_eq!(status, StatusCode::OK, "{history}");
    let actions: Vec<&str> = history["data"].as_array().expect("events").iter()
        .map(|e| e["action"].as_str().expect("action")).collect();
    assert_eq!(actions, ["saved", "submitted"]);
}

#[tokio::test]
async fn sending_without_every_document_is_refused() {
    let w = world();
    let (status, body) = w.put(w.partner(), w.mine, "pickup", save(0, true)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(message(&body).contains("Goods in transit insurance, Trade licence"), "{body}");

    w.upload(LICENCE, "under_review", 90, 1);
    let (status, body) = w.put(w.partner(), w.mine, "pickup", save(0, true)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(message(&body).contains("Goods in transit insurance"), "{body}");
    assert!(!message(&body).contains("Trade licence"), "{body}");
    assert_eq!(w.rows(), 0);
}

#[tokio::test]
async fn a_rejected_or_expired_document_counts_as_missing() {
    // The newest that was not replaced decides.
    for (status, expires, shown) in [
        ("rejected", 90, "rejected"),
        ("expired", 90, "expired"),
        ("approved", -2, "expired"),
    ] {
        let w = world();
        w.upload(INSURANCE, "approved", 90, 1);
        w.upload(LICENCE, "approved", 90, 5);
        w.upload(LICENCE, status, expires, 1);
        w.upload(LICENCE, "superseded", 90, 0);
        let (code, body) = w.put(w.partner(), w.mine, "pickup", save(0, true)).await;
        assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY, "{status} {body}");
        assert!(message(&body).contains("Trade licence"), "{body}");

        w.put(w.partner(), w.mine, "pickup", save(0, false)).await;
        let licence = &w.view("pickup").await["documents"][1];
        assert_eq!(licence["state"], shown, "{status} {expires}");
        if status == "rejected" {
            assert_eq!(licence["rejection_reason"], "blurred");
        }
    }
}

#[tokio::test]
async fn one_trade_licence_serves_two_services() {
    let w = world();
    let licence = w.upload(LICENCE, "submitted", 90, 1);
    w.upload(INSURANCE, "submitted", 90, 1);
    for service in ["pickup", "balikbayan_box"] {
        let (status, body) = w.put(w.partner(), w.mine, service, save(0, true)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let shown = body["documents"].as_array().expect("documents").last().expect("licence").clone();
        assert_eq!(shown["document_id"], json!(licence));
    }
}

#[tokio::test]
async fn another_partner_sees_not_found() {
    let w = world();
    for id in [w.rival, w.foreign, w.hub, Uuid::new_v4()] {
        let (s, b) = w.list(w.partner(), id).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
        let (s, b) = w.put(w.partner(), id, "pickup", save(0, false)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
        let (s, b) = w.switch(w.partner(), id, "pickup", "pause", 1).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
        let (s, b) = w.events(w.partner(), id, "pickup").await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    }
    assert_eq!(w.rows(), 0);
}

#[tokio::test]
async fn company_staff_cannot_apply_for_a_partner() {
    let w = world();
    w.approved(Service::Pickup);
    let (s, b) = w.put(w.admin(), w.mine, "last_mile", save(0, false)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    let (s, b) = w.switch(w.admin(), w.mine, "pickup", "pause", 1).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    assert_eq!(w.rows(), 1);

    let (s, b) = w.list(w.admin(), w.mine).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(entry(&b, "pickup")["state"], "open");
    let (s, _) = w.events(w.admin(), w.mine, "pickup").await;
    assert_eq!(s, StatusCode::OK);
    // A MicroHub and another company's partner are not there for staff either.
    for id in [w.hub, w.foreign] {
        let (s, b) = w.list(w.admin(), id).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
        let (s, b) = w.put(w.admin(), id, "pickup", save(0, false)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    }
}

#[tokio::test]
async fn a_partner_login_with_an_admin_role_reaches_only_its_own_record() {
    let w = world();
    let claims = w.claims("admin", Some(w.mine));
    for id in [w.rival, w.foreign] {
        let (s, b) = w.list(claims.clone(), id).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
        let (s, b) = w.put(claims.clone(), id, "pickup", save(0, false)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    }
    let (s, b) = w.list(claims, w.mine).await;
    assert_eq!(s, StatusCode::OK, "{b}");
}

#[tokio::test]
async fn a_partner_waiting_for_activation_can_apply() {
    let w = world();
    w.services.partners.lock().expect("lock")[0].1.active = false;
    let (s, b) = w.put(w.partner(), w.mine, "pickup", save(0, false)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["closed_because"], "partner_not_active");
    let (_, list) = w.list(w.partner(), w.mine).await;
    assert_eq!(list["data"]["partner_active"], false);
}

#[tokio::test]
async fn services_are_listed_when_documents_cannot_be_read() {
    let w = world();
    w.docs.unreadable.store(true, Ordering::SeqCst);
    let (s, b) = w.put(w.partner(), w.mine, "pickup", save(0, false)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // Nothing is claimed about documents that cannot be read.
    assert_eq!(b["documents"], json!([]));

    let (s, list) = w.list(w.partner(), w.mine).await;
    assert_eq!(s, StatusCode::OK, "{list}");
    assert_eq!(list["data"]["documents_available"], false);
    assert_eq!(entry(&list, "pickup")["state"], "draft");

    let (s, b) = w.put(w.partner(), w.mine, "pickup", save(1, true)).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{b}");
    assert_eq!(w.view("pickup").await["version"], 1);
}

#[tokio::test]
async fn saving_an_old_version_is_a_conflict() {
    let w = world();
    w.put(w.partner(), w.mine, "pickup", save(0, false)).await;
    for version in [0, 2] {
        let (s, b) = w.put(w.partner(), w.mine, "pickup", save(version, false)).await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
    }
    let (s, b) = w.switch(w.partner(), w.mine, "pickup", "pause", 0).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert_eq!(w.view("pickup").await["version"], 1);
}

#[tokio::test]
async fn pausing_closes_and_resuming_opens() {
    let w = world();
    w.approved(Service::Pickup);
    let (s, b) = w.switch(w.partner(), w.mine, "pickup", "pause", 1).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        (&b["state"], &b["paused"], &b["closed_because"], &b["version"]),
        (&json!("paused"), &json!(true), &json!("paused"), &json!(2)),
    );
    let (s, b) = w.switch(w.partner(), w.mine, "pickup", "resume", 2).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((&b["state"], &b["closed_because"]), (&json!("open"), &Value::Null));
    let (s, b) = w.switch(w.partner(), w.mine, "last_mile", "pause", 0).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
}

#[tokio::test]
async fn the_state_is_the_services_own_and_closed_because_is_the_whole_rule() {
    let w = world();
    // Open by itself, but the boxes need pickup too.
    w.approved(Service::BalikbayanBox);
    let boxes = w.view("balikbayan_box").await;
    assert_eq!((&boxes["state"], &boxes["closed_because"]), (&json!("open"), &json!("pickup_not_open")));

    w.services.rows.lock().expect("lock")[0].valid_until = Some((Utc::now() - Duration::days(2)).date_naive());
    let boxes = w.view("balikbayan_box").await;
    assert_eq!((&boxes["state"], &boxes["closed_because"]), (&json!("expired"), &json!("proof_expired")));
}

#[tokio::test]
async fn the_documents_follow_the_country_of_a_waiting_change() {
    let w = world();
    w.approved(Service::Pickup);
    assert_eq!(w.view("pickup").await["documents"], json!([]));
    w.upload(LICENCE, "approved", 90, 1);
    w.upload(INSURANCE, "approved", 90, 1);
    let (s, b) = w.put(w.partner(), w.mine, "pickup", save(1, true)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((&b["state"], &b["pending_details"]["country"]), (&json!("open"), &json!("UAE")));
    assert_eq!(b["documents"].as_array().expect("documents").len(), 2);
}

#[tokio::test]
async fn details_are_kept_within_limits() {
    let w = world();
    let with = |details: Value| json!({ "version": 0, "submit": false, "details": details });
    for details in [
        json!({ "cities": vec!["Dubai"; 51] }),
        json!({ "cities": ["a".repeat(81)] }),
        json!({ "routes": "a".repeat(1001) }),
    ] {
        let (s, b) = w.put(w.partner(), w.mine, "freight", with(details)).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    }
    assert_eq!(w.rows(), 0);

    let mut cities = vec!["a".repeat(80); 50];
    cities.extend(["".into(), "  ".into()]);
    let (s, b) = w.put(w.partner(), w.mine, "freight",
        with(json!({ "cities": cities, "routes": "a".repeat(1000) }))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["details"]["cities"].as_array().expect("cities").len(), 50);
}
