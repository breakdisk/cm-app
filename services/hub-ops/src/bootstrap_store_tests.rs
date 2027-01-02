//! Store parcel custody through the live router, against real Postgres and a
//! fake dispatch. Skipped when DATABASE_URL is unset; fatal if CI is set.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use axum::{
    extract::Path,
    body::Body,
    http::{header, HeaderMap, Request, StatusCode},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool};
use tower::ServiceExt;

use logisticos_auth::claims::Claims;
use logisticos_events::payloads::{PartnerJobChanged, PartnerStoreUpdated};

use super::*;
use crate::partner_check::{Answer, PartnerCheck};
use crate::application::services::TransferEvents;
use logisticos_events::topics;
use crate::store_parcels::{ParcelEvents, ReservationClient, StoreParcels};

const SECRET: &str = "store-test-secret";
const INTERNAL: &str = "store-test-internal";

// ── scratch database ─────────────────────────────────────────────────────────

static MIGRATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) struct Scratch {
    admin: PgPool,
    name: String,
    pub(super) pool: PgPool,
}

impl Scratch {
    async fn create() -> Option<Self> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
            eprintln!("skipping: DATABASE_URL not set");
            return None;
        };
        let base: PgConnectOptions = url.parse().expect("DATABASE_URL parses");
        let admin = PgPoolOptions::new().max_connections(1).connect_with(base.clone()).await.expect("admin");
        let name = format!("hub_store_{}", Uuid::new_v4().simple());
        let _guard = MIGRATE_LOCK.lock().await;
        sqlx::query(&format!("CREATE DATABASE {name}")).execute(&admin).await.expect("create db");
        let opts = base.database(&name).disable_statement_logging();
        let pool = PgPoolOptions::new().max_connections(8).connect_with(opts).await.expect("pool");
        sqlx::query("CREATE SCHEMA IF NOT EXISTS hub_ops").execute(&pool).await.expect("schema");
        sqlx::migrate!("./migrations").run(&pool).await.expect("migrate");
        Some(Self { admin, name, pool })
    }

    pub(super) async fn drop_db(self) {
        self.pool.close().await;
        let _ = sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name)).execute(&self.admin).await;
    }
}

// ── fake dispatch and broker ─────────────────────────────────────────────────

#[derive(Default)]
struct Dispatch {
    /// shipment -> open job, so a repeat gets the same one.
    jobs: Mutex<std::collections::HashMap<String, Uuid>>,
    refuse: Mutex<Option<&'static str>>,
    status: Mutex<Option<&'static str>>,
    calls: Mutex<Vec<Value>>,
    /// (job id, tenant id) of each release asked for.
    released: Mutex<Vec<(Uuid, Value)>>,
    release_fails: AtomicBool,
}

async fn fake_dispatch(state: Arc<Dispatch>) -> String {
    let releasing = state.clone();
    let release = post(move |Path(job): Path<Uuid>, headers: HeaderMap, Json(body): Json<Value>| {
        let d = releasing.clone();
        async move {
            if headers.get("x-internal-secret").and_then(|v| v.to_str().ok()) != Some(INTERNAL) {
                return StatusCode::UNAUTHORIZED;
            }
            d.released.lock().unwrap().push((job, body["tenant_id"].clone()));
            if d.release_fails.load(Ordering::SeqCst) {
                return StatusCode::INTERNAL_SERVER_ERROR;
            }
            // The shipment is free: the next reservation is a new job.
            d.jobs.lock().unwrap().retain(|_, j| *j != job);
            StatusCode::OK
        }
    });
    let app = Router::new().route("/v1/internal/partner-jobs/:job_id/release", release).route(
        "/v1/internal/partner-jobs/reserve",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let d = state.clone();
            async move {
                if headers.get("x-internal-secret").and_then(|v| v.to_str().ok()) != Some(INTERNAL) {
                    return (StatusCode::UNAUTHORIZED, Json(json!({})));
                }
                d.calls.lock().unwrap().push(body.clone());
                if let Some(code) = *d.refuse.lock().unwrap() {
                    return (StatusCode::CONFLICT, Json(json!({"error": {"code": code}})));
                }
                let key = body["shipment_id"].as_str().unwrap_or_default().to_owned();
                let job = *d.jobs.lock().unwrap().entry(key).or_insert_with(Uuid::new_v4);
                let status = d.status.lock().unwrap().unwrap_or("reserved");
                (StatusCode::OK, Json(json!({"job_id": job, "status": status, "max_attempts": 3})))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

#[derive(Default)]
struct Broker {
    down: AtomicBool,
    /// Keys the broker will never accept.
    poison: Mutex<std::collections::HashSet<String>>,
    scans: Mutex<Vec<(String, Value)>>,
    sent: Mutex<Vec<(String, Value)>>,
}

#[async_trait::async_trait]
impl ParcelEvents for Broker {
    async fn publish_inbound_scan(&self, key: &str, body: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.down.load(Ordering::SeqCst), "broker down");
        self.scans.lock().unwrap().push((key.to_owned(), serde_json::from_str(body)?));
        Ok(())
    }

    async fn publish(&self, key: &str, body: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.down.load(Ordering::SeqCst), "broker down");
        anyhow::ensure!(!self.poison.lock().unwrap().contains(key), "refused");
        self.sent.lock().unwrap().push((key.to_owned(), serde_json::from_str(body)?));
        Ok(())
    }
}

/// Stands in for Kafka on the hub-transfer routes.
pub(super) struct Feed {
    pool: sqlx::PgPool,
    refuse_carrier: AtomicBool,
    /// Topic, and for a carrier booking whether its mark was already committed.
    pub(super) sent: Mutex<Vec<(String, bool)>>,
    /// Topic and event body of the same publishes.
    bodies: Mutex<Vec<(String, Value)>>,
}

#[async_trait::async_trait]
impl TransferEvents for Feed {
    async fn publish_raw(&self, topic: &str, _key: &str, body: &str) -> anyhow::Result<()> {
        let mut marked = false;
        if topic == topics::HUB_CARRIER_BOOKING_REQUESTED {
            anyhow::ensure!(!self.refuse_carrier.load(Ordering::SeqCst), "broker down");
            let event: Value = serde_json::from_str(body)?;
            let shipment: Uuid = serde_json::from_value(event["data"]["shipment_id"].clone())?;
            marked = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM hub_ops.carrier_routed_shipments WHERE shipment_id = $1)")
                .bind(shipment).fetch_one(&self.pool).await?;
        }
        self.sent.lock().unwrap().push((topic.to_owned(), marked));
        self.bodies.lock().unwrap().push((topic.to_owned(), serde_json::from_str(body)?));
        Ok(())
    }
}

/// Stands in for carrier's last-mile answer. Open until a test says otherwise.
#[derive(Default)]
pub(super) struct Partners {
    closed: Mutex<Option<&'static str>>,
    down: AtomicBool,
    /// (tenant, partner) of each question.
    asked: Mutex<Vec<(Uuid, Uuid)>>,
    /// Holds each question until the other one has arrived.
    together: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    /// Ask this real client instead of the script.
    via: Mutex<Option<Arc<CarrierPartnerCheck>>>,
}

#[async_trait::async_trait]
impl PartnerCheck for Partners {
    async fn last_mile(&self, tenant: Uuid, carrier: Uuid) -> anyhow::Result<Answer> {
        self.asked.lock().unwrap().push((tenant, carrier));
        let via = self.via.lock().unwrap().clone();
        if let Some(client) = via {
            return client.last_mile(tenant, carrier).await;
        }
        let together = self.together.lock().unwrap().clone();
        if let Some(barrier) = together {
            barrier.wait().await;
        }
        anyhow::ensure!(!self.down.load(Ordering::SeqCst), "carrier down");
        Ok(match *self.closed.lock().unwrap() {
            Some(reason) => Answer::Closed { partner: "Sample Partner".into(), reason: reason.into() },
            None => Answer::Open,
        })
    }
}

// ── world ────────────────────────────────────────────────────────────────────

pub(super) struct World {
    pub(super) db: Scratch,
    router: Router,
    stores: Arc<StoreParcels>,
    dispatch: Arc<Dispatch>,
    broker: Arc<Broker>,
    pub(super) feed: Arc<Feed>,
    jwt: Arc<JwtService>,
    pub(super) tenant: Uuid,
    pub(super) hub: Uuid,
    store: Uuid,
    partners: Arc<Partners>,
}

async fn world_with(dispatch_url: Option<&str>) -> Option<World> {
    build_world(dispatch_url, Gates::default(), false).await
}

pub(super) async fn world_with_gates(gates: Gates) -> Option<World> {
    build_world(None, gates, false).await
}

/// A world where a closed partner is refused, not only logged.
async fn enforcing_world() -> Option<World> {
    build_world(None, Gates::default(), true).await
}

async fn build_world(dispatch_url: Option<&str>, gates: Gates, enforce: bool) -> Option<World> {
    let db = Scratch::create().await?;
    let pool = db.pool.clone();
    let dispatch = Arc::new(Dispatch::default());
    let url = match dispatch_url {
        Some(u) => u.to_owned(),
        None => fake_dispatch(dispatch.clone()).await,
    };
    let broker = Arc::new(Broker::default());
    let stores = Arc::new(StoreParcels::new(
        pool.clone(),
        ReservationClient::new(url, INTERNAL.to_owned()).expect("client"),
        broker.clone(),
    ));

    let feed = Arc::new(Feed { pool: pool.clone(), refuse_carrier: AtomicBool::new(false), sent: Mutex::default(), bodies: Mutex::default() });
    let partners = Arc::new(Partners::default());
    let hub_repo: Arc<dyn HubRepository> = Arc::new(PgHubRepository { pool: pool.clone() });
    let induction_repo = Arc::new(PgInductionRepository { pool: pool.clone() });
    let kafka = Arc::new(KafkaProducer::new("127.0.0.1:1").expect("producer"));
    let pallet_repo: Arc<dyn crate::application::services::pallet_service::PalletRepository> =
        Arc::new(PgPalletRepository::new(pool.clone()));
    let ctr = Arc::new(PgPalletContainerRepository::new(pool.clone()));
    let bc = HubBroadcaster::new();
    let state = AppState {
        svc: Arc::new(HubService::new(hub_repo.clone(), induction_repo)),
        containers: Arc::new(PgContainerRepository { pool: pool.clone() }),
        consolidation_svc: Arc::new(ConsolidationService::new(
            Arc::new(PgTruckSpecRepository { pool: pool.clone() }),
            Arc::new(PgConsolidationPlanRepository { pool: pool.clone() }),
            bc.clone(),
        )),
        pallet_svc: Arc::new(PalletService::new(pallet_repo.clone(), ctr.clone(), kafka.clone())),
        hub_transfer_svc: Arc::new(HubTransferService::new(
            hub_repo, pallet_repo, ctr,
            Arc::new(PgHubScanRepository::new(pool.clone())),
            Arc::new(PgHubLocationRepository::new(pool.clone())),
            Arc::new(PgHubInventoryRepository::new(pool.clone())),
            Arc::new(PgHubTransferManifestRepository::new(pool.clone())),
            Arc::new(PgHubRoutingConfigRepository::new(pool.clone())),
            feed.clone(),
            stores.clone(),
            partners.clone(),
            enforce,
        )),
        hub_broadcaster: bc,
        gates: gates.clone(),
        dock: Dock {
            loading: Arc::new(ContainerLoading::new(pool.clone(), gates)),
            screens: HubBroadcaster::new(),
            events: feed.clone(),
        },
        store_parcels: stores.clone(),
        pool: pool.clone(),
    };
    let jwt = Arc::new(JwtService::new(SECRET, 3600, 86400));
    let (tenant, hub) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO hub_ops.hubs (id, tenant_id, name) VALUES ($1, $2, 'H')")
        .bind(hub).bind(tenant).execute(&pool).await.expect("hub");
    Some(World {
        router: build_router(state, jwt.clone()),
        db, stores, dispatch, broker, feed, jwt, tenant, hub,
        store: Uuid::new_v4(),
        partners,
    })
}

async fn world() -> Option<World> {
    world_with(None).await
}

#[derive(Clone, Copy)]
pub(super) enum Who {
    Hub,
    /// Hub permissions on a login that belongs to a partner.
    Partner(Uuid),
    /// A courier's login.
    Driver,
    Clerk(Uuid),
    Manager(Uuid),
}

impl World {
    fn token(&self, tenant: Uuid, who: Who) -> String {
        let (role, pid) = match who {
            Who::Hub => ("admin", None),
            Who::Partner(p) => ("admin", Some(p)),
            Who::Driver => ("driver", None),
            Who::Clerk(p) => ("store_clerk", Some(p)),
            Who::Manager(p) => ("store_manager", Some(p)),
        };
        let perms = logisticos_auth::rbac::default_permissions_for_role(role);
        let claims = Claims::new(
            Uuid::new_v4(), tenant, "t".into(), "enterprise".into(), "u@test.local".into(),
            vec![role.into()], perms.iter().map(|p| (*p).to_owned()).collect(), 3600,
        )
        .with_partner(pid);
        self.jwt.issue_access_token(claims).expect("token")
    }

    pub(super) async fn send(&self, tenant: Uuid, who: Who, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token(tenant, who)))
            .header(header::CONTENT_TYPE, "application/json");
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let res = self.router.clone().oneshot(req.body(body).expect("request")).await.expect("response");
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub(super) async fn post(&self, who: Who, uri: &str, body: Value) -> (StatusCode, Value) {
        self.send(self.tenant, who, "POST", uri, Some(body)).await
    }

    pub(super) async fn induct(&self, awb: &str) -> Uuid {
        let shipment = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO hub_ops.parcel_inductions (id, hub_id, tenant_id, shipment_id, tracking_number)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Uuid::new_v4()).bind(self.hub).bind(self.tenant).bind(shipment).bind(awb)
        .execute(&self.db.pool).await.expect("induct");
        shipment
    }

    pub(super) async fn assign(&self, awb: &str, client_ref: &str) -> (StatusCode, Value) {
        self.post(Who::Hub, "/v1/store-parcels",
            json!({"hub_id": self.hub, "carrier_id": self.store, "awb": awb, "client_ref": client_ref})).await
    }

    async fn scan(&self, who: Who, step: &str, awb: &str, client_ref: &str) -> (StatusCode, Value) {
        self.post(who, &format!("/v1/store-parcels/{step}"), scan_body(awb, client_ref)).await
    }

    async fn release(&self, awb: &str, rider: Uuid, client_ref: &str) -> (StatusCode, Value) {
        let mut b = scan_body(awb, client_ref);
        b["rider_user_id"] = json!(rider);
        self.post(Who::Clerk(self.store), "/v1/store-parcels/release", b).await
    }

    pub(super) async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(&self.db.pool).await.expect("count")
    }

    async fn job_id(&self, awb: &str) -> Uuid {
        sqlx::query_scalar("SELECT job_id FROM hub_ops.store_parcels WHERE awb = $1 ORDER BY created_at DESC LIMIT 1")
            .bind(awb).fetch_one(&self.db.pool).await.expect("job")
    }

    async fn status_of(&self, awb: &str) -> String {
        sqlx::query_scalar("SELECT status FROM hub_ops.store_parcels WHERE awb = $1 ORDER BY created_at DESC LIMIT 1")
            .bind(awb).fetch_one(&self.db.pool).await.expect("status")
    }

    async fn job_event(&self, awb: &str, status: &str, version: i64, rider: Option<Uuid>) {
        let event = self.job_changed(self.job_id(awb).await, awb, status, version, rider);
        self.stores.apply_job_changed(&event).await.expect("job event");
    }

    fn job_changed(&self, job_id: Uuid, awb: &str, status: &str, version: i64, rider: Option<Uuid>) -> PartnerJobChanged {
        PartnerJobChanged {
            job_id,
            tenant_id: self.tenant,
            shipment_id: Uuid::new_v4(),
            awb: awb.into(),
            carrier_id: self.store,
            status: status.into(),
            attempt_no: 1,
            rider_user_id: rider,
            rate_id: Uuid::new_v4(),
            delivery_fee_cents: 1,
            failed_attempt_fee_cents: 0,
            currency: "PHP".into(),
            evidence_ok: false,
            reason: None,
            version,
            occurred_at: chrono::Utc::now(),
        }
    }

    async fn induction_of(&self, shipment: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT id FROM hub_ops.parcel_inductions WHERE shipment_id = $1")
            .bind(shipment).fetch_one(&self.db.pool).await.expect("induction")
    }

    /// Hold the induction's row lock so requests queue up on it in a known order.
    async fn lock_induction(&self, id: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.db.pool.begin().await.expect("tx");
        sqlx::query("SELECT id FROM hub_ops.parcel_inductions WHERE id = $1 FOR UPDATE")
            .bind(id).execute(&mut *tx).await.expect("lock");
        tx
    }

    /// Wait until `n` backends of this database are waiting on a lock.
    async fn blocked(&self, n: i64) {
        for _ in 0..200 {
            let waiting = self.count(
                "SELECT count(*) FROM pg_stat_activity
                  WHERE datname = current_database() AND wait_event_type = 'Lock'").await;
            if waiting >= n {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("never saw {n} waiters");
    }

    /// Assigned, dispatched and received by the store.
    async fn received(&self, awb: &str) {
        self.induct(awb).await;
        assert_eq!(self.assign(awb, "a").await.0, StatusCode::CREATED);
        assert_eq!(self.scan(Who::Hub, "dispatch", awb, "d").await.0, StatusCode::OK);
        assert_eq!(self.scan(Who::Clerk(self.store), "receive", awb, "r").await.0, StatusCode::OK);
    }
}

fn scan_body(awb: &str, client_ref: &str) -> Value {
    json!({"awb": awb, "client_ref": client_ref, "device_timestamp": "2026-12-22T01:02:03Z"})
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("")
}

// ── the flow ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_parcel_goes_from_hub_to_rider_and_is_closed_by_delivery() {
    let Some(w) = world().await else { return };
    let shipment = w.induct("AWB1").await;

    let (st, body) = w.assign("AWB1", "a1").await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    assert_eq!(body["status"], "assigned");
    assert_eq!(body["version"], 1);
    assert_eq!(body["shipment_id"], json!(shipment));
    let call = w.dispatch.calls.lock().unwrap()[0].clone();
    assert_eq!(call, json!({"tenant_id": w.tenant, "shipment_id": shipment, "awb": "AWB1",
                            "carrier_id": w.store, "hub_id": w.hub}));

    let (st, body) = w.scan(Who::Hub, "dispatch", "AWB1", "d1").await;
    assert_eq!((st, body["status"].as_str()), (StatusCode::OK, Some("in_transit")), "{body}");
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.parcel_inductions WHERE status = 'dispatched'").await, 1);

    let (st, body) = w.scan(Who::Clerk(w.store), "receive", "AWB1", "r1").await;
    assert_eq!((st, body["status"].as_str()), (StatusCode::OK, Some("received")), "{body}");

    let rider = Uuid::new_v4();
    w.job_event("AWB1", "assigned", 2, Some(rider)).await;
    let (st, body) = w.release("AWB1", rider, "x1").await;
    assert_eq!((st, body["status"].as_str()), (StatusCode::OK, Some("with_rider")), "{body}");

    w.job_event("AWB1", "delivered", 4, Some(rider)).await;
    assert_eq!(w.status_of("AWB1").await, "delivered");

    let sent = w.broker.sent.lock().unwrap().clone();
    let states: Vec<_> = sent.iter().map(|(_, e)| e["data"]["status"].as_str().unwrap_or("").to_owned()).collect();
    assert_eq!(states, ["assigned", "in_transit", "received", "with_rider", "delivered"]);
    let versions: Vec<_> = sent.iter().map(|(_, e)| e["data"]["version"].as_i64().unwrap_or(0)).collect();
    assert_eq!(versions, [1, 2, 3, 4, 5]);
    assert!(sent.iter().all(|(k, _)| *k == shipment.to_string()), "keyed by shipment");
    assert_eq!(sent[1].1["data"]["device_timestamp"], "2026-12-22T01:02:03Z");
    assert!(sent[4].1["data"]["device_timestamp"].is_null());
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_store_scans_back_a_parcel_whose_rider_filed_no_report() {
    let Some(w) = world().await else { return };
    let rider = Uuid::new_v4();
    w.received("AWB1").await;
    w.job_event("AWB1", "assigned", 2, Some(rider)).await;
    assert_eq!(w.release("AWB1", rider, "o").await.0, StatusCode::OK);
    w.job_event("AWB1", "out_for_delivery", 3, Some(rider)).await;

    let (st, _) = w.scan(Who::Clerk(Uuid::new_v4()), "receive", "AWB1", "x").await;
    assert_eq!(st, StatusCode::NOT_FOUND, "another store");
    let (st, body) = w.scan(Who::Clerk(w.store), "receive", "AWB1", "back").await;
    assert_eq!((st, body["status"].as_str()), (StatusCode::OK, Some("received")), "{body}");
    let (st, body) = w.scan(Who::Clerk(w.store), "receive", "AWB1", "back").await;
    assert_eq!((st, body["status"].as_str()), (StatusCode::OK, Some("received")), "a repeat");

    // Dispatch puts the job back; a late report does not move the parcel.
    w.job_event("AWB1", "at_store", 4, None).await;
    w.job_event("AWB1", "failed", 5, Some(rider)).await;
    assert_eq!(w.status_of("AWB1").await, "received");
}

#[tokio::test]
async fn a_failed_parcel_is_scanned_back_in_and_a_last_failure_goes_back_to_the_hub() {
    let Some(w) = world().await else { return };
    w.received("AWB1").await;
    let rider = Uuid::new_v4();
    w.job_event("AWB1", "assigned", 2, Some(rider)).await;
    w.release("AWB1", rider, "x1").await;

    let (st, body) = w.scan(Who::Hub, "return", "AWB1", "early").await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "parcel_with_rider"));

    w.job_event("AWB1", "failed", 4, Some(rider)).await;
    assert_eq!(w.status_of("AWB1").await, "failed");
    // The same ref works now: a refused scan records nothing.
    assert_eq!(w.scan(Who::Clerk(w.store), "receive", "AWB1", "early").await.0, StatusCode::OK);

    let (st, body) = w.release("AWB1", rider, "x2").await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "not_assigned_to_rider"), "failed job is not assigned");

    w.job_event("AWB1", "at_store", 5, None).await;
    w.job_event("AWB1", "assigned", 6, Some(rider)).await;
    w.release("AWB1", rider, "x3").await;
    // Late copy of the first failure.
    w.job_event("AWB1", "failed", 4, Some(rider)).await;
    assert_eq!(w.status_of("AWB1").await, "with_rider");

    w.job_event("AWB1", "return_pending", 8, None).await;
    assert_eq!(w.status_of("AWB1").await, "return_pending");
    w.job_event("AWB1", "some_new_state", 9, None).await;
    assert_eq!(w.status_of("AWB1").await, "return_pending");

    let (st, body) = w.scan(Who::Hub, "return", "AWB1", "ret").await;
    assert_eq!((st, body["status"].as_str()), (StatusCode::OK, Some("returned")), "{body}");
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.parcel_inductions WHERE status = 'inducted'").await, 1);
    // Closed, so the shipment can be given out again.
    w.dispatch.jobs.lock().unwrap().clear();
    assert_eq!(w.assign("AWB1", "a2").await.0, StatusCode::CREATED);
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_cancelled_job_the_hub_still_holds_closes_the_parcel() {
    let Some(w) = world().await else { return };
    w.induct("AWB1").await;
    w.assign("AWB1", "a1").await;
    w.job_event("AWB1", "cancelled", 2, None).await;
    assert_eq!(w.status_of("AWB1").await, "returned");

    w.received("AWB2").await;
    w.job_event("AWB2", "cancelled", 2, None).await;
    assert_eq!(w.status_of("AWB2").await, "return_pending", "a store still holds it");
    w.db.drop_db().await;
}

// ── replays ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_repeated_client_ref_returns_the_original_result_even_after_the_parcel_moved() {
    let Some(w) = world().await else { return };
    w.induct("AWB1").await;
    let first_assign = w.assign("AWB1", "a1").await;
    let first = w.scan(Who::Hub, "dispatch", "AWB1", "d1").await;
    w.scan(Who::Clerk(w.store), "receive", "AWB1", "r1").await;
    let rider = Uuid::new_v4();
    w.job_event("AWB1", "assigned", 2, Some(rider)).await;
    let released = w.release("AWB1", rider, "x1").await;
    w.job_event("AWB1", "delivered", 3, None).await;
    let events = w.count("SELECT count(*) FROM hub_ops.store_custody_events").await;

    assert_eq!(w.assign("AWB1", "a1").await, first_assign);
    assert_eq!(w.scan(Who::Hub, "dispatch", "AWB1", "d1").await, first);
    assert_eq!(w.release("AWB1", rider, "x1").await, released);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_custody_events").await, events);
    assert_eq!(w.dispatch.calls.lock().unwrap().len(), 1, "a replay does not reserve");

    let (st, body) = w.release("AWB1", Uuid::new_v4(), "x1").await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "client_ref_reused"));
    let (st, body) = w.scan(Who::Clerk(w.store), "receive", "AWB1", "x1").await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "client_ref_reused"));
    w.db.drop_db().await;
}

#[tokio::test]
async fn two_copies_at_once_make_one_change() {
    let Some(w) = world().await else { return };
    for i in 0..5 {
        let awb = format!("AWB{i}");
        w.induct(&awb).await;
        let (a, b) = tokio::join!(w.assign(&awb, "a"), w.assign(&awb, "a"));
        assert_eq!(a.0, StatusCode::CREATED, "{a:?}");
        assert_eq!(a, b);
        let (a, b) = tokio::join!(w.scan(Who::Hub, "dispatch", &awb, "d"), w.scan(Who::Hub, "dispatch", &awb, "d"));
        assert_eq!(a.0, StatusCode::OK, "{a:?}");
        assert_eq!(a, b);
        // Different refs at once: one wins, the other is told the state.
        let clerk = Who::Clerk(w.store);
        let (a, b) = tokio::join!(w.scan(clerk, "receive", &awb, "r1"), w.scan(clerk, "receive", &awb, "r2"));
        let mut got = [a.0, b.0];
        got.sort();
        assert_eq!(got, [StatusCode::OK, StatusCode::CONFLICT], "{a:?} {b:?}");
    }
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_custody_events").await, 15);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcels").await, 5);
    w.db.drop_db().await;
}

// ── reservation ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_refused_reservation_passes_its_code_through_and_writes_nothing() {
    let Some(w) = world().await else { return };
    w.induct("AWB1").await;
    *w.dispatch.refuse.lock().unwrap() = Some("store_at_capacity");
    let (st, body) = w.assign("AWB1", "a1").await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "store_at_capacity"));
    *w.dispatch.refuse.lock().unwrap() = None;
    *w.dispatch.status.lock().unwrap() = Some("return_pending");
    let (st, body) = w.assign("AWB1", "a2").await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "shipment_busy"), "dispatch is ahead of us");
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcels").await, 0);

    let (st, _) = w.assign("NOPE", "a3").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    w.db.drop_db().await;
}

#[tokio::test]
async fn dispatch_unreachable_or_silent_means_hold_the_parcel() {
    // Accepts connections and never answers.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let silent_url = format!("http://{}", silent.local_addr().expect("addr"));
    for url in ["http://127.0.0.1:1", silent_url.as_str()] {
        let Some(w) = world_with(Some(url)).await else { return };
        w.induct("AWB1").await;
        let started = std::time::Instant::now();
        let (st, body) = w.assign("AWB1", "a1").await;
        assert_eq!((st, code(&body)), (StatusCode::SERVICE_UNAVAILABLE, "hold_parcel"));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcels").await, 0);
        w.db.drop_db().await;
    }
}

#[tokio::test]
async fn a_repeat_recovers_when_dispatch_reserved_but_our_write_failed() {
    let Some(w) = world().await else { return };
    w.induct("AWB1").await;
    sqlx::raw_sql(
        "CREATE FUNCTION hub_ops.boom() RETURNS TRIGGER LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'boom'; END $$;
         CREATE TRIGGER boom BEFORE INSERT ON hub_ops.store_custody_events FOR EACH ROW EXECUTE FUNCTION hub_ops.boom();",
    )
    .execute(&w.db.pool).await.expect("trigger");
    assert_eq!(w.assign("AWB1", "a1").await.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcels").await, 0);
    sqlx::raw_sql("DROP TRIGGER boom ON hub_ops.store_custody_events").execute(&w.db.pool).await.expect("drop");

    let (st, body) = w.assign("AWB1", "a1").await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    assert_eq!(body["job_id"], json!(w.dispatch.jobs.lock().unwrap().values().next()));
    w.db.drop_db().await;
}

// ── who may do what ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_store_reaches_only_its_own_parcels_and_no_hub_route() {
    let Some(w) = world().await else { return };
    w.induct("AWB1").await;
    w.assign("AWB1", "a1").await;
    w.scan(Who::Hub, "dispatch", "AWB1", "d1").await;
    let other = Uuid::new_v4();

    let unknown = w.scan(Who::Clerk(other), "receive", "NOPE", "r").await;
    let foreign = w.scan(Who::Clerk(other), "receive", "AWB1", "r").await;
    assert_eq!(foreign.0, StatusCode::NOT_FOUND);
    assert_eq!(code(&foreign.1), code(&unknown.1));
    // Nor can it replay the owner's ref.
    w.scan(Who::Clerk(w.store), "receive", "AWB1", "mine").await;
    assert_eq!(w.scan(Who::Clerk(other), "receive", "AWB1", "mine").await.0, StatusCode::NOT_FOUND);
    // Another tenant, same store id.
    let (st, _) = w.send(Uuid::new_v4(), Who::Clerk(w.store), "POST", "/v1/store-parcels/receive",
        Some(scan_body("AWB1", "mine"))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    for step in ["dispatch", "return"] {
        assert_eq!(w.scan(Who::Clerk(w.store), step, "AWB1", "s").await.0, StatusCode::FORBIDDEN, "{step}");
    }
    let (st, _) = w.post(Who::Clerk(w.store), "/v1/store-parcels",
        json!({"hub_id": w.hub, "carrier_id": w.store, "awb": "AWB1", "client_ref": "z"})).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(w.send(w.tenant, Who::Clerk(w.store), "GET", "/v1/hubs", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(w.scan(Who::Hub, "receive", "AWB1", "h").await.0, StatusCode::FORBIDDEN);
    // A manager receives but does not release.
    let mut b = scan_body("AWB1", "m");
    b["rider_user_id"] = json!(Uuid::new_v4());
    assert_eq!(w.post(Who::Manager(w.store), "/v1/store-parcels/release", b).await.0, StatusCode::FORBIDDEN);

    let (st, _) = w.send(Uuid::new_v4(), Who::Hub, "POST", "/v1/store-parcels/return", Some(scan_body("AWB1", "t"))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "another tenant's hub");
    w.db.drop_db().await;
}

#[tokio::test]
async fn reports_open_a_case_from_a_held_state() {
    let Some(w) = world().await else { return };
    w.induct("AWB1").await;
    let id = w.assign("AWB1", "a1").await.1["id"].as_str().unwrap_or("").to_owned();
    let uri = format!("/v1/store-parcels/{id}/report");
    let body = |kind: &str, r: &str| json!({"kind": kind, "client_ref": r, "device_timestamp": "2026-12-22T01:02:03Z"});

    let (st, b) = w.post(Who::Clerk(w.store), &uri, body("missing", "s0")).await;
    assert_eq!((st, code(&b)), (StatusCode::CONFLICT, "parcel_assigned"), "the store never had it");
    w.scan(Who::Hub, "dispatch", "AWB1", "d1").await;
    assert_eq!(w.post(Who::Clerk(Uuid::new_v4()), &uri, body("missing", "s1")).await.0, StatusCode::NOT_FOUND);
    let first = w.post(Who::Clerk(w.store), &uri, body("damaged", "s2")).await;
    assert_eq!((first.0, first.1["status"].as_str()), (StatusCode::OK, Some("damaged")), "{first:?}");
    assert_eq!(w.post(Who::Clerk(w.store), &uri, body("damaged", "s2")).await, first);
    let (st, b) = w.post(Who::Hub, &uri, body("missing", "h1")).await;
    assert_eq!((st, code(&b)), (StatusCode::CONFLICT, "parcel_damaged"));
    assert_eq!(w.post(Who::Hub, &uri, body("lost", "h2")).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    w.db.drop_db().await;
}

// ── listing ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_store_lists_its_own_parcels_and_sees_nothing_about_the_sender_or_recipient() {
    let Some(w) = world().await else { return };
    for awb in ["AWB1", "AWB2", "AWB3"] {
        w.induct(awb).await;
        w.assign(awb, "a").await;
    }
    w.stores.apply_store_updated(&store_updated(&w, "Corner Shop", "active", 2)).await.expect("upsert");
    w.stores.apply_store_updated(&store_updated(&w, "Old Name", "paused", 1)).await.expect("older");
    w.stores.apply_store_updated(&store_updated(&w, "Odd", "brand_new_state", 3)).await.expect("unknown");

    let (st, body) = w.send(w.tenant, Who::Clerk(w.store), "GET", "/v1/store-parcels?per_page=2", None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!((body["total"].as_u64(), body["total_pages"].as_u64()), (Some(3), Some(2)));
    let row = body["data"][0].as_object().expect("row");
    let mut keys: Vec<_> = row.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["assigned_at", "awb", "id", "rider_user_id", "status", "updated_at"]);

    let (_, body) = w.send(w.tenant, Who::Hub, "GET", "/v1/store-parcels?per_page=1000", None).await;
    assert_eq!(body["per_page"], 100);
    assert_eq!(body["data"][0]["store_name"], "Corner Shop");
    assert_eq!(body["data"][0]["carrier_id"], json!(w.store));

    assert_eq!(w.scan(Who::Hub, "dispatch", "AWB2", "d").await.0, StatusCode::OK);
    for (wanted, total) in [("in_transit", 1), ("assigned,in_transit", 3), ("received,failed", 0)] {
        let uri = format!("/v1/store-parcels?status={wanted}");
        let (_, body) = w.send(w.tenant, Who::Clerk(w.store), "GET", &uri, None).await;
        assert_eq!(body["total"], total, "{wanted}");
        assert_eq!(body["data"].as_array().map(Vec::len), Some(total), "{wanted}");
    }
    for bad in ["lost", "assigned,", ""] {
        let uri = format!("/v1/store-parcels?status={bad}");
        let (st, _) = w.send(w.tenant, Who::Clerk(w.store), "GET", &uri, None).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }

    let (_, body) = w.send(w.tenant, Who::Clerk(Uuid::new_v4()), "GET", "/v1/store-parcels", None).await;
    assert_eq!(body["total"], 0);
    let (_, body) = w.send(Uuid::new_v4(), Who::Hub, "GET", "/v1/store-parcels", None).await;
    assert_eq!(body["total"], 0);
    w.db.drop_db().await;
}

fn store_updated(w: &World, name: &str, status: &str, version: i64) -> PartnerStoreUpdated {
    PartnerStoreUpdated {
        carrier_id: w.store,
        tenant_id: w.tenant,
        name: name.into(),
        status: status.into(),
        lat: 0.0,
        lng: 0.0,
        daily_capacity: 10,
        max_weight_g: 1000,
        rate: None,
        version,
        updated_at: chrono::Utc::now(),
    }
}

// ── storage guarantees ───────────────────────────────────────────────────────

#[tokio::test]
async fn custody_events_cannot_be_changed_or_removed() {
    let Some(w) = world().await else { return };
    w.induct("AWB1").await;
    w.assign("AWB1", "a1").await;
    for sql in [
        "UPDATE hub_ops.store_custody_events SET to_status = 'delivered'",
        "DELETE FROM hub_ops.store_custody_events",
        "TRUNCATE hub_ops.store_custody_events",
    ] {
        let err = sqlx::query(sql).execute(&w.db.pool).await.expect_err(sql);
        assert!(err.to_string().contains("append-only"), "{err}");
    }
    w.db.drop_db().await;
}

#[tokio::test]
async fn an_unpublished_change_is_kept_and_sent_later_in_order() {
    let Some(w) = world().await else { return };
    w.induct("AWB1").await;
    w.broker.down.store(true, Ordering::SeqCst);
    assert_eq!(w.assign("AWB1", "a1").await.0, StatusCode::CREATED, "the change stands");
    assert_eq!(w.scan(Who::Hub, "dispatch", "AWB1", "d1").await.0, StatusCode::OK);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcel_outbox").await, 2);

    w.broker.down.store(false, Ordering::SeqCst);
    w.stores.publish_pending(std::time::Duration::ZERO).await.expect("sweep");
    let versions: Vec<_> = w.broker.sent.lock().unwrap().iter().map(|(_, e)| e["data"]["version"].clone()).collect();
    assert_eq!(versions, [json!(1), json!(2)]);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcel_outbox").await, 0);
    w.db.drop_db().await;
}

// ── the normal hub dispatch path ─────────────────────────────────────────────

#[tokio::test]
async fn a_parcel_that_belongs_to_a_store_is_not_dispatched_from_the_hub_as_usual() {
    let Some(w) = world().await else { return };
    let shipment = w.induct("AWB1").await;
    let induction: Uuid = sqlx::query_scalar("SELECT id FROM hub_ops.parcel_inductions WHERE shipment_id = $1")
        .bind(shipment).fetch_one(&w.db.pool).await.expect("induction");
    w.assign("AWB1", "a1").await;
    let (st, body) = w.post(Who::Hub, &format!("/v1/hubs/dispatch/{induction}"), json!({})).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "parcel_with_store"), "{body}");

    let held = crate::store_parcels::StoreHold::held_shipments(w.stores.as_ref(), w.tenant, &[shipment, Uuid::new_v4()]).await.expect("held");
    assert_eq!(held.into_iter().collect::<Vec<_>>(), [shipment]);

    w.job_event("AWB1", "cancelled", 2, None).await;
    let (st, body) = w.post(Who::Hub, &format!("/v1/hubs/dispatch/{induction}"), json!({})).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    w.db.drop_db().await;
}

/// A sealed pallet at the hub carrying one piece.
async fn pallet_with(w: &World, piece: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO hub_ops.pallets (id, tenant_id, origin_hub_id, status, total_weight_grams)
         VALUES ($1, $2, $3, 'sealed', 100)")
        .bind(id).bind(w.tenant).bind(w.hub).execute(&w.db.pool).await.expect("pallet");
    sqlx::query("INSERT INTO hub_ops.pallet_pieces (pallet_id, tenant_id, piece_awb) VALUES ($1, $2, $3)")
        .bind(id).bind(w.tenant).bind(piece).execute(&w.db.pool).await.expect("piece");
    id
}

async fn planned_container(w: &World) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO hub_ops.containers (id, tenant_id, transport_mode, origin_hub_id, destination_hub_id, status)
         VALUES ($1, $2, 'road', $3, $3, 'planning')")
        .bind(id).bind(w.tenant).bind(w.hub).execute(&w.db.pool).await.expect("container");
    id
}

#[tokio::test]
async fn a_parcel_a_store_holds_is_not_loaded_or_shipped() {
    use logisticos_types::awb::{Awb, ChildAwb, ServiceCode, TenantCode};
    let Some(w) = world().await else { return };
    let master = Awb::generate(&TenantCode::new("CAR").expect("code"), ServiceCode::Standard, 17);
    let piece = ChildAwb::new(&master, 1).expect("piece");
    let compact = piece.barcode_str();
    let (master, piece) = (master.as_str(), piece.as_str());
    w.induct(master).await;
    let (st, body) = w.assign(master, "a1").await;
    assert_eq!(st, StatusCode::CREATED, "{body}");

    let pallet = pallet_with(&w, piece).await;
    let container = planned_container(&w).await;
    let loads = [
        (format!("/v1/hubs/{}/pieces", w.hub), json!({"piece_awb": piece, "master_awb": master, "declared_weight_g": 100})),
        // The pallet's real contents count, whatever the caller names.
        (format!("/v1/containers/{container}/load-pallet"), json!({"pallet_id": pallet, "master_awbs": []})),
        (format!("/v1/pallets/{pallet}/load"), json!({"container_id": container})),
        (format!("/v1/containers/{container}/load-loose-piece"), json!({"piece_awb": piece, "master_awb": "OTHER"})),
        (format!("/v1/containers/{container}/load-loose-piece"), json!({"piece_awb": compact, "master_awb": "OTHER"})),
    ];
    for (uri, load) in &loads {
        let (st, body) = w.post(Who::Hub, uri, load.clone()).await;
        assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "parcel_with_store"), "{uri}: {body}");
        assert_eq!(body["error"]["awbs"], json!([master]), "{uri}");
    }
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.container_pallets").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.container_loose_pieces").await, 0);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.pallet_pieces").await, 1);

    // Loaded first and given to a store afterwards: it does not leave.
    sqlx::query("INSERT INTO hub_ops.container_pallets (container_id, pallet_id, tenant_id) VALUES ($1, $2, $3)")
        .bind(container).bind(pallet).bind(w.tenant).execute(&w.db.pool).await.expect("loaded");
    let closed = "UPDATE hub_ops.containers SET status = 'manifested'";
    sqlx::query(closed).execute(&w.db.pool).await.expect("closed");
    let depart = format!("/v1/containers/{container}/depart");
    let (st, body) = w.send(w.tenant, Who::Hub, "PUT", &depart, Some(json!({}))).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "parcel_with_store"), "{body}");

    // So does a container packed by a load plan.
    let (planned, plan) = (planned_container(&w).await, Uuid::new_v4());
    sqlx::query(
        "INSERT INTO hub_ops.truck_specs
             (id, tenant_id, name, interior_length_cm, interior_width_cm, interior_height_cm, max_payload_kg)
         VALUES ($1, $2, 'Van', 1, 1, 1, 1)")
        .bind(plan).bind(w.tenant).execute(&w.db.pool).await.expect("truck");
    sqlx::query(
        "INSERT INTO hub_ops.consolidation_plans (id, tenant_id, hub_id, truck_spec_id, container_id, status)
         VALUES ($1, $2, $3, $1, $4, 'loaded')")
        .bind(plan).bind(w.tenant).bind(w.hub).bind(planned).execute(&w.db.pool).await.expect("plan");
    sqlx::query("INSERT INTO hub_ops.consolidation_plan_loadings (plan_id, tenant_id, awb) VALUES ($1, $2, $3)")
        .bind(plan).bind(w.tenant).bind(master).execute(&w.db.pool).await.expect("scanned");
    sqlx::query(closed).execute(&w.db.pool).await.expect("closed");
    let (st, body) = w.send(w.tenant, Who::Hub, "PUT", &format!("/v1/containers/{planned}/depart"), Some(json!({}))).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "parcel_with_store"), "{body}");

    // Another company's parcel with the same number holds nothing up here.
    let elsewhere = Load { awbs: &[master], pallet: Some(pallet), container: Some(container) };
    let ops = PgContainerRepository { pool: w.db.pool.clone() };
    assert!(ops.store_held_awbs(Uuid::new_v4(), elsewhere).await.expect("held").is_empty());

    // Back at the hub, it moves as usual.
    w.job_event(master, "cancelled", 2, None).await;
    let (st, body) = w.send(w.tenant, Who::Hub, "PUT", &depart, Some(json!({}))).await;
    assert_ne!(code(&body), "parcel_with_store", "{st} {body}");
    let (st, body) = w.post(Who::Hub, &loads[3].0, loads[3].1.clone()).await;
    assert_ne!(code(&body), "parcel_with_store", "{st} {body}");
    w.db.drop_db().await;
}

// ── consumers ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_consumers_take_the_shared_envelope_and_are_safe_to_repeat() {
    use crate::store_parcels::consumers;
    use logisticos_events::{envelope::Event, retry::Permanent};

    let Some(w) = world().await else { return };
    let store = |tenant| {
        let e = Event::new("carrier", "partner.store.updated", tenant, store_updated(&w, "Corner", "active", 1));
        serde_json::to_value(e).expect("json")
    };
    consumers::store_updated(&w.stores, store(w.tenant)).await.expect("first");
    consumers::store_updated(&w.stores, store(w.tenant)).await.expect("repeat");
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_projection").await, 1);

    for bad in [store(Uuid::new_v4()), json!({"nonsense": true})] {
        let err = consumers::store_updated(&w.stores, bad).await.expect_err("refused");
        assert!(Permanent::is(&err), "{err}");
    }
    let err = consumers::job_changed(&w.stores, json!({})).await.expect_err("refused");
    assert!(Permanent::is(&err), "{err}");
    w.db.drop_db().await;
}

// ── normal hub dispatch against a store assignment ───────────────────────────

fn hub_dispatch(induction: Uuid) -> String {
    format!("/v1/hubs/dispatch/{induction}")
}

#[tokio::test]
async fn an_assignment_that_wins_the_race_stops_the_hub_dispatch() {
    let Some(w) = world().await else { return };
    let shipment = w.induct("AWB1").await;
    let induction = w.induction_of(shipment).await;
    let gate = w.lock_induction(induction).await;
    let uri = hub_dispatch(induction);
    let (assigned, dispatched, ()) = tokio::join!(
        w.assign("AWB1", "a1"),
        async {
            w.blocked(1).await;
            w.post(Who::Hub, &uri, json!({})).await
        },
        async {
            w.blocked(2).await;
            gate.commit().await.expect("release");
        },
    );
    assert_eq!(assigned.0, StatusCode::CREATED, "{assigned:?}");
    assert_eq!((dispatched.0, code(&dispatched.1)), (StatusCode::CONFLICT, "parcel_with_store"), "{dispatched:?}");
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.parcel_inductions WHERE status = 'inducted'").await, 1);
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_hub_dispatch_that_wins_the_race_stops_the_assignment() {
    let Some(w) = world().await else { return };
    let shipment = w.induct("AWB1").await;
    let induction = w.induction_of(shipment).await;
    let gate = w.lock_induction(induction).await;
    let uri = hub_dispatch(induction);
    let (dispatched, assigned, ()) = tokio::join!(
        w.post(Who::Hub, &uri, json!({})),
        async {
            w.blocked(1).await;
            w.assign("AWB1", "a1").await
        },
        async {
            w.blocked(2).await;
            gate.commit().await.expect("release");
        },
    );
    assert_eq!(dispatched.0, StatusCode::OK, "{dispatched:?}");
    assert_eq!((assigned.0, code(&assigned.1)), (StatusCode::CONFLICT, "parcel_not_in_hub"), "{assigned:?}");
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcels").await, 0);
    // Gone once is gone: it does not leave twice.
    assert_eq!(w.post(Who::Hub, &uri, json!({})).await.0, StatusCode::CONFLICT);
    w.db.drop_db().await;
}

// ── open cases ───────────────────────────────────────────────────────────────

impl World {
    async fn report(&self, awb: &str, kind: &str) {
        let id: Uuid = sqlx::query_scalar("SELECT id FROM hub_ops.store_parcels WHERE awb = $1")
            .bind(awb).fetch_one(&self.db.pool).await.expect("parcel");
        let body = json!({"kind": kind, "client_ref": "case", "device_timestamp": "2026-12-22T01:02:03Z"});
        let (st, b) = self.post(Who::Hub, &format!("/v1/store-parcels/{id}/report"), body).await;
        assert_eq!(st, StatusCode::OK, "{b}");
    }
}

#[tokio::test]
async fn a_job_event_leaves_an_open_case_open_until_delivery() {
    let Some(w) = world().await else { return };
    for (awb, kind) in [("AWB1", "missing"), ("AWB2", "damaged")] {
        w.received(awb).await;
        w.report(awb, kind).await;
        let rider = Uuid::new_v4();
        w.job_event(awb, "assigned", 2, Some(rider)).await;
        w.job_event(awb, "return_pending", 3, None).await;
        w.job_event(awb, "cancelled", 4, None).await;
        assert_eq!(w.status_of(awb).await, kind);
    }
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcels WHERE job_status = 'cancelled' AND job_version = 4 AND rider_user_id IS NOT NULL").await, 2);
    w.job_event("AWB1", "delivered", 5, None).await;
    assert_eq!(w.status_of("AWB1").await, "delivered");
    w.db.drop_db().await;
}

#[tokio::test]
async fn the_hub_return_scan_closes_a_case_but_not_an_unreported_parcel_out_for_delivery() {
    let Some(w) = world().await else { return };
    for (awb, kind) in [("AWB1", "missing"), ("AWB2", "damaged")] {
        w.received(awb).await;
        let rider = Uuid::new_v4();
        w.job_event(awb, "assigned", 2, Some(rider)).await;
        w.release(awb, rider, "x").await;
        w.job_event(awb, "out_for_delivery", 3, Some(rider)).await;
        let (st, b) = w.scan(Who::Hub, "return", awb, "early").await;
        assert_eq!((st, code(&b)), (StatusCode::CONFLICT, "parcel_with_rider"));
        w.report(awb, kind).await;
        let (st, b) = w.scan(Who::Hub, "return", awb, "back").await;
        assert_eq!((st, b["status"].as_str()), (StatusCode::OK, Some("returned")), "{b}");
    }
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.parcel_inductions WHERE status = 'inducted'").await, 2);
    w.db.drop_db().await;
}

// ── a job event that beats the parcel ────────────────────────────────────────

#[tokio::test]
async fn a_cancel_that_arrives_before_the_parcel_is_written_refuses_the_assignment() {
    let Some(w) = world().await else { return };
    let shipment = w.induct("AWB1").await;
    let job = Uuid::new_v4();
    w.dispatch.jobs.lock().unwrap().insert(shipment.to_string(), job);
    for (status, version) in [("cancelled", 2), ("reserved", 1)] {
        let event = w.job_changed(job, "AWB1", status, version, None);
        w.stores.apply_job_changed(&event).await.expect("kept");
    }
    let (st, b) = w.assign("AWB1", "a1").await;
    assert_eq!((st, code(&b)), (StatusCode::CONFLICT, "job_cancelled"), "{b}");
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcels").await, 0);
    // Dispatch gives the next attempt a new job.
    w.dispatch.jobs.lock().unwrap().clear();
    assert_eq!(w.assign("AWB1", "a2").await.0, StatusCode::CREATED);
    w.db.drop_db().await;
}

#[tokio::test]
async fn an_early_event_is_used_once_and_old_ones_are_purged() {
    let Some(w) = world().await else { return };
    let shipment = w.induct("AWB1").await;
    let job = Uuid::new_v4();
    w.dispatch.jobs.lock().unwrap().insert(shipment.to_string(), job);
    let early = w.job_changed(job, "AWB1", "reserved", 1, None);
    w.stores.apply_job_changed(&early).await.expect("kept");
    assert_eq!(w.assign("AWB1", "a1").await.0, StatusCode::CREATED);
    assert_eq!(w.count("SELECT job_version FROM hub_ops.store_parcels").await, 1);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_job_inbox").await, 0);

    for _ in 0..2 {
        let orphan = w.job_changed(Uuid::new_v4(), "AWB9", "cancelled", 2, None);
        w.stores.apply_job_changed(&orphan).await.expect("kept");
    }
    sqlx::query("UPDATE hub_ops.store_job_inbox SET updated_at = NOW() - INTERVAL '30 days'
                  WHERE job_id = (SELECT job_id FROM hub_ops.store_job_inbox LIMIT 1)")
        .execute(&w.db.pool).await.expect("age");
    w.stores.purge_job_inbox().await.expect("purge");
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_job_inbox").await, 1);
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_cancel_racing_the_insert_still_closes_the_parcel() {
    let Some(w) = world().await else { return };
    let shipment = w.induct("AWB1").await;
    let induction = w.induction_of(shipment).await;
    let job = Uuid::new_v4();
    w.dispatch.jobs.lock().unwrap().insert(shipment.to_string(), job);
    let gate = w.lock_induction(induction).await;
    let event = w.job_changed(job, "AWB1", "cancelled", 2, None);
    let (assigned, applied, ()) = tokio::join!(
        w.assign("AWB1", "a1"),
        async {
            w.blocked(1).await;
            w.stores.apply_job_changed(&event).await
        },
        async {
            w.blocked(2).await;
            gate.commit().await.expect("release");
        },
    );
    assert_eq!(assigned.0, StatusCode::CREATED, "{assigned:?}");
    applied.expect("applied");
    assert_eq!(w.status_of("AWB1").await, "returned");
    w.db.drop_db().await;
}

// ── the sweeper ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn one_unpublishable_parcel_does_not_block_the_others() {
    let Some(w) = world().await else { return };
    w.broker.down.store(true, Ordering::SeqCst);
    let mut shipments = Vec::new();
    for i in 0..4 {
        let awb = format!("AWB{i}");
        shipments.push(w.induct(&awb).await);
        w.assign(&awb, "a").await;
    }
    w.broker.down.store(false, Ordering::SeqCst);
    w.broker.poison.lock().unwrap().insert(shipments[0].to_string());
    w.stores.publish_pending(std::time::Duration::ZERO).await.expect_err("the failure is reported");
    assert_eq!(w.broker.sent.lock().unwrap().len(), 3);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcel_outbox").await, 1);
    w.db.drop_db().await;
}

// ── carrier routing against a store assignment ───────────────────────────────

impl World {
    async fn route_zone(&self, routing: &str) {
        sqlx::query(
            "INSERT INTO hub_ops.hub_routing_configs (tenant_id, hub_id, destination_zone, routing_type, carrier_id)
             VALUES ($1, $2, 'Z', $3, $4)")
            .bind(self.tenant).bind(self.hub).bind(routing).bind(Uuid::new_v4())
            .execute(&self.db.pool).await.expect("routing");
    }

    async fn released_container(&self) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO hub_ops.containers (id, tenant_id, transport_mode, origin_hub_id, destination_hub_id, status)
             VALUES ($1, $2, 'road', $3, $3, 'released')")
            .bind(id).bind(self.tenant).bind(self.hub).execute(&self.db.pool).await.expect("container");
        id
    }

    async fn deconsolidate(&self, container: Uuid) -> (StatusCode, Value) {
        self.post(Who::Hub, &format!("/v1/containers/{container}/deconsolidate"),
            json!({"destination_zone": "Z", "master_awbs": ["AWB1"]})).await
    }

    /// The publish-time view of each carrier booking request.
    fn carrier_requests(&self) -> Vec<bool> {
        self.feed.sent.lock().unwrap().iter()
            .filter(|(t, _)| t == topics::HUB_CARRIER_BOOKING_REQUESTED)
            .map(|(_, marked)| *marked)
            .collect()
    }

    async fn marks(&self) -> i64 {
        self.count("SELECT count(*) FROM hub_ops.carrier_routed_shipments").await
    }
}

#[tokio::test]
async fn an_assignment_that_wins_the_race_stops_the_carrier_booking() {
    let Some(w) = world().await else { return };
    w.route_zone("carrier").await;
    let shipment = w.induct("AWB1").await;
    let container = w.released_container().await;
    let gate = w.lock_induction(w.induction_of(shipment).await).await;
    let (assigned, fanned, ()) = tokio::join!(
        w.assign("AWB1", "a1"),
        async {
            w.blocked(1).await;
            w.deconsolidate(container).await
        },
        async {
            w.blocked(2).await;
            gate.commit().await.expect("release");
        },
    );
    assert_eq!(assigned.0, StatusCode::CREATED, "{assigned:?}");
    assert_eq!(fanned.0, StatusCode::OK, "{fanned:?}");
    assert!(w.carrier_requests().is_empty());
    assert_eq!(w.marks().await, 0);
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_carrier_booking_that_wins_the_race_stops_the_assignment() {
    let Some(w) = world().await else { return };
    w.route_zone("carrier").await;
    let shipment = w.induct("AWB1").await;
    let container = w.released_container().await;
    let gate = w.lock_induction(w.induction_of(shipment).await).await;
    let (fanned, assigned, ()) = tokio::join!(
        w.deconsolidate(container),
        async {
            w.blocked(1).await;
            w.assign("AWB1", "a1").await
        },
        async {
            w.blocked(2).await;
            gate.commit().await.expect("release");
        },
    );
    assert_eq!(fanned.0, StatusCode::OK, "{fanned:?}");
    assert_eq!((assigned.0, code(&assigned.1)), (StatusCode::CONFLICT, "routed_to_carrier"), "{assigned:?}");
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcels").await, 0);
    assert_eq!(w.carrier_requests(), [true]);
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_routed_parcel_is_refused_before_dispatch_is_asked() {
    let Some(w) = world().await else { return };
    w.route_zone("carrier").await;
    w.induct("AWB1").await;
    let container = w.released_container().await;
    assert_eq!(w.deconsolidate(container).await.0, StatusCode::OK);
    let (st, b) = w.assign("AWB1", "a1").await;
    assert_eq!((st, code(&b)), (StatusCode::CONFLICT, "routed_to_carrier"), "{b}");
    assert!(w.dispatch.jobs.lock().unwrap().is_empty());
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_retried_fan_out_publishes_again_and_marks_once() {
    let Some(w) = world().await else { return };
    w.route_zone("carrier").await;
    w.induct("AWB1").await;
    let container = w.released_container().await;
    w.feed.refuse_carrier.store(true, Ordering::SeqCst);
    assert_eq!(w.deconsolidate(container).await.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(w.marks().await, 1);
    w.feed.refuse_carrier.store(false, Ordering::SeqCst);
    for _ in 0..2 {
        sqlx::query("UPDATE hub_ops.containers SET status = 'released'")
            .execute(&w.db.pool).await.expect("redeliver");
        assert_eq!(w.deconsolidate(container).await.0, StatusCode::OK);
    }
    assert_eq!(w.carrier_requests(), [true, true]);
    assert_eq!(w.marks().await, 1);
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_shipment_inducted_elsewhere_is_still_marked() {
    let Some(w) = world().await else { return };
    w.route_zone("carrier").await;
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO hub_ops.hubs (id, tenant_id, name) VALUES ($1, $2, 'Other')")
        .bind(other).bind(w.tenant).execute(&w.db.pool).await.expect("hub");
    w.induct("AWB1").await;
    sqlx::query("UPDATE hub_ops.parcel_inductions SET hub_id = $1")
        .bind(other).execute(&w.db.pool).await.expect("move");
    let container = w.released_container().await;
    assert_eq!(w.deconsolidate(container).await.0, StatusCode::OK);
    let (st, b) = w.post(Who::Hub, "/v1/store-parcels",
        json!({"hub_id": other, "carrier_id": w.store, "awb": "AWB1", "client_ref": "a1"})).await;
    assert_eq!((st, code(&b)), (StatusCode::CONFLICT, "routed_to_carrier"), "{b}");
    w.db.drop_db().await;
}

#[tokio::test]
async fn own_driver_routing_marks_nothing() {
    let Some(w) = world().await else { return };
    w.route_zone("own_driver").await;
    w.induct("AWB1").await;
    let container = w.released_container().await;
    assert_eq!(w.deconsolidate(container).await.0, StatusCode::OK);
    assert_eq!(w.marks().await, 0);
    assert_eq!(w.assign("AWB1", "a1").await.0, StatusCode::CREATED);
    w.db.drop_db().await;
}

// ── sorting ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn sorting_cannot_bring_a_dispatched_parcel_back() {
    let Some(w) = world().await else { return };
    let shipment = w.induct("AWB1").await;
    let induction = w.induction_of(shipment).await;
    let sort = |bay: &str| json!({"induction_id": induction, "zone": "Z", "bay": bay});
    for bay in ["1", "2"] {
        let (st, b) = w.post(Who::Hub, "/v1/hubs/sort", sort(bay)).await;
        assert_eq!(st, StatusCode::OK, "{b}");
    }
    assert_eq!(w.post(Who::Hub, &hub_dispatch(induction), json!({})).await.0, StatusCode::OK);
    assert_eq!(w.post(Who::Hub, "/v1/hubs/sort", sort("3")).await.0, StatusCode::CONFLICT);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.parcel_inductions WHERE status = 'dispatched' AND bay = '2'").await, 1);
    w.db.drop_db().await;
}

// ── the inbound scan an induction publishes ──────────────────────────────────

impl World {
    async fn store_is(&self, status: &str) {
        sqlx::query(
            "INSERT INTO hub_ops.store_projection (tenant_id, carrier_id, name, status, version, updated_at)
             VALUES ($1, $2, 'S', $3, 1, NOW())")
            .bind(self.tenant).bind(self.store).bind(status)
            .execute(&self.db.pool).await.expect("store");
    }

    async fn induct_route(&self, shipment: Uuid, tracking: &str) -> (StatusCode, Value) {
        self.post(Who::Hub, "/v1/hubs/induct",
            json!({"hub_id": self.hub, "shipment_id": shipment, "tracking_number": tracking})).await
    }

    fn scans(&self) -> Vec<(String, Value)> {
        self.broker.scans.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn an_induction_publishes_one_inbound_scan_when_a_store_is_active() {
    let Some(w) = world().await else { return };
    w.store_is("active").await;
    let shipment = Uuid::new_v4();
    let (first, second) = tokio::join!(w.induct_route(shipment, "AWB1"), w.induct_route(shipment, "AWB1"));
    assert_eq!((first.0, second.0), (StatusCode::CREATED, StatusCode::CREATED), "{first:?} {second:?}");
    assert_eq!(first.1["id"], second.1["id"]);
    assert_eq!(w.induct_route(shipment, "AWB1").await.0, StatusCode::CREATED);

    let scans = w.scans();
    assert_eq!(scans.len(), 1, "{scans:?}");
    let (key, event) = &scans[0];
    assert_eq!(key, &w.tenant.to_string());
    assert_eq!(event["id"], first.1["id"]);
    assert_eq!(event["tenant_id"], json!(w.tenant));
    let data = &event["data"];
    assert_eq!(data["shipment_id"], json!(shipment));
    assert_eq!(data["hub_id"], json!(w.hub));
    assert_eq!(data["piece_awb"], "AWB1");
    assert_eq!(data["master_awb"], "AWB1");
    assert!(data["scanned_by"].as_str().is_some() && data["device_timestamp"].is_null());
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.parcel_inductions").await, 1);
    assert_eq!(w.count("SELECT current_load::bigint FROM hub_ops.hubs").await, 1);
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.inbound_scan_outbox").await, 0);
    w.db.drop_db().await;
}

#[tokio::test]
async fn an_induction_publishes_nothing_without_an_active_store() {
    let Some(w) = world().await else { return };
    assert_eq!(w.induct_route(Uuid::new_v4(), "AWB1").await.0, StatusCode::CREATED);
    w.store_is("paused").await;
    assert_eq!(w.induct_route(Uuid::new_v4(), "AWB2").await.0, StatusCode::CREATED);
    assert!(w.scans().is_empty());
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.inbound_scan_outbox").await, 0);
    w.db.drop_db().await;
}

#[tokio::test]
async fn an_inbound_scan_survives_a_broker_outage() {
    let Some(w) = world().await else { return };
    w.store_is("active").await;
    w.broker.down.store(true, Ordering::SeqCst);
    let shipment = Uuid::new_v4();
    assert_eq!(w.induct_route(shipment, "AWB1").await.0, StatusCode::CREATED);
    assert!(w.scans().is_empty());
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.inbound_scan_outbox").await, 1);
    w.broker.down.store(false, Ordering::SeqCst);
    w.stores.publish_pending(std::time::Duration::ZERO).await.expect("sweep");
    w.stores.publish_pending(std::time::Duration::ZERO).await.expect("sweep");
    assert_eq!(w.induct_route(shipment, "AWB1").await.0, StatusCode::CREATED);
    assert_eq!(w.scans().len(), 1);
    w.db.drop_db().await;
}

// ── releasing a reservation that got no parcel ───────────────────────────────

impl World {
    /// Induct AWB1 with a job id the test knows, and hold its induction.
    async fn held_up(&self) -> (Uuid, Uuid, sqlx::Transaction<'static, sqlx::Postgres>) {
        let shipment = self.induct("AWB1").await;
        let job = Uuid::new_v4();
        self.dispatch.jobs.lock().unwrap().insert(shipment.to_string(), job);
        let gate = self.lock_induction(self.induction_of(shipment).await).await;
        (shipment, job, gate)
    }

    async fn mark_routed(&self, shipment: Uuid) {
        sqlx::query("INSERT INTO hub_ops.carrier_routed_shipments (tenant_id, shipment_id, hub_id) VALUES ($1, $2, $3)")
            .bind(self.tenant).bind(shipment).bind(self.hub).execute(&self.db.pool).await.expect("mark");
    }

    fn released(&self) -> Vec<Uuid> {
        self.dispatch.released.lock().unwrap().iter().map(|(job, _)| *job).collect()
    }

    async fn other_parcel(&self, c: &mut sqlx::PgConnection, shipment: Uuid, job: Uuid) {
        sqlx::query(
            "INSERT INTO hub_ops.store_parcels (id, tenant_id, shipment_id, awb, hub_id, carrier_id, job_id, status)
             VALUES ($1, $2, $3, 'AWB1', $4, $5, $6, 'assigned')")
            .bind(Uuid::new_v4()).bind(self.tenant).bind(shipment).bind(self.hub).bind(Uuid::new_v4()).bind(job)
            .execute(c).await.expect("parcel");
    }
}

#[tokio::test]
async fn a_reservation_refused_for_a_carrier_or_a_departed_parcel_is_released() {
    for (change, expected) in [("mark", "routed_to_carrier"), ("leave", "parcel_not_in_hub")] {
        let Some(w) = world().await else { return };
        let (shipment, job, mut gate) = w.held_up().await;
        let (assigned, ()) = tokio::join!(w.assign("AWB1", "a1"), async {
            w.blocked(1).await;
            if change == "mark" {
                w.mark_routed(shipment).await;
            } else {
                sqlx::query("UPDATE hub_ops.parcel_inductions SET status = 'dispatched'")
                    .execute(&mut *gate).await.expect("leave");
            }
            gate.commit().await.expect("release");
        });
        assert_eq!((assigned.0, code(&assigned.1)), (StatusCode::CONFLICT, expected), "{assigned:?}");
        assert_eq!(w.released(), [job]);
        assert_eq!(w.dispatch.released.lock().unwrap()[0].1, json!(w.tenant));
        w.db.drop_db().await;
    }
}

#[tokio::test]
async fn a_failed_release_still_answers_with_the_refusal() {
    let Some(w) = world().await else { return };
    w.dispatch.release_fails.store(true, Ordering::SeqCst);
    let (shipment, job, gate) = w.held_up().await;
    let (assigned, ()) = tokio::join!(w.assign("AWB1", "a1"), async {
        w.blocked(1).await;
        w.mark_routed(shipment).await;
        gate.commit().await.expect("release");
    });
    assert_eq!((assigned.0, code(&assigned.1)), (StatusCode::CONFLICT, "routed_to_carrier"), "{assigned:?}");
    assert_eq!(w.released(), [job]);
    w.db.drop_db().await;
}

#[tokio::test]
async fn two_copies_of_one_request_release_nothing_when_one_writes_the_parcel() {
    let Some(w) = world().await else { return };
    let (_, _, gate) = w.held_up().await;
    let (a, b, ()) = tokio::join!(w.assign("AWB1", "a1"), w.assign("AWB1", "a1"), async {
        w.blocked(2).await;
        gate.commit().await.expect("release");
    });
    assert_eq!((a.0, b.0), (StatusCode::CREATED, StatusCode::CREATED), "{a:?} {b:?}");
    assert!(w.released().is_empty());
    assert_eq!(w.count("SELECT count(*) FROM hub_ops.store_parcels").await, 1);
    w.db.drop_db().await;
}

#[tokio::test]
async fn two_copies_of_a_refused_request_both_get_the_refusal() {
    let Some(w) = world().await else { return };
    let (shipment, job, gate) = w.held_up().await;
    let (a, b, ()) = tokio::join!(w.assign("AWB1", "a1"), w.assign("AWB1", "a1"), async {
        w.blocked(2).await;
        w.mark_routed(shipment).await;
        gate.commit().await.expect("release");
    });
    for r in [&a, &b] {
        assert_eq!((r.0, code(&r.1)), (StatusCode::CONFLICT, "routed_to_carrier"), "{r:?}");
    }
    assert!(!w.released().is_empty() && w.released().iter().all(|j| *j == job));
    w.db.drop_db().await;
}

#[tokio::test]
async fn only_a_job_no_parcel_uses_is_released() {
    for same_job in [false, true] {
        let Some(w) = world().await else { return };
        let (shipment, job, mut gate) = w.held_up().await;
        let (assigned, ()) = tokio::join!(w.assign("AWB1", "a1"), async {
            w.blocked(1).await;
            w.other_parcel(&mut gate, shipment, if same_job { job } else { Uuid::new_v4() }).await;
            gate.commit().await.expect("release");
        });
        assert_eq!((assigned.0, code(&assigned.1)), (StatusCode::CONFLICT, "parcel_assigned"), "{assigned:?}");
        assert_eq!(w.released(), if same_job { vec![] } else { vec![job] });
        w.db.drop_db().await;
    }
}

#[tokio::test]
async fn a_failed_commit_releases_nothing() {
    let Some(w) = world().await else { return };
    w.induct("AWB1").await;
    for sql in [
        "CREATE FUNCTION hub_ops.fail() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE 'no'; END $$",
        "CREATE CONSTRAINT TRIGGER fail_at_commit AFTER INSERT ON hub_ops.store_parcels
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION hub_ops.fail()",
    ] {
        sqlx::query(sql).execute(&w.db.pool).await.expect("trigger");
    }
    assert_eq!(w.assign("AWB1", "a1").await.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(w.released().is_empty());
    w.db.drop_db().await;
}

// ── a partner that does not do last mile ─────────────────────────────────────

impl World {
    async fn save_rule(&self, routing: &str, carrier: Option<Uuid>) -> (StatusCode, Value) {
        self.post(Who::Hub, "/v1/hub-transfer/routing-config",
            json!({"hub_id": self.hub, "destination_zone": "Z", "routing_type": routing, "carrier_id": carrier})).await
    }

    /// Open a fresh released container holding the two parcels AWB1 and AWB2.
    async fn open_two(&self) -> (Uuid, StatusCode, Value) {
        self.induct("AWB1").await;
        self.induct("AWB2").await;
        let container = self.released_container().await;
        let (st, body) = self.open(container).await;
        (container, st, body)
    }

    async fn open(&self, container: Uuid) -> (StatusCode, Value) {
        self.post(Who::Hub, &format!("/v1/containers/{container}/deconsolidate"),
            json!({"destination_zone": "Z", "master_awbs": ["AWB1", "AWB2"]})).await
    }

    /// The `data` of each event published on `topic`.
    fn published(&self, topic: &str) -> Vec<Value> {
        self.feed.bodies.lock().unwrap().iter()
            .filter(|(t, _)| t == topic)
            .map(|(_, e)| e["data"].clone())
            .collect()
    }

    async fn container_status(&self, container: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM hub_ops.containers WHERE id = $1")
            .bind(container).fetch_one(&self.db.pool).await.expect("status")
    }

    async fn rules(&self) -> i64 {
        self.count("SELECT count(*) FROM hub_ops.hub_routing_configs").await
    }

    fn questions(&self) -> usize {
        self.partners.asked.lock().unwrap().len()
    }

    fn close_partner(&self) {
        *self.partners.closed.lock().unwrap() = Some("proof_expired");
    }

    fn lose_carrier(&self) {
        self.partners.down.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn parcels_of_a_closed_partner_go_to_own_drivers() {
    let Some(w) = enforcing_world().await else { return };
    w.route_zone("carrier").await;
    w.close_partner();
    let (container, st, body) = w.open_two().await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["not_sent_to_partner"],
        "Sample Partner cannot take last mile work: the proof for its last mile service has run out. Open Carriers, choose the partner, and look at its services. The parcels went to your own drivers.");
    assert_eq!(w.container_status(container).await, "deconsolidated");
    assert!(w.published(topics::HUB_CARRIER_BOOKING_REQUESTED).is_empty());
    let sent = w.published(topics::HUB_DISPATCH_REQUESTED);
    assert_eq!(sent.len(), 2, "one request each");
    assert!(sent.iter().all(|e| e["fallback_carrier_id"].is_null() && e["auto_fallback_window_mins"] == 0), "{sent:?}");
    assert_eq!(w.marks().await, 0);
    assert_eq!(w.questions(), 1, "one question per container");
    assert_eq!(w.partners.asked.lock().unwrap()[0].0, w.tenant);
    w.db.drop_db().await;
}

#[tokio::test]
async fn an_auto_rule_drops_a_closed_fallback_partner() {
    let Some(w) = enforcing_world().await else { return };
    w.route_zone("auto").await;
    w.close_partner();
    let (_, st, body) = w.open_two().await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["not_sent_to_partner"],
        "Sample Partner cannot take last mile work: the proof for its last mile service has run out. Open Carriers, choose the partner, and look at its services. The parcels went to your own drivers.");
    let sent = w.published(topics::HUB_DISPATCH_REQUESTED);
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|e| e["fallback_carrier_id"].is_null()), "{sent:?}");
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_partner_carrier_does_not_know_does_not_block_the_container() {
    let Some(w) = enforcing_world().await else { return };
    w.route_zone("carrier").await;
    let app = Router::new().route(
        "/v1/internal/carriers/:carrier_id/services/last_mile",
        axum::routing::get(|| async { Json(json!({"open": false, "reason": "unknown_partner", "partner": null})) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    *w.partners.via.lock().unwrap() =
        Some(Arc::new(CarrierPartnerCheck::new(url, INTERNAL.to_owned()).expect("client")));

    let (container, st, body) = w.open_two().await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["not_sent_to_partner"],
        "This partner cannot take last mile work: it is not on your list of partners. Open Carriers, choose the partner, and look at its services. The parcels went to your own drivers.");
    assert_eq!(w.container_status(container).await, "deconsolidated");
    assert_eq!(w.published(topics::HUB_DISPATCH_REQUESTED).len(), 2);
    assert!(w.carrier_requests().is_empty());
    w.db.drop_db().await;
}

#[tokio::test]
async fn an_open_partner_gets_the_parcels_when_checks_are_on() {
    let Some(w) = enforcing_world().await else { return };
    w.route_zone("carrier").await;
    let (_, st, body) = w.open_two().await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body["not_sent_to_partner"].is_null(), "{body}");
    assert_eq!(w.carrier_requests(), [true, true]);
    assert_eq!(w.questions(), 1);
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_container_is_not_opened_when_carrier_cannot_be_asked() {
    let Some(w) = enforcing_world().await else { return };
    w.route_zone("carrier").await;
    w.lose_carrier();
    let (container, st, body) = w.open_two().await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body["error"]["message"].as_str().unwrap_or("")
        .ends_with("The partner could not be checked, so nothing was changed. Try again."), "{body}");
    assert_eq!(w.container_status(container).await, "released");
    assert!(w.feed.sent.lock().unwrap().is_empty(), "nothing published");
    assert_eq!(w.marks().await, 0);
    // Staff try again once carrier answers.
    w.partners.down.store(false, Ordering::SeqCst);
    assert_eq!(w.open(container).await.0, StatusCode::OK);
    assert_eq!(w.carrier_requests(), [true, true]);
    w.db.drop_db().await;
}

#[tokio::test]
async fn report_mode_routes_as_today() {
    for (routing, down) in [("carrier", false), ("carrier", true), ("auto", false), ("auto", true)] {
        let Some(w) = world().await else { return };
        w.route_zone(routing).await;
        w.close_partner();
        if down {
            w.lose_carrier();
        }
        let (_, st, body) = w.open_two().await;
        assert_eq!(st, StatusCode::OK, "{routing} {down}: {body}");
        assert!(body["not_sent_to_partner"].is_null(), "{body}");
        if routing == "carrier" {
            assert_eq!(w.carrier_requests(), [true, true], "{down}");
        } else {
            let sent = w.published(topics::HUB_DISPATCH_REQUESTED);
            assert_eq!(sent.len(), 2, "{down}");
            assert!(sent.iter().all(|e| e["fallback_carrier_id"].is_string()), "{sent:?}");
        }
        assert_eq!(w.questions(), 1, "asked once for the container");
        w.db.drop_db().await;
    }
}

#[tokio::test]
async fn a_rule_naming_a_closed_partner_cannot_be_saved() {
    let Some(w) = enforcing_world().await else { return };
    w.close_partner();
    for routing in ["carrier", "auto"] {
        let (st, body) = w.save_rule(routing, Some(w.store)).await;
        assert_eq!(st, StatusCode::CONFLICT, "{body}");
        assert!(body["error"]["message"].as_str().unwrap_or("")
            .ends_with("Sample Partner cannot take last mile work: the proof for its last mile service has run out. Open Carriers, choose the partner, and look at its services."), "{body}");
    }
    assert_eq!(w.rules().await, 0);
    assert_eq!(*w.partners.asked.lock().unwrap(), [(w.tenant, w.store), (w.tenant, w.store)]);

    w.lose_carrier();
    let (st, body) = w.save_rule("carrier", Some(w.store)).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(w.rules().await, 0);
    w.db.drop_db().await;
}

#[tokio::test]
async fn report_mode_saves_a_rule_naming_a_closed_partner() {
    let Some(w) = world().await else { return };
    w.close_partner();
    assert_eq!(w.save_rule("carrier", Some(w.store)).await.0, StatusCode::OK);
    w.lose_carrier();
    assert_eq!(w.save_rule("auto", Some(w.store)).await.0, StatusCode::OK);
    assert_eq!(w.rules().await, 1);
    assert_eq!(w.questions(), 2);
    w.db.drop_db().await;
}

#[tokio::test]
async fn a_partner_rule_must_name_a_partner() {
    for enforce in [false, true] {
        let Some(w) = build_world(None, Gates::default(), enforce).await else { return };
        let (st, body) = w.save_rule("carrier", None).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{enforce}: {body}");
        assert!(body["error"]["message"].as_str().unwrap_or("").ends_with("Choose the partner for this rule"), "{body}");
        assert_eq!(w.rules().await, 0);
        w.db.drop_db().await;
    }
}

#[tokio::test]
async fn an_old_partner_rule_without_a_partner_uses_own_drivers() {
    for enforce in [true, false] {
        let Some(w) = build_world(None, Gates::default(), enforce).await else { return };
        w.route_zone("carrier").await;
        sqlx::query("UPDATE hub_ops.hub_routing_configs SET carrier_id = NULL")
            .execute(&w.db.pool).await.expect("old rule");
        let (_, st, body) = w.open_two().await;
        assert_eq!(st, StatusCode::OK, "{body}");
        if enforce {
            assert_eq!(body["not_sent_to_partner"],
                "The rule for this zone names no partner. The parcels went to your own drivers.");
            assert_eq!(w.published(topics::HUB_DISPATCH_REQUESTED).len(), 2);
            assert!(w.carrier_requests().is_empty());
        } else {
            assert!(body["not_sent_to_partner"].is_null(), "{body}");
            assert_eq!(w.carrier_requests(), [true, true]);
        }
        assert_eq!(w.questions(), 0);
        w.db.drop_db().await;
    }
}

#[tokio::test]
async fn own_driver_rules_never_ask_carrier() {
    let Some(w) = enforcing_world().await else { return };
    w.lose_carrier();
    // No rule at all.
    let (_, st, body) = w.open_two().await;
    assert_eq!(st, StatusCode::OK, "{body}");
    for (routing, carrier) in [("own_driver", Some(w.store)), ("auto", None)] {
        assert_eq!(w.save_rule(routing, carrier).await.0, StatusCode::OK, "{routing}");
        let container = w.released_container().await;
        let (st, body) = w.open(container).await;
        assert_eq!(st, StatusCode::OK, "{routing}: {body}");
        assert!(body["not_sent_to_partner"].is_null(), "{body}");
    }
    assert_eq!(w.questions(), 0);
    w.db.drop_db().await;
}

#[tokio::test]
async fn two_staff_opening_a_container_at_once_route_the_parcels_once() {
    let Some(w) = enforcing_world().await else { return };
    w.route_zone("carrier").await;
    w.induct("AWB1").await;
    w.induct("AWB2").await;
    let container = w.released_container().await;
    // Both have read the released container before either saves it.
    *w.partners.together.lock().unwrap() = Some(Arc::new(tokio::sync::Barrier::new(2)));
    let (a, b) = tokio::join!(w.open(container), w.open(container));
    let mut got = [a.0, b.0];
    got.sort();
    assert_eq!(got, [StatusCode::OK, StatusCode::CONFLICT], "{a:?} {b:?}");
    assert_eq!(w.carrier_requests(), [true, true]);
    assert_eq!(w.published(topics::CONTAINER_DECONSOLIDATED).len(), 1);
    w.db.drop_db().await;
}
