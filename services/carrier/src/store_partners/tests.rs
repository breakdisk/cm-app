//! Store rules, versions, the outbox and who may reach what, on real Postgres
//! with carrier's migrations applied. Skipped locally without DATABASE_URL,
//! fatal in CI.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{
    body::Body,
    extract::Path,
    http::{header, Method, Request, StatusCode},
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use logisticos_auth::{claims::Claims, jwt::JwtService, rbac::default_permissions_for_role};
use logisticos_errors::AppError;
use logisticos_types::TenantId;
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower::ServiceExt;
use uuid::Uuid;

use super::outbox::StoreEvents;
use super::service::{NewRate, NewStore, StorePatch, StoreService};
use crate::application::services::{CarrierService, OnboardCarrierCommand, UpdateCarrierCommand};
use crate::infrastructure::adapters::AdapterRegistry;
use crate::infrastructure::db::{PgCarrierRepository, PgSlaRecordRepository};
use crate::infrastructure::driver_ops_client::DriverOpsClient;
use crate::infrastructure::identity_client::IdentityClient;
use crate::infrastructure::{external::ExternalCarrierClient, messaging::CarrierPublisher};
use crate::test_support::{app_state, noop_kafka, Carriers, Market};

#[derive(Default)]
struct Recording {
    sent: Mutex<Vec<Value>>,
    down: AtomicBool,
}

#[async_trait::async_trait]
impl StoreEvents for Recording {
    async fn publish(&self, key: &str, body: &str) -> anyhow::Result<()> {
        if self.down.load(SeqCst) {
            anyhow::bail!("broker down");
        }
        let event: Value = serde_json::from_str(body)?;
        assert_eq!(event["data"]["carrier_id"], key, "events are keyed by the store");
        self.sent.lock().expect("lock").push(event);
        Ok(())
    }
}

impl Recording {
    /// The payloads published for one store, in the order they were sent.
    fn of(&self, store: Uuid) -> Vec<Value> {
        self.sent
            .lock()
            .expect("lock")
            .iter()
            .filter(|e| e["data"]["carrier_id"] == store.to_string())
            .map(|e| e["data"].clone())
            .collect()
    }

    fn versions(&self, store: Uuid) -> Vec<i64> {
        self.of(store).iter().filter_map(|d| d["version"].as_i64()).collect()
    }
}

/// Stand-ins for identity's and driver-ops' internal endpoints.
#[derive(Clone, Default)]
struct Peers {
    /// Identity's memberships by user. Linking creates a missing one, as the
    /// real endpoint does.
    members: Arc<Mutex<HashMap<String, Value>>>,
    refuse_link: Arc<AtomicBool>,
    /// What driver-ops refuses with: status and code.
    driver_refusal: Arc<Mutex<Option<(u16, &'static str)>>>,
    /// Writes to either service, in order.
    writes: Arc<Mutex<Vec<&'static str>>>,
}

impl Peers {
    fn writes(&self) -> Vec<&'static str> {
        self.writes.lock().expect("lock").clone()
    }

    fn edit(&self, user: Uuid, field: &str, value: Value) {
        self.members.lock().expect("lock").get_mut(&user.to_string()).expect("member")[field] = value;
    }
}

async fn peer_server(peers: Peers) -> String {
    let (link, read, drivers) = (peers.clone(), peers.clone(), peers.clone());
    let (unlink, undrive) = (peers.clone(), peers);
    let app = Router::new()
        .route(
            "/v1/internal/partner-memberships",
            post(move |Json(body): Json<Value>| async move {
                link.writes.lock().expect("lock").push("identity");
                if link.refuse_link.load(SeqCst) {
                    return (StatusCode::CONFLICT, Json(json!({ "error": { "message": "suspended" } })));
                }
                let user = body["user_id"].as_str().expect("user").to_owned();
                let mut members = link.members.lock().expect("lock");
                let m = members.entry(user).or_insert_with(|| {
                    json!({ "carrier_id": body["carrier_id"], "role": body["role"],
                            "status": "active", "user_active": true })
                });
                // As identity does: a suspended row comes back only when asked to.
                if m["status"] == "suspended" {
                    if body["reactivate"] != true {
                        return (StatusCode::CONFLICT, Json(json!({ "error": { "message": "suspended" } })));
                    }
                    m["status"] = json!("active");
                }
                (StatusCode::OK, Json(json!({ "data": body })))
            }),
        )
        .route(
            "/v1/internal/partner-memberships/:user_id",
            get(move |Path(user): Path<String>| async move {
                match read.members.lock().expect("lock").get(&user) {
                    Some(m) => (StatusCode::OK, Json(json!({ "data": m }))),
                    None => (StatusCode::NOT_FOUND, Json(Value::Null)),
                }
            })
            .delete(move |Path(user): Path<String>| async move {
                unlink.writes.lock().expect("lock").push("identity-remove");
                if unlink.refuse_link.load(SeqCst) {
                    return StatusCode::INTERNAL_SERVER_ERROR;
                }
                match unlink.members.lock().expect("lock").get_mut(&user) {
                    Some(m) => {
                        m["status"] = json!("suspended");
                        StatusCode::NO_CONTENT
                    }
                    None => StatusCode::NOT_FOUND,
                }
            }),
        )
        .route(
            "/v1/internal/drivers/:user_id/partner",
            post(move || async move {
                drivers.writes.lock().expect("lock").push("driver-ops");
                match *drivers.driver_refusal.lock().expect("lock") {
                    Some((status, code)) => (
                        StatusCode::from_u16(status).expect("status"),
                        Json(json!({ "error": { "code": code } })),
                    ),
                    None => (StatusCode::OK, Json(json!({}))),
                }
            })
            .delete(move || async move {
                undrive.writes.lock().expect("lock").push("driver-ops-remove");
                match *undrive.driver_refusal.lock().expect("lock") {
                    Some((status, code)) => (
                        StatusCode::from_u16(status).expect("status"),
                        Json(json!({ "error": { "code": code } })),
                    ),
                    None => (StatusCode::NO_CONTENT, Json(Value::Null)),
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

struct World {
    pool:   PgPool,
    events: Arc<Recording>,
    peers:  Peers,
    url:    String,
    svc:    Arc<StoreService>,
    tenant: Uuid,
    admin:  Uuid,
}

async fn world() -> Option<World> {
    let Ok(db) = std::env::var("DATABASE_URL") else {
        assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
        eprintln!("skipping: DATABASE_URL not set");
        return None;
    };
    let pool = PgPoolOptions::new().max_connections(8).connect(&db).await.expect("connect");
    let events = Arc::new(Recording::default());
    let peers = Peers::default();
    let url = peer_server(peers.clone()).await;
    let svc = service(&pool, &events, &url);
    Some(World { pool, events, peers, url, svc, tenant: Uuid::new_v4(), admin: Uuid::new_v4() })
}

fn service(pool: &PgPool, events: &Arc<Recording>, url: &str) -> Arc<StoreService> {
    Arc::new(StoreService::new(
        pool.clone(),
        events.clone(),
        Arc::new(IdentityClient::new(url.to_owned(), "test-internal")),
        Arc::new(DriverOpsClient::new(url.to_owned(), "test-internal")),
    ))
}

fn new_store(email: &str) -> NewStore {
    NewStore {
        idempotency_key: Uuid::new_v4().to_string(),
        name: "Corner Store".into(),
        contact_email: email.into(),
        contact_phone: None,
        lat: 14.5995,
        lng: 120.9842,
        daily_capacity: 40,
        max_weight_g: 20_000,
    }
}

fn mail() -> String {
    format!("{}@store.test", Uuid::new_v4().simple())
}

fn rate(fee: i64, after: Option<chrono::Duration>) -> NewRate {
    NewRate {
        delivery_fee_cents: fee,
        failed_attempt_fee_cents: 500,
        effective_from: after.map(|a| Utc::now() + a),
    }
}

fn soon() -> Option<chrono::Duration> {
    Some(chrono::Duration::milliseconds(600))
}

async fn until_due() {
    tokio::time::sleep(Duration::from_millis(900)).await;
}

impl World {
    async fn store(&self) -> Uuid {
        self.svc.create(self.tenant, self.admin, new_store(&mail())).await.expect("create").0.carrier_id
    }

    async fn add_rate(&self, store: Uuid, fee: i64, after: Option<chrono::Duration>) {
        self.svc
            .add_rate(self.tenant, self.admin, store, Some("PHP"), rate(fee, after))
            .await
            .expect("rate");
    }

    async fn link(&self, store: Uuid, role: &str) -> Uuid {
        let user = Uuid::new_v4();
        self.svc.link_member(self.tenant, self.admin, store, user, role).await.expect("link");
        user
    }

    async fn status(&self, store: Uuid, to: &str) -> Result<String, AppError> {
        self.svc.set_status(self.tenant, self.admin, store, to, "test").await.map(|s| s.status)
    }

    async fn active_store(&self) -> Uuid {
        let store = self.store().await;
        self.add_rate(store, 4000, None).await;
        self.link(store, "store_manager").await;
        self.status(store, "active").await.expect("activate");
        store
    }

    fn carriers(&self) -> Arc<CarrierService> {
        Arc::new(CarrierService::new(
            Arc::new(PgCarrierRepository::new(self.pool.clone())),
            Arc::new(PgSlaRecordRepository::new(self.pool.clone())),
            Arc::new(CarrierPublisher::new(noop_kafka())),
            Arc::new(ExternalCarrierClient::new(None).expect("client")),
        ))
    }

    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT COUNT(*) FROM carrier.{table} WHERE tenant_id = $1"))
            .bind(self.tenant)
            .fetch_one(&self.pool)
            .await
            .expect("count")
    }
}

fn onboard(email: &str) -> OnboardCarrierCommand {
    OnboardCarrierCommand {
        name: "Haulier".into(),
        code: Uuid::new_v4().simple().to_string(),
        contact_email: email.into(),
        sla_target: 90.0,
        max_delivery_days: 3,
    }
}

// ── Create and profile ───────────────────────────────────────────────────────

#[tokio::test]
async fn creating_a_store_is_safe_to_repeat() {
    let Some(w) = world().await else { return };
    let new = new_store("Owner@Store.test");
    let (a, b) = tokio::join!(
        w.svc.create(w.tenant, w.admin, new.clone()),
        w.svc.create(w.tenant, w.admin, new.clone()),
    );
    let (a, b) = (a.expect("first"), b.expect("second"));
    assert_eq!(a.0.carrier_id, b.0.carrier_id);
    assert_ne!(a.1, b.1, "exactly one call made it");
    assert_eq!(a.0.status, "applied");
    assert_eq!(a.0.contact_email, "owner@store.test");
    assert!(a.0.rate.is_none());
    assert_eq!(w.count("carriers").await, 1);
    assert_eq!(w.count("store_partner_profiles").await, 1);
    assert_eq!(w.events.versions(a.0.carrier_id), [1]);

    let other = NewStore { name: "Another".into(), ..new };
    let err = w.svc.create(w.tenant, w.admin, other).await.expect_err("same key, other store");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
}

#[tokio::test]
async fn bad_values_are_refused_and_write_nothing() {
    let Some(w) = world().await else { return };
    let ok = new_store(&mail());
    let bad = [
        NewStore { lat: 91.0, ..ok.clone() },
        NewStore { lng: f64::NAN, ..ok.clone() },
        NewStore { lat: 0.0, lng: 0.0, ..ok.clone() },
        NewStore { daily_capacity: 0, ..ok.clone() },
        NewStore { daily_capacity: 10_001, ..ok.clone() },
        NewStore { max_weight_g: 1_000_001, ..ok.clone() },
        NewStore { contact_email: "nobody".into(), ..ok.clone() },
        NewStore { name: "  ".into(), ..ok.clone() },
    ];
    for new in bad {
        let err = w.svc.create(w.tenant, w.admin, new).await.expect_err("refused");
        assert!(matches!(err, AppError::Validation(_)), "{err:?}");
    }
    assert_eq!(w.count("carriers").await, 0);

    let store = w.store().await;
    for (fee, failed, currency) in [
        (0, 0, Some("PHP")),
        (10_000_001, 0, Some("PHP")),
        (100, -1, Some("PHP")),
        (100, 10_000_001, Some("PHP")),
        (100, 0, None),
        (100, 0, Some("php")),
    ] {
        let new = NewRate { delivery_fee_cents: fee, failed_attempt_fee_cents: failed, effective_from: None };
        let err = w.svc.add_rate(w.tenant, w.admin, store, currency, new).await.expect_err("refused");
        assert!(matches!(err, AppError::Validation(_)), "{err:?}");
    }
    for after in [chrono::Duration::hours(-1), chrono::Duration::days(400)] {
        let err = w.svc
            .add_rate(w.tenant, w.admin, store, Some("PHP"), rate(100, Some(after)))
            .await
            .expect_err("refused");
        assert!(matches!(err, AppError::Validation(_)), "{err:?}");
    }
    assert_eq!(w.count("store_partner_rates").await, 0);
}

#[tokio::test]
async fn an_update_raises_the_version_only_when_something_changes() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    let patch = |capacity| StorePatch { daily_capacity: Some(capacity), ..StorePatch::default() };
    assert_eq!(w.svc.update(w.tenant, w.admin, store, patch(40)).await.expect("same").version, 1);
    assert_eq!(w.svc.update(w.tenant, w.admin, store, patch(41)).await.expect("changed").version, 2);
    assert_eq!(w.events.of(store)[1]["daily_capacity"], 41);
}

#[tokio::test]
async fn concurrent_changes_publish_versions_in_order_with_the_matching_data() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    let mut tasks = Vec::new();
    for n in 1..=12 {
        let (svc, tenant, admin) = (w.svc.clone(), w.tenant, w.admin);
        tasks.push(tokio::spawn(async move {
            let patch = StorePatch { daily_capacity: Some(100 + n), ..StorePatch::default() };
            svc.update(tenant, admin, store, patch).await.expect("update")
        }));
    }
    for task in tasks {
        task.await.expect("task");
    }
    w.svc.sweep(Duration::ZERO, Some(w.tenant)).await.expect("sweep");
    assert_eq!(w.events.versions(store), (1..=13).collect::<Vec<i64>>());
    let last = w.events.of(store).pop().expect("event");
    let now = w.svc.get(w.tenant, store).await.expect("store");
    assert_eq!(last["daily_capacity"], now.daily_capacity);
    let times: Vec<chrono::DateTime<Utc>> = w.events
        .of(store)
        .iter()
        .map(|d| serde_json::from_value(d["updated_at"].clone()).expect("time"))
        .collect();
    assert!(times.windows(2).all(|p| p[0] <= p[1]), "{times:?}");
}

#[tokio::test]
async fn an_unpublished_change_is_kept_and_sent_later_in_order() {
    let Some(w) = world().await else { return };
    w.events.down.store(true, SeqCst);
    let store = w.store().await;
    w.add_rate(store, 4000, None).await;
    assert_eq!(w.count("store_partner_outbox").await, 2);
    assert!(w.svc.sweep(Duration::ZERO, Some(w.tenant)).await.is_err());

    w.events.down.store(false, SeqCst);
    let replica = service(&w.pool, &w.events, &w.url);
    let (a, b) = tokio::join!(
        w.svc.sweep(Duration::ZERO, Some(w.tenant)),
        replica.sweep(Duration::ZERO, Some(w.tenant)),
    );
    a.expect("sweep");
    b.expect("sweep");
    assert_eq!(w.events.versions(store), [1, 2]);
    assert_eq!(w.count("store_partner_outbox").await, 0);
}

// ── Email ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_contact_email_belongs_to_one_carrier_or_store() {
    let Some(w) = world().await else { return };
    let tenant = TenantId::from_uuid(w.tenant);
    let carriers = w.carriers();

    let taken = mail();
    let haulier = carriers.onboard(&tenant, onboard(&taken)).await.expect("carrier");
    let err = w.svc.create(w.tenant, w.admin, new_store(&taken.to_uppercase())).await.expect_err("taken");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");

    let (store, _) = w.svc.create(w.tenant, w.admin, new_store(&mail())).await.expect("store");
    let err = carriers.onboard(&tenant, onboard(&store.contact_email)).await.expect_err("taken");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");

    let to = |email: String| StorePatch { contact_email: Some(email), ..StorePatch::default() };
    let err = w.svc.update(w.tenant, w.admin, store.carrier_id, to(taken)).await.expect_err("taken");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");

    // Another tenant may use the address.
    let elsewhere = TenantId::from_uuid(Uuid::new_v4());
    carriers.onboard(&elsewhere, onboard(&store.contact_email)).await.expect("other tenant");

    let patch = UpdateCarrierCommand {
        name: None,
        contact_email: Some(store.contact_email.clone()),
        contact_phone: None,
        api_endpoint: None,
        sla: None,
        rate_cards: None,
        compliance_status: None,
    };
    let err = carriers.update(haulier.id.inner(), patch).await.expect_err("taken");
    assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
    // The database itself refuses a write that skipped the lookup.
    let err = sqlx::query("UPDATE carrier.carriers SET contact_email = $2 WHERE id = $1")
        .bind(haulier.id.inner())
        .bind(&store.contact_email)
        .execute(&w.pool)
        .await
        .expect_err("guarded");
    assert!(err.to_string().contains("used by a store"), "{err}");
}

#[tokio::test]
async fn a_store_and_a_carrier_created_together_never_share_an_email() {
    let Some(w) = world().await else { return };
    let tenant = TenantId::from_uuid(w.tenant);
    let carriers = w.carriers();
    for _ in 0..20 {
        let email = mail();
        let (store, haulier) = tokio::join!(
            w.svc.create(w.tenant, w.admin, new_store(&email)),
            carriers.onboard(&tenant, onboard(&email)),
        );
        match (store, haulier) {
            (Ok(_), Err(e)) => assert!(matches!(e, AppError::Conflict(_)), "{e:?}"),
            (Err(e), Ok(_)) => assert!(matches!(e, AppError::Conflict(_)), "{e:?}"),
            (s, c) => panic!("one must win: store {:?}, carrier {:?}", s.map(|_| ()), c.map(|_| ())),
        }
    }
}

// ── Status, members, rates ───────────────────────────────────────────────────

fn refused(result: Result<String, AppError>, with: &str) {
    let err = result.expect_err("refused");
    assert!(matches!(&err, AppError::BusinessRule(m) if m.contains(with)), "{err:?}");
}

#[tokio::test]
async fn activation_needs_a_rate_in_force_and_a_manager() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    refused(w.status(store, "active").await, "rate in force");
    w.add_rate(store, 4000, Some(chrono::Duration::days(1))).await;
    w.link(store, "store_manager").await;
    refused(w.status(store, "active").await, "rate in force");
    w.add_rate(store, 4000, None).await;
    assert_eq!(w.status(store, "active").await.expect("active"), "active");

    let other = w.store().await;
    w.add_rate(other, 4000, None).await;
    w.link(other, "store_clerk").await;
    refused(w.status(other, "active").await, "an active manager");

    // A link identity refuses leaves no record behind.
    w.peers.refuse_link.store(true, SeqCst);
    let err = w.svc.link_member(w.tenant, w.admin, other, Uuid::new_v4(), "store_manager").await;
    assert!(matches!(err, Err(AppError::Conflict(_))), "{err:?}");
    assert_eq!(w.svc.members(w.tenant, other).await.expect("members").len(), 1);
}

#[tokio::test]
async fn activation_reads_the_membership_and_never_links() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    w.add_rate(store, 4000, None).await;
    let manager = w.link(store, "store_manager").await;
    let writes = w.peers.writes().len();

    for (field, bad, good) in [
        ("status", json!("suspended"), json!("active")),
        ("user_active", json!(false), json!(true)),
        ("role", json!("store_clerk"), json!("store_manager")),
        ("carrier_id", json!(Uuid::new_v4()), json!(store)),
    ] {
        w.peers.edit(manager, field, bad);
        refused(w.status(store, "active").await, "an active manager");
        w.peers.edit(manager, field, good);
    }

    // Membership removed: refused, and not given back.
    w.peers.members.lock().expect("lock").clear();
    refused(w.status(store, "active").await, "an active manager");
    assert!(w.peers.members.lock().expect("lock").is_empty());
    assert_eq!(w.peers.writes().len(), writes, "no link call");

    // Identity unreachable is not a yes.
    let svc = Arc::new(StoreService::new(
        w.pool.clone(),
        w.events.clone(),
        Arc::new(IdentityClient::new("http://127.0.0.1:1", "x")),
        Arc::new(DriverOpsClient::new(w.url.clone(), "x")),
    ));
    let err = svc.set_status(w.tenant, w.admin, store, "active", "x").await.expect_err("down");
    assert!(matches!(err, AppError::ServiceUnavailable(_)), "{err:?}");
}

#[tokio::test]
async fn a_rider_is_set_in_driver_ops_before_the_membership_is_made() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    w.link(store, "store_clerk").await;
    w.link(store, "store_manager").await;
    assert_eq!(w.peers.writes(), ["identity", "identity"], "only riders touch driver-ops");

    let rider = Uuid::new_v4();
    for (status, code) in [(404, "not_found"), (409, "other_partner"), (409, "driver_busy")] {
        *w.peers.driver_refusal.lock().expect("lock") = Some((status, code));
        let err = w.svc.link_member(w.tenant, w.admin, store, rider, "store_rider").await.expect_err(code);
        match (status, &err) {
            (404, AppError::NotFound { resource: "Driver", .. }) => {}
            (409, AppError::Conflict(m)) if m.contains(code) => {}
            _ => panic!("{code}: {err:?}"),
        }
        assert_eq!(w.peers.writes().pop(), Some("driver-ops"), "identity is not asked");
    }
    assert_eq!(w.svc.members(w.tenant, store).await.expect("members").len(), 2);

    *w.peers.driver_refusal.lock().expect("lock") = None;
    for _ in 0..2 {
        w.svc.link_member(w.tenant, w.admin, store, rider, "store_rider").await.expect("link");
    }
    assert_eq!(w.peers.writes()[5..], ["driver-ops", "identity", "driver-ops", "identity"]);
    assert_eq!(w.svc.members(w.tenant, store).await.expect("members").len(), 3);
}

#[tokio::test]
async fn removing_a_member_frees_the_rider_then_the_membership_then_the_record() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    let clerk = w.link(store, "store_clerk").await;
    let rider = w.link(store, "store_rider").await;
    let remove = |tenant: Uuid, store: Uuid, user: Uuid| w.svc.remove_member(tenant, w.admin, store, user);
    let before = w.peers.writes().len();

    // Not a member, not this tenant: nothing is asked of anyone.
    let other = w.store().await;
    for (tenant, at, user) in [(w.tenant, store, Uuid::new_v4()), (w.tenant, other, rider), (Uuid::new_v4(), store, rider)] {
        assert!(matches!(remove(tenant, at, user).await, Err(AppError::NotFound { .. })));
    }
    assert_eq!(w.peers.writes().len(), before);

    *w.peers.driver_refusal.lock().expect("lock") = Some((409, "driver_busy"));
    let err = remove(w.tenant, store, rider).await.expect_err("busy");
    assert!(matches!(err, AppError::Conflict(ref m) if m.contains("driver_busy")), "{err:?}");
    assert_eq!(w.peers.writes()[before..], ["driver-ops-remove"], "identity is not asked");

    // Identity is down: the record stays, so asking again finishes the job.
    *w.peers.driver_refusal.lock().expect("lock") = None;
    w.peers.refuse_link.store(true, SeqCst);
    assert!(matches!(remove(w.tenant, store, rider).await, Err(AppError::ServiceUnavailable(_))));
    assert_eq!(w.svc.members(w.tenant, store).await.expect("members").len(), 2);
    w.peers.refuse_link.store(false, SeqCst);
    let at = w.peers.writes().len();
    remove(w.tenant, store, rider).await.expect("remove");
    assert_eq!(w.peers.writes()[at..], ["driver-ops-remove", "identity-remove"]);

    let at = w.peers.writes().len();
    remove(w.tenant, store, clerk).await.expect("remove");
    assert_eq!(w.peers.writes()[at..], ["identity-remove"], "only riders touch driver-ops");
    assert!(w.svc.members(w.tenant, store).await.expect("members").is_empty());
    assert!(matches!(remove(w.tenant, store, clerk).await, Err(AppError::NotFound { .. })), "a repeat");
}

#[tokio::test]
async fn a_removed_or_half_removed_member_can_be_linked_again() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    let clerk = w.link(store, "store_clerk").await;
    let link = || w.svc.link_member(w.tenant, w.admin, store, clerk, "store_clerk");

    w.svc.remove_member(w.tenant, w.admin, store, clerk).await.expect("remove");
    link().await.expect("link again");
    assert_eq!(w.svc.members(w.tenant, store).await.expect("members").len(), 1);

    // Removed in identity, the record here left behind.
    IdentityClient::new(w.url.clone(), "test-internal")
        .remove_member(w.tenant, clerk, store).await.expect("identity only");
    link().await.expect("link over the old record");
    assert_eq!(w.svc.members(w.tenant, store).await.expect("members").len(), 1);
}

#[tokio::test]
async fn status_moves_only_along_the_allowed_paths() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    for to in ["paused", "suspended"] {
        assert!(matches!(w.status(store, to).await, Err(AppError::BusinessRule(_))), "applied to {to}");
    }
    assert!(matches!(w.status(store, "applied").await, Err(AppError::Validation(_))));

    let store = w.active_store().await;
    let version = w.svc.get(w.tenant, store).await.expect("store").version;
    w.status(store, "active").await.expect("repeat");
    assert_eq!(w.svc.get(w.tenant, store).await.expect("store").version, version);

    for to in ["paused", "active", "paused", "suspended", "active", "suspended", "offboarded"] {
        assert_eq!(w.status(store, to).await.expect(to), to);
        assert_eq!(w.events.of(store).pop().expect("event")["status"], to);
    }
    for to in ["active", "paused", "suspended"] {
        assert!(matches!(w.status(store, to).await, Err(AppError::BusinessRule(_))), "offboarded to {to}");
    }
    let err = w.svc.add_rate(w.tenant, w.admin, store, Some("PHP"), rate(1, None)).await;
    assert!(matches!(err, Err(AppError::BusinessRule(_))), "{err:?}");
    let err = w.svc.link_member(w.tenant, w.admin, store, Uuid::new_v4(), "store_clerk").await;
    assert!(matches!(err, Err(AppError::BusinessRule(_))), "{err:?}");
    let err = w.svc.update(w.tenant, w.admin, store, StorePatch::default()).await;
    assert!(matches!(err, Err(AppError::BusinessRule(_))), "{err:?}");
}

#[tokio::test]
async fn rates_cannot_be_changed_or_removed() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    w.add_rate(store, 4000, None).await;
    for sql in [
        "UPDATE carrier.store_partner_rates SET delivery_fee_cents = 1",
        "DELETE FROM carrier.store_partner_rates",
        "TRUNCATE carrier.store_partner_rates",
    ] {
        let err = sqlx::query(sql).execute(&w.pool).await.expect_err(sql);
        assert!(err.to_string().contains("append-only"), "{err}");
    }
}

#[tokio::test]
async fn of_two_rates_from_the_same_moment_the_later_one_wins() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    let from = Utc::now() + chrono::Duration::milliseconds(600);
    for fee in [100, 200] {
        let new = NewRate { delivery_fee_cents: fee, failed_attempt_fee_cents: 0, effective_from: Some(from) };
        w.svc.add_rate(w.tenant, w.admin, store, Some("PHP"), new).await.expect("rate");
    }
    until_due().await;
    let in_force = w.svc.get(w.tenant, store).await.expect("store").rate.expect("rate");
    assert_eq!(in_force.delivery_fee_cents, 200);
    let listed = w.svc.list(w.tenant, None, 10, 0).await.expect("list");
    assert_eq!(listed[0].rate.as_ref().map(|r| r.delivery_fee_cents), Some(200));
    assert_eq!(w.svc.rates(w.tenant, store, 10, 0).await.expect("rates")[0].delivery_fee_cents, 200);
    w.svc.announce_due_rates(Some(w.tenant)).await.expect("due");
    assert_eq!(w.events.of(store).pop().expect("event")["rate"]["delivery_fee_cents"], 200);
}

#[tokio::test]
async fn a_later_rate_is_published_once_when_it_starts_even_after_a_restart() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    w.add_rate(store, 4000, None).await;
    w.add_rate(store, 5000, soon()).await;
    w.svc.sweep(Duration::ZERO, Some(w.tenant)).await.expect("early sweep");
    assert_eq!(w.events.versions(store), [1, 2], "nothing before it starts");

    until_due().await;
    // New instances, as after a restart, two at once.
    let (a, b) = (service(&w.pool, &w.events, &w.url), service(&w.pool, &w.events, &w.url));
    let (x, y) = tokio::join!(a.announce_due_rates(Some(w.tenant)), b.announce_due_rates(Some(w.tenant)));
    assert_eq!(x.expect("a") + y.expect("b"), 1);
    w.svc.sweep(Duration::ZERO, Some(w.tenant)).await.expect("sweep");
    assert_eq!(w.events.versions(store), [1, 2, 3]);
    assert_eq!(w.events.of(store)[2]["rate"]["delivery_fee_cents"], 5000);
}

#[tokio::test]
async fn an_offboarded_store_never_announces_a_later_rate() {
    let Some(w) = world().await else { return };
    let store = w.store().await;
    w.add_rate(store, 5000, soon()).await;
    w.status(store, "offboarded").await.expect("offboard");
    let next: Option<chrono::DateTime<Utc>> =
        sqlx::query_scalar("SELECT next_rate_at FROM carrier.store_partner_profiles WHERE carrier_id = $1")
            .bind(store)
            .fetch_one(&w.pool)
            .await
            .expect("row");
    assert!(next.is_none());
    until_due().await;
    assert_eq!(w.svc.announce_due_rates(Some(w.tenant)).await.expect("sweep"), 0);
    assert_eq!(w.events.versions(store), [1, 2]);
}

#[tokio::test]
async fn one_store_that_fails_does_not_hold_back_the_others() {
    let Some(w) = world().await else { return };
    let (broken, fine) = (w.store().await, w.store().await);
    w.add_rate(broken, 100, soon()).await;
    w.add_rate(fine, 100, soon()).await;
    // Its next version is already taken, so announcing it fails.
    sqlx::query(
        "INSERT INTO carrier.store_partner_outbox (event_id, tenant_id, carrier_id, version, payload)
         VALUES (gen_random_uuid(), $1, $2, 2, '{}')",
    )
    .bind(w.tenant)
    .bind(broken)
    .execute(&w.pool)
    .await
    .expect("seed");
    until_due().await;
    assert!(w.svc.announce_due_rates(Some(w.tenant)).await.is_err());
    assert_eq!(w.events.versions(fine), [1, 2]);
    sqlx::query("DELETE FROM carrier.store_partner_outbox WHERE carrier_id = $1")
        .bind(broken)
        .execute(&w.pool)
        .await
        .expect("cleanup");
}

// ── Stores are not carriers ──────────────────────────────────────────────────

#[tokio::test]
async fn a_store_never_shows_up_in_carrier_work() {
    let Some(w) = world().await else { return };
    let tenant = TenantId::from_uuid(w.tenant);
    let carriers = w.carriers();
    let haulier = carriers.onboard(&tenant, onboard(&mail())).await.expect("carrier");
    let store = w.active_store().await;
    // Even a row someone marked active by hand.
    sqlx::query("UPDATE carrier.carriers SET status = 'active' WHERE id = $1")
        .bind(store)
        .execute(&w.pool)
        .await
        .expect("force");

    let listed = carriers.list(&tenant, 100, 0).await.expect("list");
    assert_eq!(listed.iter().map(|c| c.id.inner()).collect::<Vec<_>>(), [haulier.id.inner()]);
    assert!(carriers.list_active(&tenant).await.expect("active").is_empty());
    assert!(carriers.shop_rates(&tenant, "standard", 1.0).await.expect("shop").is_empty());
    assert!(matches!(carriers.get(store).await, Err(AppError::NotFound { .. })));
    let record = crate::domain::entities::SlaRecord::new(
        w.tenant, store, Uuid::new_v4(), "zone".into(), "standard".into(), Utc::now(),
    );
    let err = carriers.create_sla_record(record, 0, "manual".into()).await.expect_err("no allocation");
    assert!(matches!(err, AppError::NotFound { .. }), "{err:?}");
}

// ── Access, through the served router ────────────────────────────────────────

const SECRET: &str = "store-route-tests";

struct Http {
    app: Router,
    jwt: JwtService,
}

fn http(w: &World) -> Http {
    let mut state = app_state(
        Arc::new(Carriers::default()), Arc::new(Market::default()), AdapterRegistry::new(), SECRET, None,
    );
    state.carrier_svc = w.carriers();
    state.identity = Arc::new(IdentityClient::new(w.url.clone(), "test-internal"));
    Http {
        app: crate::bootstrap::app(state, w.svc.clone()),
        jwt: JwtService::new(SECRET, 300, 600),
    }
}

impl Http {
    fn token(&self, tenant: Uuid, role: &str, pid: Option<Uuid>) -> String {
        let permissions = default_permissions_for_role(role).iter().map(|p| (*p).to_string()).collect();
        let mut claims = Claims::new(
            Uuid::new_v4(), tenant, "t".into(), "enterprise".into(), "u@t.test".into(),
            vec![role.into()], permissions, 300,
        )
        .with_partner(pid);
        claims.currency = Some("PHP".into());
        self.jwt.issue_access_token(claims).expect("token")
    }

    async fn send(&self, token: &str, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
            .expect("request");
        let resp = self.app.clone().oneshot(req).await.expect("response");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
}

/// Every administration route, with a body that would succeed.
fn admin_routes(store: Uuid) -> Vec<(Method, String, Option<Value>)> {
    let at = |tail: &str| format!("/v1/store-partners/{store}{tail}");
    vec![
        (Method::GET, "/v1/store-partners".into(), None),
        (Method::POST, "/v1/store-partners".into(), Some(json!(new_store(&mail())))),
        (Method::GET, at(""), None),
        (Method::PATCH, at(""), Some(json!({ "daily_capacity": 7 }))),
        (Method::POST, at("/status"), Some(json!({ "status": "offboarded", "reason": "x" }))),
        (Method::GET, at("/rates"), None),
        (Method::POST, at("/rates"), Some(json!({ "delivery_fee_cents": 1, "failed_attempt_fee_cents": 0 }))),
        (Method::GET, at("/members"), None),
        (Method::POST, at("/members"), Some(json!({ "user_id": Uuid::new_v4(), "role": "store_clerk" }))),
        (Method::DELETE, at(&format!("/members/{}", Uuid::new_v4())), None),
    ]
}

#[tokio::test]
async fn an_admin_manages_a_store_over_http() {
    let Some(w) = world().await else { return };
    let h = http(&w);
    let admin = h.token(w.tenant, "admin", None);
    let body = json!(new_store(&mail()));
    let (s, created) = h.send(&admin, Method::POST, "/v1/store-partners", Some(body.clone())).await;
    assert_eq!(s, StatusCode::CREATED, "{created}");
    let (s, again) = h.send(&admin, Method::POST, "/v1/store-partners", Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{again}");
    let store: Uuid = serde_json::from_value(created["data"]["carrier_id"].clone()).expect("id");
    let at = |tail: &str| format!("/v1/store-partners/{store}{tail}");

    let (s, b) = h.send(&admin, Method::POST, &at("/rates"),
        Some(json!({ "delivery_fee_cents": 4000, "failed_attempt_fee_cents": 0 }))).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["currency"], "PHP");
    let (s, b) = h.send(&admin, Method::POST, &at("/rates"),
        Some(json!({ "delivery_fee_cents": 1, "failed_attempt_fee_cents": 0, "currency": "USD" }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "no currency from the body: {b}");
    let (s, b) = h.send(&admin, Method::POST, &at("/members"),
        Some(json!({ "user_id": Uuid::new_v4(), "role": "store_manager" }))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, b) = h.send(&admin, Method::POST, &at("/status"),
        Some(json!({ "status": "active", "reason": "ready" }))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (_, b) = h.send(&admin, Method::GET, "/v1/store-partners?status=active", None).await;
    assert_eq!(b["data"][0]["rate"]["delivery_fee_cents"], 4000, "{b}");

    // The carrier routes cannot reach the store behind the profile's back.
    let carrier = format!("/v1/carriers/{store}");
    let writes = w.peers.writes().len();
    for (method, uri, body) in [
        (Method::GET, carrier.clone(), None),
        (Method::PUT, carrier.clone(), Some(json!({ "name": "x" }))),
        (Method::POST, format!("{carrier}/activate"), None),
        (Method::POST, format!("{carrier}/suspend"), Some(json!({ "reason": "x" }))),
        (Method::POST, format!("{carrier}/api-key"), None),
        (Method::POST, format!("{carrier}/members"), Some(json!({ "user_id": Uuid::new_v4() }))),
        (Method::GET, format!("{carrier}/sla-history"), None),
    ] {
        let (s, b) = h.send(&admin, method.clone(), &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}: {b}");
    }
    assert_eq!(w.peers.writes().len(), writes, "no membership call");
    let (_, b) = h.send(&admin, Method::GET, "/v1/carriers", None).await;
    assert_eq!(b["count"], 0, "{b}");
}

#[tokio::test]
async fn only_an_unbound_operator_administers_and_only_the_store_reads_itself() {
    let Some(w) = world().await else { return };
    let h = http(&w);
    let store = w.active_store().await;
    let version = w.svc.get(w.tenant, store).await.expect("store").version;

    for (role, pid) in [
        ("merchant", None), ("customer", None), ("driver", None), ("dispatcher", None), ("readonly", None),
        ("partner", Some(store)), ("store_manager", Some(store)), ("store_clerk", Some(store)),
        // Administration permissions on a partner-bound token.
        ("admin", Some(store)),
    ] {
        let token = h.token(w.tenant, role, pid);
        for (method, uri, body) in admin_routes(store) {
            let (s, b) = h.send(&token, method.clone(), &uri, body).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{role} {method} {uri}: {b}");
        }
    }
    assert_eq!(w.svc.get(w.tenant, store).await.expect("store").version, version);

    let me = "/v1/store-partners/me";
    for role in ["store_manager", "store_clerk"] {
        let (s, b) = h.send(&h.token(w.tenant, role, Some(store)), Method::GET, me, None).await;
        assert_eq!(s, StatusCode::OK, "{role}: {b}");
        assert_eq!(b["data"]["carrier_id"], store.to_string());
        assert_eq!(b["data"]["rate"]["delivery_fee_cents"], 4000);
        let (s, b) = h.send(&h.token(w.tenant, role, None), Method::GET, me, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role} without pid: {b}");
    }
    for (role, pid) in [
        ("merchant", None), ("driver", None), ("driver", Some(store)), ("partner", Some(store)),
        ("dispatcher", None), ("readonly", None),
    ] {
        let (s, b) = h.send(&h.token(w.tenant, role, pid), Method::GET, me, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role}: {b}");
    }

    // Another tenant sees nothing.
    let elsewhere = Uuid::new_v4();
    let token = h.token(elsewhere, "admin", None);
    for (method, uri, body) in admin_routes(store) {
        if uri == "/v1/store-partners" {
            continue;
        }
        let (s, b) = h.send(&token, method.clone(), &uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}: {b}");
    }
    let (_, b) = h.send(&token, Method::GET, "/v1/store-partners", None).await;
    assert_eq!(b["data"], json!([]));
    let (s, _) = h.send(&h.token(elsewhere, "store_manager", Some(store)), Method::GET, me, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = h.send("not-a-token", Method::GET, me, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_directory_is_for_tenant_staff_only() {
    let Some(w) = world().await else { return };
    let h = http(&w);
    let store = w.active_store().await;
    let applied = w.store().await;
    let get = |role: &'static str, pid, query: &'static str| {
        let (h, tenant) = (&h, w.tenant);
        async move {
            let uri = format!("/v1/store-partners/directory{query}");
            h.send(&h.token(tenant, role, pid), Method::GET, &uri, None).await
        }
    };
    for role in ["admin", "tenant_admin", "dispatcher", "finance", "hub_scanner"] {
        let (s, b) = get(role, None, "").await;
        assert_eq!(s, StatusCode::OK, "{role}: {b}");
        assert_eq!(b["data"].as_array().map(Vec::len), Some(2), "{b}");
    }
    for (role, pid) in [
        ("driver", None), ("merchant", None), ("customer", None), ("readonly", None),
        ("driver", Some(store)), ("partner", Some(store)), ("partner", None),
        ("store_manager", Some(store)), ("store_clerk", Some(store)), ("admin", Some(store)),
    ] {
        let (s, b) = get(role, pid, "").await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{role}: {b}");
    }
    let (_, b) = get("admin", None, "?status=applied").await;
    assert_eq!(b["data"], json!([{ "carrier_id": applied, "name": "Corner Store", "status": "applied" }]));
    let (_, b) = get("admin", None, "?q=CORNER&status=active").await;
    assert_eq!(b["data"][0]["carrier_id"], store.to_string());
    let (_, b) = get("admin", None, "?q=%25").await;
    assert_eq!(b["data"], json!([]), "q is text, not a pattern");
    let (s, b) = h
        .send(&h.token(Uuid::new_v4(), "admin", None), Method::GET, "/v1/store-partners/directory", None)
        .await;
    assert_eq!((s, b["data"].clone()), (StatusCode::OK, json!([])));
}
