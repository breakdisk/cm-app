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

use crate::application::services::service_gate::ServiceGate;
use crate::domain::entities::{Carrier, SlaCommitment};
use crate::infrastructure::db::partner_service_repo::{OpenBooking, OpenWork};
use crate::infrastructure::db::PartnerServiceRepository;
use crate::domain::partner_services::{Country, Facts, PartnerService, ProofRule, Service, Status};
use crate::infrastructure::adapters::AdapterRegistry;
use crate::infrastructure::compliance_client::PartnerDocument;
use crate::test_support::{app_state, internal_secret, Carriers, Market, PartnerDocs, PartnerServices};

const LICENCE: &str = "UAE_PARTNER_TRADE_LICENSE";
const INSURANCE: &str = "UAE_PARTNER_GOODS_INSURANCE";
const PH_REGISTRATION: &str = "PH_PARTNER_BUSINESS_REGISTRATION";
const PH_INSURANCE: &str = "PH_PARTNER_GOODS_INSURANCE";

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
    enforce:  bool,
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
    for (service, country, code, name) in [
        (Service::BalikbayanBox, Country::Uae, LICENCE, "Trade licence"),
        (Service::BalikbayanBox, Country::Ph, PH_REGISTRATION, "Business registration"),
        (Service::Pickup, Country::Uae, INSURANCE, "Goods in transit insurance"),
        (Service::Pickup, Country::Uae, LICENCE, "Trade licence"),
        (Service::Pickup, Country::Ph, PH_REGISTRATION, "Business registration"),
        (Service::Pickup, Country::Ph, PH_INSURANCE, "Goods in transit insurance"),
    ] {
        let needs_end_date = code != PH_REGISTRATION;
        services.rules.lock().expect("lock").push((service, country, ProofRule {
            code: code.into(), name: name.into(), needs_end_date,
        }));
    }

    World {
        carriers: Arc::new(Carriers(records.into())),
        services: Arc::new(services),
        docs: Arc::new(PartnerDocs::default()),
        tenant, mine, rival, foreign, hub,
        enforce: false,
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
        state.gate = Arc::new(ServiceGate::new(self.services.clone(), self.enforce));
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

fn document<'a>(view: &'a Value, code: &str) -> &'a Value {
    view["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .find(|d| d["code"] == code)
        .expect("listed")
}

/// `(country, code, state)` of every entry.
fn documents(view: &Value) -> Vec<(&str, &str, &str)> {
    view["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .map(|d| (
            d["country"].as_str().expect("country"),
            d["code"].as_str().expect("code"),
            d["state"].as_str().expect("state"),
        ))
        .collect()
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
    let mut pickup = entry(&body, "pickup");
    assert_eq!(documents(&pickup), [
        ("UAE", INSURANCE, "missing"), ("UAE", LICENCE, "missing"),
        ("PH", PH_REGISTRATION, "missing"), ("PH", PH_INSURANCE, "missing"),
    ]);
    assert_eq!(entry(&body, "microhub")["documents"], json!([]));
    pickup.as_object_mut().expect("view").remove("documents");
    assert_eq!(pickup, json!({
        "service": "pickup", "can_apply": true, "state": "not_offered", "paused": false,
        "details": { "country": null, "cities": [], "modes": [], "routes": "" },
        "pending_details": null, "valid_until": null, "carried_over": false, "reason": null,
        "version": 0, "closed_because": "not_offered",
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
    assert_eq!(draft["documents"][1], json!({
        "country": "UAE", "code": LICENCE, "name": "Trade licence", "needs_end_date": true,
        "state": "missing", "document_id": null, "expiry_date": null, "rejection_reason": null,
    }));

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
        assert_eq!(document(&body, LICENCE)["document_id"], json!(licence));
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
    // What to upload is still listed; nothing is claimed about it.
    let unknown = [
        ("UAE", INSURANCE, "unknown"), ("UAE", LICENCE, "unknown"),
        ("PH", PH_REGISTRATION, "unknown"), ("PH", PH_INSURANCE, "unknown"),
    ];
    assert_eq!(documents(&b), unknown);

    let (s, list) = w.list(w.partner(), w.mine).await;
    assert_eq!(s, StatusCode::OK, "{list}");
    assert_eq!(list["data"]["documents_available"], false);
    assert_eq!(entry(&list, "pickup")["state"], "draft");
    assert_eq!(documents(&entry(&list, "pickup")), unknown);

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
async fn a_carried_over_service_shows_what_to_upload_and_can_be_sent() {
    let w = world();
    w.services.rows.lock().expect("lock").push(PartnerService {
        status: Status::Approved,
        carried_over: true,
        version: 1,
        ..PartnerService::new(w.tenant, w.mine, Service::Pickup)
    });
    let before = w.view("pickup").await;
    assert_eq!((&before["state"], &before["details"]["country"]), (&json!("open"), &Value::Null));
    let codes: Vec<&str> = documents(&before).into_iter()
        .filter(|(country, ..)| *country == "PH")
        .map(|(_, code, _)| code)
        .collect();
    assert_eq!(codes, [PH_REGISTRATION, PH_INSURANCE]);
    for code in &codes {
        w.upload(code, "submitted", 90, 1);
    }

    let body = json!({ "version": 1, "submit": true, "details": { "country": "PH", "cities": ["Cebu"] } });
    let (s, sent) = w.put(w.partner(), w.mine, "pickup", body).await;
    assert_eq!(s, StatusCode::OK, "{sent}");
    assert_eq!((&sent["state"], &sent["pending_details"]["country"]), (&json!("open"), &json!("PH")));
    assert_eq!(document(&sent, PH_INSURANCE)["state"], "waiting");
    assert_eq!(w.view("pickup").await, sent);
}

#[tokio::test]
async fn sending_needs_the_documents_of_the_country_being_sent() {
    let w = world();
    w.approved(Service::Pickup);
    w.upload(LICENCE, "approved", 90, 1);
    w.upload(INSURANCE, "approved", 90, 1);
    let body = json!({ "version": 1, "submit": true, "details": { "country": "PH", "cities": ["Cebu"] } });
    let (s, b) = w.put(w.partner(), w.mine, "pickup", body).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert!(message(&b).contains("Business registration, Goods in transit insurance"), "{b}");
    assert_eq!(w.view("pickup").await["version"], 1);
}

#[tokio::test]
async fn a_document_status_that_is_not_known_is_not_enough_to_send() {
    let w = world();
    w.upload(INSURANCE, "approved", 90, 1);
    w.upload(LICENCE, "quarantined", 90, 1);
    let (s, b) = w.put(w.partner(), w.mine, "pickup", save(0, true)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert!(message(&b).contains("Trade licence"), "{b}");
    assert_eq!(document(&w.view("pickup").await, LICENCE)["state"], "unknown");
}

#[tokio::test]
async fn a_saved_change_is_answered_even_when_reading_fails_afterwards() {
    let w = world();
    w.services.reads_fail_after_save.store(true, Ordering::SeqCst);
    let (s, b) = w.put(w.partner(), w.mine, "pickup", save(0, false)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((&b["state"], &b["version"], &b["closed_because"]), (&json!("draft"), &json!(1), &json!("not_approved")));
    assert_eq!(documents(&b).len(), 4);
}

#[tokio::test]
async fn history_names_staff_only_to_the_company() {
    let w = world();
    w.put(w.partner(), w.mine, "pickup", save(0, false)).await;
    let staff = Uuid::new_v4();
    let row = w.services.rows.lock().expect("lock")[0].clone();
    for (version, action, by) in [(2, "approved", staff), (3, "renewed", Uuid::nil())] {
        let next = PartnerService { version, decided_by: Some(staff), ..row.clone() };
        assert!(w.services.save(&next, version - 1, action, by).await.expect("save"));
    }

    let (s, b) = w.events(w.partner(), w.mine, "pickup").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let seen: Vec<&str> = b["data"].as_array().expect("events").iter()
        .map(|e| e["actor"].as_str().expect("actor")).collect();
    assert_eq!(seen, ["partner", "company", "system"]);
    let text = b.to_string();
    for hidden in ["actor_id", "decided_by", "tenant_id", "carrier_id", &staff.to_string()] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
    assert_eq!(b["data"][1]["after"]["version"], 2);
    assert_eq!(b["data"][1]["before"]["status"], "draft");

    // A partner login that also has an admin role and names no partner reads
    // the history as a partner does.
    let mut both = w.claims("admin", None);
    both.roles.push("partner".into());
    let (s, b) = w.events(both, w.mine, "pickup").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let text = b.to_string();
    for hidden in ["actor_id", "decided_by", "tenant_id", "carrier_id", &staff.to_string()] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }

    let (s, b) = w.events(w.admin(), w.mine, "pickup").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"][1]["actor"], "company");
    assert_eq!(b["data"][1]["actor_id"], json!(staff));
    assert_eq!(b["data"][1]["after"]["decided_by"], json!(staff));
}

#[tokio::test]
async fn a_partner_login_without_a_partner_reaches_nothing() {
    let w = world();
    let claims = w.claims("partner", None);
    let (s, b) = w.list(claims.clone(), w.mine).await;
    assert_eq!((s, &b["error"]["code"]), (StatusCode::FORBIDDEN, &json!("PARTNER_CONTEXT_REQUIRED")));
    let (s, b) = w.put(claims.clone(), w.mine, "pickup", save(0, false)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    let (s, b) = w.events(claims, w.mine, "pickup").await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{b}");
    assert_eq!(w.rows(), 0);
}

#[tokio::test]
async fn a_login_bound_to_a_micro_hub_finds_no_partner() {
    let w = world();
    let claims = w.claims("partner", Some(w.hub));
    let (s, b) = w.list(claims.clone(), w.hub).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    let (s, b) = w.put(claims.clone(), w.hub, "pickup", save(0, false)).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    let (s, b) = w.switch(claims.clone(), w.hub, "pickup", "resume", 0).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    let (s, b) = w.events(claims, w.hub, "pickup").await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    assert_eq!(w.rows(), 0);
}

#[tokio::test]
async fn the_list_says_when_closed_services_are_refused() {
    let w = World { enforce: true, ..world() };
    let (s, b) = w.list(w.partner(), w.mine).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["enforced"], true);
}

#[tokio::test]
async fn details_are_kept_within_limits() {
    let w = world();
    let with = |details: Value| json!({ "version": 0, "submit": false, "details": details });
    for details in [
        json!({ "cities": (0..51).map(|i| format!("City {i}")).collect::<Vec<_>>() }),
        json!({ "cities": ["a".repeat(81)] }),
        json!({ "routes": "a".repeat(1001) }),
    ] {
        let (s, b) = w.put(w.partner(), w.mine, "freight", with(details)).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    }
    assert_eq!(w.rows(), 0);

    let mut cities: Vec<String> = (0..50).map(|i| format!("{i:0>80}")).collect();
    let repeats: Vec<String> = cities.iter().map(|c| format!(" {c} ")).collect();
    cities.extend(repeats);
    cities.extend(["".into(), "  ".into()]);
    let (s, b) = w.put(w.partner(), w.mine, "freight",
        with(json!({ "cities": cities, "routes": "a".repeat(1000) }))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["details"]["cities"].as_array().expect("cities").len(), 50);
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused() {
    let w = world();
    // Blank cities are dropped, so only its size is wrong.
    let body = json!({ "version": 0, "submit": false, "details": { "cities": vec!["  "; 20_000] } });
    let (s, b) = w.put(w.partner(), w.mine, "pickup", body).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
    assert!(message(&b).contains("length limit exceeded"), "{b}");
    assert_eq!(w.rows(), 0);

    w.approved(Service::Pickup);
    for to in ["pause", "resume"] {
        let path = format!("/v1/carriers/{}/services/pickup/{to}", w.mine);
        let body = json!({ "version": 1, "padding": "a".repeat(70_000) });
        let (s, b) = w.send(w.partner(), Method::POST, path, body).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
        assert!(message(&b).contains("length limit exceeded"), "{b}");
    }
    assert_eq!(w.view("pickup").await["version"], 1);
}

#[tokio::test]
async fn cities_and_modes_are_kept_once_and_trimmed() {
    let w = world();
    let body = json!({ "version": 0, "submit": false, "details": {
        "cities": [" Dubai ", "Sharjah", "Dubai"], "modes": ["sea", "air", "sea"],
    } });
    let (s, b) = w.put(w.partner(), w.mine, "freight", body).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["details"]["cities"], json!(["Dubai", "Sharjah"]));
    assert_eq!(b["details"]["modes"], json!(["sea", "air"]));
}

// ── The company's decisions ─────────────────────────────────────────────────

impl World {
    /// `approve`, `send-back` or `stop`.
    async fn decide(&self, claims: Claims, carrier: Uuid, service: &str, to: &str, body: Value) -> (StatusCode, Value) {
        let path = format!("/v1/carriers/{carrier}/services/{service}/{to}");
        self.send(claims, Method::POST, path, body).await
    }

    async fn get(&self, claims: Claims, path: &str) -> (StatusCode, Value) {
        self.send(claims, Method::GET, path.to_owned(), Value::Null).await
    }

    /// The partner sends pickup with both documents in the given states.
    async fn apply_for_pickup(&self, licence: &str, insurance: &str) -> (Uuid, Uuid) {
        let licence = self.upload(LICENCE, licence, 90, 2);
        let insurance = self.upload(INSURANCE, insurance, 40, 2);
        let (s, b) = self.put(self.partner(), self.mine, "pickup", save(0, true)).await;
        assert_eq!(s, StatusCode::OK, "{b}");
        (licence, insurance)
    }

    /// The company's review of one document.
    fn review(&self, document: Uuid, status: &str) {
        self.docs.docs.lock().expect("lock").iter_mut()
            .find(|(_, _, d)| d.id == document).expect("document").2.status = status.into();
    }

    fn row(&self) -> PartnerService { self.services.rows.lock().expect("lock")[0].clone() }
}

fn at_version(version: i32) -> Value { json!({ "version": version }) }

#[tokio::test]
async fn approval_needs_every_document_approved() {
    let w = world();
    let (_, insurance) = w.apply_for_pickup("approved", "submitted").await;
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "approve", at_version(1)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert!(message(&b).contains("Goods in transit insurance (waiting for review)"), "{b}");
    assert!(!message(&b).contains("Trade licence"), "{b}");

    for (status, why) in [("rejected", "rejected"), ("expired", "past its end date"), ("superseded", "not uploaded")] {
        w.review(insurance, status);
        let (s, b) = w.decide(w.admin(), w.mine, "pickup", "approve", at_version(1)).await;
        assert_eq!(s, StatusCode::CONFLICT, "{b}");
        assert!(message(&b).contains(&format!("Goods in transit insurance ({why})")), "{b}");
    }
    assert_eq!((w.row().status, w.row().version), (Status::Submitted, 1));
}

#[tokio::test]
async fn approval_needs_the_end_date_the_rule_asks_for() {
    let w = world();
    let (licence, _) = w.apply_for_pickup("approved", "approved").await;
    w.docs.docs.lock().expect("lock").iter_mut()
        .find(|(_, _, d)| d.id == licence).expect("document").2.expiry_date = None;
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "approve", at_version(1)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert!(message(&b).contains("Trade licence (no end date)"), "{b}");
    assert!(!message(&b).contains("Goods in transit insurance"), "{b}");
    assert_eq!((w.row().status, w.row().version), (Status::Submitted, 1));
}

#[tokio::test]
async fn an_approved_document_whose_date_has_passed_is_not_enough() {
    let w = world();
    let (_, insurance) = w.apply_for_pickup("approved", "approved").await;
    w.docs.docs.lock().expect("lock").iter_mut()
        .find(|(_, _, d)| d.id == insurance).expect("document").2.expiry_date =
        Some((Utc::now() - Duration::days(2)).date_naive());
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "approve", at_version(1)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{b}");
    assert!(message(&b).contains("Goods in transit insurance (past its end date)"), "{b}");
    assert_eq!(w.row().status, Status::Submitted);
}

#[tokio::test]
async fn sending_back_a_change_leaves_the_service_open() {
    let w = world();
    w.approved(Service::Pickup);
    w.upload(LICENCE, "approved", 90, 1);
    w.upload(INSURANCE, "approved", 90, 1);
    let (s, b) = w.put(w.partner(), w.mine, "pickup", save(1, true)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["pending_details"]["country"], "UAE");

    let body = json!({ "version": 2, "reason": "Which city?" });
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "send-back", body).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        (&b["state"], &b["reason"], &b["pending_details"]),
        (&json!("open"), &json!("Which city?"), &Value::Null),
    );
    assert_eq!(w.view("pickup").await, b);
}

#[tokio::test]
async fn approval_keeps_what_it_was_based_on() {
    let w = world();
    let (licence, insurance) = w.apply_for_pickup("approved", "approved").await;
    // A proof sent with the request is not read.
    let body = json!({ "version": 1, "proof": [{ "code": LICENCE, "document_id": Uuid::new_v4() }] });
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "approve", body).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let earliest = (Utc::now() + Duration::days(40)).date_naive();
    assert_eq!((&b["state"], &b["version"], &b["valid_until"]), (&json!("open"), &json!(2), &json!(earliest)));
    let proof: Vec<(String, Uuid)> = w.row().proof.into_iter().map(|p| (p.code, p.document_id)).collect();
    assert_eq!(proof, [(INSURANCE.to_owned(), insurance), (LICENCE.to_owned(), licence)]);

    let (_, history) = w.events(w.admin(), w.mine, "pickup").await;
    assert_eq!((&history["data"][1]["action"], &history["data"][1]["actor"]), (&json!("approved"), &json!("company")));
}

#[tokio::test]
async fn a_change_is_approved_on_the_documents_of_its_own_country() {
    let w = world();
    w.approved(Service::Pickup);
    w.upload(PH_REGISTRATION, "approved", 90, 1);
    w.upload(PH_INSURANCE, "approved", 90, 1);
    let body = json!({ "version": 1, "submit": true, "details": { "country": "PH", "cities": ["Cebu"] } });
    let (s, b) = w.put(w.partner(), w.mine, "pickup", body).await;
    assert_eq!(s, StatusCode::OK, "{b}");

    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "approve", at_version(2)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((&b["details"]["country"], &b["pending_details"]), (&json!("PH"), &Value::Null));
}

#[tokio::test]
async fn approving_an_old_version_is_refused() {
    let w = world();
    w.apply_for_pickup("approved", "approved").await;
    // The partner saves after the company loaded the page.
    let (s, b) = w.put(w.partner(), w.mine, "pickup", save(1, true)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    for (to, body) in [
        ("approve", at_version(1)),
        ("send-back", json!({ "version": 1, "reason": "Which city?" })),
        ("stop", json!({ "version": 1, "reason": "Complaints" })),
    ] {
        let (s, b) = w.decide(w.admin(), w.mine, "pickup", to, body).await;
        assert_eq!(s, StatusCode::CONFLICT, "{to} {b}");
    }
    assert_eq!((w.row().status, w.row().version), (Status::Submitted, 2));
}

#[tokio::test]
async fn approval_is_refused_when_documents_cannot_be_read() {
    let w = world();
    w.apply_for_pickup("approved", "approved").await;
    w.docs.unreadable.store(true, Ordering::SeqCst);
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "approve", at_version(1)).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{b}");
    assert_eq!((w.row().status, w.row().version), (Status::Submitted, 1));
}

#[tokio::test]
async fn a_saved_decision_is_answered_even_when_reading_fails_afterwards() {
    let w = world();
    w.approved(Service::Pickup);
    w.services.reads_fail_after_save.store(true, Ordering::SeqCst);
    let body = json!({ "version": 1, "reason": "Complaints" });
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "stop", body).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((&b["state"], &b["version"]), (&json!("stopped"), &json!(2)));
}

#[tokio::test]
async fn there_must_be_something_to_approve() {
    let w = world();
    let (s, b) = w.put(w.partner(), w.mine, "pickup", save(0, false)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    // A draft with no documents is not a matter of documents.
    for (service, version) in [("pickup", 1), ("last_mile", 0)] {
        let (s, b) = w.decide(w.admin(), w.mine, service, "approve", at_version(version)).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b}");
        assert!(message(&b).ends_with("There is nothing to approve."), "{b}");
    }
}

#[tokio::test]
async fn a_carried_over_service_that_was_stopped_is_reopened_without_documents() {
    let w = world();
    w.services.rows.lock().expect("lock").push(PartnerService {
        status: Status::Approved,
        carried_over: true,
        version: 1,
        ..PartnerService::new(w.tenant, w.mine, Service::Pickup)
    });
    // A change waits when the company stops the service.
    for code in [PH_REGISTRATION, PH_INSURANCE] {
        w.upload(code, "submitted", 90, 1);
    }
    let change = json!({ "version": 1, "submit": true, "details": { "country": "PH", "cities": ["Cebu"] } });
    let (s, b) = w.put(w.partner(), w.mine, "pickup", change).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let body = json!({ "version": 2, "reason": "Complaints" });
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "stop", body).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["pending_details"], Value::Null);
    let (_, history) = w.events(w.admin(), w.mine, "pickup").await;
    assert_eq!(history["data"][1]["before"]["pending_details"]["country"], "PH");

    // It opens again as the company had approved it.
    w.docs.unreadable.store(true, Ordering::SeqCst);
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "approve", at_version(3)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!((&b["state"], &b["carried_over"]), (&json!("open"), &json!(true)));
    assert_eq!(b["details"]["country"], Value::Null);
    assert!(w.row().proof.is_empty());
}

#[tokio::test]
async fn a_partner_cannot_approve_itself_even_as_admin() {
    let w = world();
    w.apply_for_pickup("approved", "approved").await;
    let reason = json!({ "version": 1, "reason": "x" });
    // Its own role, and an admin's: neither decides, whatever the rollout switch says.
    for claims in [w.partner(), w.claims("admin", Some(w.mine)), w.claims("partner", None)] {
        for to in ["approve", "send-back", "stop"] {
            let (s, b) = w.decide(claims.clone(), w.mine, "pickup", to, reason.clone()).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{to} {b}");
        }
        for path in [
            "/v1/carriers/service-applications".to_owned(),
            "/v1/carriers/open-for/pickup".to_owned(),
            format!("/v1/carriers/{}/open-work", w.mine),
        ] {
            let (s, b) = w.get(claims.clone(), &path).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{path} {b}");
        }
    }
    assert_eq!((w.row().status, w.row().version), (Status::Submitted, 1));
}

#[tokio::test]
async fn staff_without_carriers_manage_cannot_decide() {
    let w = world();
    for role in ["dispatcher", "merchant", "driver"] {
        let (s, b) = w.decide(w.claims(role, None), w.mine, "pickup", "approve", at_version(0)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role} {b}");
        let (s, b) = w.get(w.claims(role, None), "/v1/carriers/service-applications").await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role} {b}");
    }
}

#[tokio::test]
async fn another_companys_admin_gets_not_found() {
    let w = world();
    let reason = json!({ "version": 0, "reason": "x" });
    for id in [w.foreign, w.hub, Uuid::new_v4()] {
        for to in ["approve", "send-back", "stop"] {
            let (s, b) = w.decide(w.admin(), id, "pickup", to, reason.clone()).await;
            assert_eq!((s, &b["error"]["code"]), (StatusCode::NOT_FOUND, &json!("NOT_FOUND")), "{to} {b}");
        }
        let (s, b) = w.get(w.admin(), &format!("/v1/carriers/{id}/open-work")).await;
        assert_eq!((s, &b["error"]["code"]), (StatusCode::NOT_FOUND, &json!("NOT_FOUND")), "{b}");
    }
    assert_eq!(w.rows(), 0);
}

#[tokio::test]
async fn the_record_is_found_before_the_body_is_judged() {
    let w = world();
    for id in [w.foreign, w.hub, Uuid::new_v4()] {
        for to in ["approve", "send-back", "stop"] {
            let (s, b) = w.decide(w.admin(), id, "pickup", to, json!({ "version": "one" })).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{to} {b}");
        }
    }
}

#[tokio::test]
async fn sending_back_and_stopping_need_a_reason() {
    let w = world();
    w.apply_for_pickup("approved", "approved").await;
    for to in ["send-back", "stop"] {
        for body in [at_version(1), json!({ "version": 1, "reason": "  " }), json!({ "version": 1, "reason": "a".repeat(501) })] {
            let (s, b) = w.decide(w.admin(), w.mine, "pickup", to, body).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{to} {b}");
        }
    }
    assert_eq!(w.row().version, 1);
    // The limit counts what is left after trimming.
    let body = json!({ "version": 1, "reason": format!("  {}  ", "é".repeat(500)) });
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "send-back", body).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["reason"], json!("é".repeat(500)));
}

#[tokio::test]
async fn a_decision_body_over_the_limit_is_refused() {
    let w = world();
    for to in ["approve", "send-back", "stop"] {
        let body = json!({ "version": 0, "padding": "a".repeat(70_000) });
        let (s, b) = w.decide(w.admin(), w.mine, "pickup", to, body).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{to} {b}");
        assert!(message(&b).contains("length limit exceeded"), "{b}");
    }
}

#[tokio::test]
async fn the_partner_reads_the_reason() {
    let w = world();
    w.apply_for_pickup("approved", "approved").await;
    let body = json!({ "version": 1, "reason": " Which city? " });
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "send-back", body).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let view = w.view("pickup").await;
    assert_eq!((&view["state"], &view["reason"]), (&json!("sent_back"), &json!("Which city?")));
    let (_, history) = w.events(w.partner(), w.mine, "pickup").await;
    let entry = &history["data"][1];
    assert_eq!(
        (&entry["action"], &entry["actor"], &entry["reason"]),
        (&json!("sent_back"), &json!("company"), &json!("Which city?")),
    );

    w.put(w.partner(), w.mine, "pickup", save(2, true)).await;
    w.decide(w.admin(), w.mine, "pickup", "approve", at_version(3)).await;
    let body = json!({ "version": 4, "reason": "Complaints" });
    let (s, b) = w.decide(w.admin(), w.mine, "pickup", "stop", body).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let view = w.view("pickup").await;
    assert_eq!((&view["state"], &view["reason"]), (&json!("stopped"), &json!("Complaints")));
    let (_, history) = w.events(w.partner(), w.mine, "pickup").await;
    assert_eq!(history["data"][4]["action"], "stopped");
    assert_eq!(history["data"][4]["actor"], "company");
}

// ── The company's lists ─────────────────────────────────────────────────────

impl World {
    fn row_of(&self, tenant: Uuid, carrier: Uuid, service: Service, status: Status, sent: Option<&str>) {
        self.services.rows.lock().expect("lock").push(PartnerService {
            status,
            version: 1,
            submitted_at: sent.map(|t| t.parse().expect("time")),
            ..PartnerService::new(tenant, carrier, service)
        });
    }
}

#[tokio::test]
async fn applications_are_listed_oldest_first_and_only_for_this_company() {
    let w = world();
    let other = w.services.partners.lock().expect("lock")[2].0;
    w.row_of(w.tenant, w.mine, Service::Pickup, Status::Submitted, Some("2027-01-03T00:00:00Z"));
    w.row_of(w.tenant, w.rival, Service::Freight, Status::Approved, Some("2027-01-02T00:00:00Z"));
    w.services.rows.lock().expect("lock")[1].pending_details = Some(Default::default());
    // Not waiting: approved without a change, a draft, sent back, stopped.
    w.row_of(w.tenant, w.mine, Service::LastMile, Status::Approved, Some("2027-01-01T00:00:00Z"));
    w.row_of(w.tenant, w.mine, Service::Freight, Status::Draft, None);
    w.row_of(w.tenant, w.rival, Service::Pickup, Status::SentBack, Some("2027-01-01T00:00:00Z"));
    w.row_of(w.tenant, w.rival, Service::LastMile, Status::Stopped, Some("2027-01-01T00:00:00Z"));
    w.row_of(other, w.foreign, Service::Pickup, Status::Submitted, Some("2027-01-01T00:00:00Z"));

    // The path is not read as a carrier id.
    let (s, b) = w.get(w.admin(), "/v1/carriers/service-applications").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b, json!({ "total": 2, "data": [
        { "carrier_id": w.rival, "carrier_name": "Partner", "service": "freight",
          "submitted_at": "2027-01-02T00:00:00Z", "is_change": true },
        { "carrier_id": w.mine, "carrier_name": "Partner", "service": "pickup",
          "submitted_at": "2027-01-03T00:00:00Z", "is_change": false },
    ] }));
}

#[tokio::test]
async fn open_work_is_the_partners_own() {
    let w = world();
    let booking = Uuid::new_v4();
    w.services.work.lock().expect("lock").push((w.tenant, w.mine, OpenWork {
        parcels: 3,
        truck_bookings: vec![OpenBooking { id: booking, awb: "CM-PH1-0000001X".into(), status: "pending".into() }],
        truck_bookings_total: 201,
    }));
    let (s, b) = w.get(w.admin(), &format!("/v1/carriers/{}/open-work", w.mine)).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b, json!({ "data": {
        "parcels": 3,
        "truck_bookings": [{ "id": booking, "awb": "CM-PH1-0000001X", "status": "pending" }],
        "truck_bookings_total": 201,
    } }));
    let (s, b) = w.get(w.admin(), &format!("/v1/carriers/{}/open-work", w.rival)).await;
    assert_eq!((s, &b["data"]["parcels"]), (StatusCode::OK, &json!(0)), "{b}");
}

#[tokio::test]
async fn the_choice_list_holds_only_open_partners_by_name() {
    let w = world();
    let other = w.services.partners.lock().expect("lock")[2].0;
    {
        let mut partners = w.services.partners.lock().expect("lock");
        partners[0].1.name = "Zulu".into();
        partners[1].1.name = "alpha".into();
    }
    w.row_of(w.tenant, w.mine, Service::LastMile, Status::Approved, None);
    w.row_of(w.tenant, w.rival, Service::LastMile, Status::Approved, None);
    w.row_of(other, w.foreign, Service::LastMile, Status::Approved, None);

    // The one rule, whatever the enforce setting says.
    for enforce in [false, true] {
        let w = World { enforce, carriers: w.carriers.clone(), services: w.services.clone(), docs: w.docs.clone(), ..w };
        let (s, b) = w.get(w.admin(), "/v1/carriers/open-for/last_mile").await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!(b, json!({ "data": [
            { "carrier_id": w.rival, "name": "alpha" }, { "carrier_id": w.mine, "name": "Zulu" },
        ] }));
    }

    w.services.rows.lock().expect("lock")[0].paused = true;
    w.services.partners.lock().expect("lock")[1].1.active = false;
    for service in ["last_mile", "pickup", "microhub"] {
        let (s, b) = w.get(w.admin(), &format!("/v1/carriers/open-for/{service}")).await;
        assert_eq!((s, &b["data"]), (StatusCode::OK, &json!([])), "{service} {b}");
    }
    let (s, b) = w.get(w.admin(), "/v1/carriers/open-for/teleport").await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
}

// ── The question hub-ops asks ────────────────────────────────────────────────

impl World {
    /// `GET /v1/internal/carriers/:id/services/:service`, on the real internal router.
    async fn open_for(&self, carrier: Uuid, service: &str, tenant: Uuid, secret: bool) -> (StatusCode, Value) {
        let key = internal_secret();
        let mut state = app_state(
            self.carriers.clone(), Arc::new(Market::default()), AdapterRegistry::new(), "s", None,
        );
        state.partner_services = self.services.clone();
        state.gate = Arc::new(ServiceGate::new(self.services.clone(), self.enforce));
        let mut req = Request::builder()
            .uri(format!("/v1/internal/carriers/{carrier}/services/{service}?tenant_id={tenant}"));
        if secret {
            req = req.header(logisticos_auth::internal::HEADER, key);
        }
        let resp = super::internal_router()
            .with_state(state)
            .oneshot(req.body(Body::empty()).expect("request"))
            .await
            .expect("response");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
}

#[tokio::test]
async fn the_internal_question_tells_the_truth_in_both_modes() {
    let mut w = world();
    for enforce in [false, true] {
        w.enforce = enforce;
        let (s, b) = w.open_for(w.mine, "last_mile", w.tenant, true).await;
        assert_eq!((s, b), (StatusCode::OK, json!({ "open": false, "reason": "not_offered", "partner": "Partner" })));
    }
    w.services.rows.lock().expect("lock").push(PartnerService {
        status: Status::Approved, version: 1, ..PartnerService::new(w.tenant, w.mine, Service::LastMile)
    });
    let (s, b) = w.open_for(w.mine, "last_mile", w.tenant, true).await;
    assert_eq!((s, b), (StatusCode::OK, json!({ "open": true, "reason": null, "partner": "Partner" })));

    // Another company's partner, a MicroHub and no one at all are all unknown.
    let unknown = json!({ "open": false, "reason": "unknown_partner", "partner": null });
    for carrier in [w.foreign, w.hub, Uuid::new_v4()] {
        let (s, b) = w.open_for(carrier, "last_mile", w.tenant, true).await;
        assert_eq!((s, b), (StatusCode::OK, unknown.clone()));
    }
    let (s, b) = w.open_for(w.mine, "last_mile", Uuid::new_v4(), true).await;
    assert_eq!((s, b), (StatusCode::OK, unknown));

    let (s, b) = w.open_for(w.mine, "teleport", w.tenant, true).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    let (s, b) = w.open_for(w.mine, "last_mile", w.tenant, false).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{b}");

    // A failing read is never an answer.
    w.services.reads_fail.store(true, Ordering::SeqCst);
    let (s, b) = w.open_for(w.mine, "last_mile", w.tenant, true).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{b}");
}
