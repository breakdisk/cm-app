//! Container loading through the live router, against real Postgres and a fake
//! payments, pod and order-intake. Skipped when DATABASE_URL is unset; fatal if
//! CI is set.

use std::collections::{HashMap, HashSet};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use axum::{extract::RawQuery, http::StatusCode, routing::get, Json, Router};
use logisticos_events::topics;
use logisticos_types::awb::{Awb, ChildAwb, ServiceCode, TenantCode};
use serde_json::{json, Value};
use uuid::Uuid;

use super::store_http_tests::{world_with_gates, Who, World};
use super::Gates;

// ── fake payments, pod and order-intake ──────────────────────────────────────

#[derive(Default)]
struct Neighbours {
    unpaid: Mutex<HashSet<Uuid>>,
    no_pickup: Mutex<HashSet<Uuid>>,
    boxes: Mutex<HashMap<Uuid, i16>>,
    /// Order-intake from before it told the number of boxes.
    old_orders: AtomicBool,
}

fn asked(q: Option<String>) -> Vec<Uuid> {
    q.unwrap_or_default().split('&')
        .filter_map(|p| p.strip_prefix("shipment_ids="))
        .map(|id| id.parse().expect("uuid"))
        .collect()
}

async fn serve(n: Arc<Neighbours>) -> String {
    let (pay, pod, orders) = (n.clone(), n.clone(), n);
    let app = Router::new()
        .route("/v1/internal/billing-clearance", get(move |RawQuery(q): RawQuery| async move {
            let owing = pay.unpaid.lock().unwrap();
            let clearances: Vec<Value> = asked(q).iter()
                .map(|id| json!({"shipment_id": id, "is_cleared": !owing.contains(id)})).collect();
            Json(json!({"clearances": clearances}))
        }))
        .route("/v1/internal/pop-status", get(move |RawQuery(q): RawQuery| async move {
            let missing = pod.no_pickup.lock().unwrap();
            let statuses: Vec<Value> = asked(q).iter()
                .map(|id| json!({"shipment_id": id, "has_completed_pop": !missing.contains(id)})).collect();
            Json(json!({"statuses": statuses}))
        }))
        .route("/v1/internal/shipments/dims", get(move |RawQuery(q): RawQuery| async move {
            let boxes = orders.boxes.lock().unwrap();
            let dims: Vec<Value> = asked(q).iter().map(|id| {
                if orders.old_orders.load(Ordering::SeqCst) {
                    json!({"shipment_id": id})
                } else {
                    json!({"shipment_id": id, "piece_count": boxes.get(id)})
                }
            }).collect();
            Json(json!({"dims": dims}))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

// ── a hub with a container on the dock ───────────────────────────────────────

struct Dock {
    w: World,
    n: Arc<Neighbours>,
    container: Uuid,
}

fn awb(seq: u32) -> Awb {
    Awb::generate(&TenantCode::new("AE1").expect("code"), ServiceCode::Balikbayan, seq)
}

fn piece(master: &Awb, number: u16) -> String {
    ChildAwb::new(master, number).expect("piece").to_string()
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("")
}

async fn dock() -> Option<Dock> {
    let n = Arc::new(Neighbours::default());
    let url = serve(n.clone()).await;
    let gates = Gates { payments_url: url.clone(), pod_url: url.clone(), order_intake_url: url };
    let w = world_with_gates(gates).await?;
    let mut d = Dock { w, n, container: Uuid::nil() };
    d.container = d.container("planning").await;
    Some(d)
}

impl Dock {
    async fn done(self) {
        self.w.db.drop_db().await;
    }

    async fn run(&self, sql: &str) -> u64 {
        sqlx::query(sql).execute(&self.w.db.pool).await.expect("sql").rows_affected()
    }

    async fn container(&self, status: &str) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO hub_ops.containers (id, tenant_id, transport_mode, origin_hub_id, destination_hub_id, status)
             VALUES ($1, $2, 'sea', $3, $3, $4)")
            .bind(id).bind(self.w.tenant).bind(self.w.hub).bind(status)
            .execute(&self.w.db.pool).await.expect("container");
        id
    }

    async fn set_status(&self, container: Uuid, status: &str) {
        assert_eq!(self.run(&format!("UPDATE hub_ops.containers SET status = '{status}' WHERE id = '{container}'")).await, 1);
    }

    async fn status(&self, container: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM hub_ops.containers WHERE id = $1")
            .bind(container).fetch_one(&self.w.db.pool).await.expect("status")
    }

    async fn masters(&self, container: Uuid) -> Vec<String> {
        sqlx::query_scalar("SELECT master_awbs FROM hub_ops.containers WHERE id = $1")
            .bind(container).fetch_one(&self.w.db.pool).await.expect("masters")
    }

    async fn on_board(&self, container: Uuid) -> i64 {
        self.w.count(&format!("SELECT count(*) FROM hub_ops.container_loose_pieces WHERE container_id = '{container}'")).await
    }

    /// A shipment of `boxes` boxes, received at the hub.
    async fn shipment(&self, seq: u32, boxes: i16) -> (Awb, Uuid) {
        let master = awb(seq);
        let id = self.w.induct(master.as_str()).await;
        self.n.boxes.lock().unwrap().insert(id, boxes);
        (master, id)
    }

    async fn load_into(&self, container: Uuid, scan: &str) -> (StatusCode, Value) {
        self.w.post(Who::Hub, &format!("/v1/containers/{container}/pieces"), json!({"awb": scan})).await
    }

    async fn load(&self, scan: &str) -> (StatusCode, Value) {
        self.load_into(self.container, scan).await
    }

    async fn unload(&self, scan: &str) -> (StatusCode, Value) {
        self.w.post(Who::Hub, &format!("/v1/containers/{}/unload", self.container), json!({"awb": scan})).await
    }

    /// A pallet at this hub.
    async fn pallet(&self, status: &str, pieces: &[String]) -> Uuid {
        let id = Uuid::new_v4();
        self.run(&format!("INSERT INTO hub_ops.pallets (id, tenant_id, origin_hub_id, status, total_weight_grams)
            VALUES ('{id}', '{}', '{}', '{status}', 1)", self.w.tenant, self.w.hub)).await;
        for piece in pieces {
            self.run(&format!("INSERT INTO hub_ops.pallet_pieces (pallet_id, tenant_id, piece_awb)
                VALUES ('{id}', '{}', '{piece}')", self.w.tenant)).await;
        }
        id
    }

    /// Through both routes that load a pallet.
    async fn load_pallet_both_ways(&self, pallet: Uuid) -> [(StatusCode, Value); 2] {
        let by_container = format!("/v1/containers/{}/load-pallet", self.container);
        [
            self.w.post(Who::Hub, &by_container, json!({"pallet_id": pallet, "master_awbs": []})).await,
            self.w.post(Who::Hub, &format!("/v1/pallets/{pallet}/load"), json!({"container_id": self.container})).await,
        ]
    }

    async fn close(&self) -> (StatusCode, Value) {
        self.w.send(self.w.tenant, Who::Hub, "POST", &format!("/v1/containers/{}/finalise", self.container), None).await
    }

    async fn reopen(&self) -> (StatusCode, Value) {
        self.w.send(self.w.tenant, Who::Hub, "POST", &format!("/v1/containers/{}/reopen", self.container), None).await
    }

    async fn depart(&self, body: Value) -> (StatusCode, Value) {
        self.w.send(self.w.tenant, Who::Hub, "PUT", &format!("/v1/containers/{}/depart", self.container), Some(body)).await
    }

    async fn view(&self) -> Value {
        let uri = format!("/v1/containers/{}/loading", self.container);
        let (st, body) = self.w.send(self.w.tenant, Who::Hub, "GET", &uri, None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        body
    }

    /// A confirmed packing plan for this container.
    async fn plan(&self, awbs: &[&Awb]) -> Uuid {
        let id = Uuid::new_v4();
        let placements: Vec<Value> = awbs.iter().map(|a| json!({
            "awb": a.as_str(), "x": 0, "y": 0, "z": 0, "length_cm": 1, "width_cm": 1, "height_cm": 1,
            "weight_g": 1, "estimated": false, "rotated": false,
        })).collect();
        sqlx::query(
            "INSERT INTO hub_ops.truck_specs
                 (id, tenant_id, name, interior_length_cm, interior_width_cm, interior_height_cm, max_payload_kg)
             VALUES ($1, $2, 'FCL40', 1, 1, 1, 1)")
            .bind(id).bind(self.w.tenant).execute(&self.w.db.pool).await.expect("spec");
        sqlx::query(
            "INSERT INTO hub_ops.consolidation_plans
                 (id, tenant_id, hub_id, truck_spec_id, container_id, status, placements, piece_count)
             VALUES ($1, $2, $3, $1, $4, 'confirmed', $5, $6)")
            .bind(id).bind(self.w.tenant).bind(self.w.hub).bind(self.container)
            .bind(json!(placements)).bind(i32::try_from(awbs.len()).expect("few"))
            .execute(&self.w.db.pool).await.expect("plan");
        id
    }

    async fn plan_scan(&self, plan: Uuid, scan: &str) -> (StatusCode, Value) {
        self.w.post(Who::Hub, &format!("/v1/consolidation/plans/{plan}/scan"), json!({"awb": scan})).await
    }

    async fn plan_status(&self, plan: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM hub_ops.consolidation_plans WHERE id = $1")
            .bind(plan).fetch_one(&self.w.db.pool).await.expect("plan status")
    }

    fn sent(&self, topic: &str) -> usize {
        self.w.feed.sent.lock().unwrap().iter().filter(|(t, _)| t == topic).count()
    }
}

// ── loading ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_scan_puts_the_box_on_the_manifest() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 3).await;
    // Without dashes and in lower case, as some scanners send it.
    let scan = ChildAwb::new(&m, 2).expect("piece").barcode_str().to_lowercase();
    let (st, body) = d.load(&scan).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["piece_awb"], json!(piece(&m, 2)));
    assert_eq!(body["master_awb"], json!(m.as_str()));
    assert_eq!((&body["loaded_pieces"], &body["expected_pieces"]), (&json!(1), &json!(3)));
    assert_eq!(d.masters(d.container).await, [m.as_str()]);
    let stored: (String, String, i16, bool) = sqlx::query_as(
        "SELECT piece_awb, master_awb, expected_pieces, loaded_by IS NOT NULL FROM hub_ops.container_loose_pieces")
        .fetch_one(&d.w.db.pool).await.expect("row");
    assert_eq!(stored, (piece(&m, 2), m.to_string(), 3, true));

    d.load(&piece(&m, 1)).await;
    assert_eq!(d.masters(d.container).await, [m.as_str()], "the shipment is listed once");
    let view = d.view().await;
    assert_eq!(view["status"], "planning");
    assert_eq!(view["shipments"], json!([{
        "master_awb": m.as_str(), "expected_pieces": 3, "loaded_pieces": 2,
        "pieces": [piece(&m, 1), piece(&m, 2)],
    }]));
    d.done().await;
}

#[tokio::test]
async fn the_shipment_label_works_for_a_single_box() {
    let Some(d) = dock().await else { return };
    let (one, _) = d.shipment(1, 1).await;
    let (st, body) = d.load(one.as_str()).await;
    assert_eq!((st, &body["piece_awb"]), (StatusCode::OK, &json!(piece(&one, 1))), "{body}");
    let (three, _) = d.shipment(2, 3).await;
    let (st, body) = d.load(three.as_str()).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "scan_each_box"));
    assert_eq!(body["error"]["message"], "This shipment has 3 boxes. Scan the label on each box.");
    d.done().await;
}

#[tokio::test]
async fn box_4_of_3_is_refused() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 3).await;
    let (st, body) = d.load(&piece(&m, 4)).await;
    assert_eq!((st, code(&body)), (StatusCode::UNPROCESSABLE_ENTITY, "no_such_box"), "{body}");
    let (st, body) = d.load("hello").await;
    assert_eq!((st, code(&body)), (StatusCode::UNPROCESSABLE_ENTITY, "not_a_label"), "{body}");
    assert_eq!(d.on_board(d.container).await, 0);
    d.done().await;
}

#[tokio::test]
async fn an_unknown_number_of_boxes_is_refused() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 1).await;
    d.n.old_orders.store(true, Ordering::SeqCst);
    let (st, body) = d.load(&piece(&m, 1)).await;
    assert_eq!((st, code(&body)), (StatusCode::SERVICE_UNAVAILABLE, "piece_count_unavailable"), "{body}");
    assert_eq!(d.on_board(d.container).await, 0);
    d.done().await;
}

#[tokio::test]
async fn a_repeated_scan_changes_nothing() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 2).await;
    assert_eq!(d.load(&piece(&m, 1)).await.0, StatusCode::OK);
    let (st, body) = d.load(&piece(&m, 1)).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "already_loaded"), "{body}");
    assert_eq!(d.on_board(d.container).await, 1);
    d.done().await;
}

#[tokio::test]
async fn a_box_never_received_here_is_refused() {
    let Some(d) = dock().await else { return };
    let never = awb(1);
    let (st, body) = d.load(&piece(&never, 1)).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "not_in_hub"), "{body}");

    let (elsewhere, _) = d.shipment(2, 1).await;
    d.run(&format!("INSERT INTO hub_ops.hubs (id, tenant_id, name) VALUES ('{}', '{}', 'Sharjah')", Uuid::from_u128(7), d.w.tenant)).await;
    d.run(&format!("UPDATE hub_ops.parcel_inductions SET hub_id = '{}'", Uuid::from_u128(7))).await;
    let (st, body) = d.load(&piece(&elsewhere, 1)).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "not_in_hub"), "{body}");
    assert_eq!(d.on_board(d.container).await, 0);
    d.done().await;
}

#[tokio::test]
async fn unpaid_or_without_pickup_is_refused() {
    let Some(d) = dock().await else { return };
    let (owing, owing_id) = d.shipment(1, 1).await;
    let (unproven, unproven_id) = d.shipment(2, 1).await;
    d.n.unpaid.lock().unwrap().insert(owing_id);
    d.n.no_pickup.lock().unwrap().insert(unproven_id);
    let (st, body) = d.load(&piece(&owing, 1)).await;
    assert_eq!((st, code(&body)), (StatusCode::PAYMENT_REQUIRED, "billing_clearance_required"), "{body}");
    let (st, body) = d.load(&piece(&unproven, 1)).await;
    assert_eq!((st, code(&body)), (StatusCode::UNPROCESSABLE_ENTITY, "pop_required"), "{body}");
    assert_eq!(d.on_board(d.container).await, 0);
    d.done().await;
}

#[tokio::test]
async fn a_parcel_given_to_a_microhub_is_refused() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 1).await;
    assert_eq!(d.w.assign(m.as_str(), "a").await.0, StatusCode::CREATED);
    let (st, body) = d.load(&piece(&m, 1)).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "parcel_with_store"), "{body}");
    assert_eq!(body["error"]["awbs"], json!([m.as_str()]));
    d.done().await;
}

#[tokio::test]
async fn a_box_in_an_open_container_cannot_join_another() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 1).await;
    let other = d.container("planning").await;
    assert_eq!(d.load_into(other, &piece(&m, 1)).await.0, StatusCode::OK);
    for status in ["planning", "manifested", "in_transit", "released"] {
        d.set_status(other, status).await;
        let (st, body) = d.load(&piece(&m, 1)).await;
        assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "loaded_elsewhere"), "{status}: {body}");
        let message = body["error"]["message"].as_str().expect("message");
        assert!(message.contains(&other.to_string()[..8]), "{message}");
    }
    assert_eq!(d.on_board(d.container).await, 0);
    d.done().await;
}

#[tokio::test]
async fn a_box_on_a_loaded_pallet_cannot_be_loaded_again() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 1).await;
    let (other, pallet) = (d.container("in_transit").await, Uuid::new_v4());
    d.run(&format!("INSERT INTO hub_ops.pallets (id, tenant_id, origin_hub_id, status, total_weight_grams)
        VALUES ('{pallet}', '{}', '{}', 'sealed', 1)", d.w.tenant, d.w.hub)).await;
    d.run(&format!("INSERT INTO hub_ops.pallet_pieces (pallet_id, tenant_id, piece_awb)
        VALUES ('{pallet}', '{}', '{}')", d.w.tenant, piece(&m, 1))).await;
    d.run(&format!("INSERT INTO hub_ops.container_pallets (container_id, pallet_id, tenant_id)
        VALUES ('{other}', '{pallet}', '{}')", d.w.tenant)).await;
    assert_eq!(code(&d.load(&piece(&m, 1)).await.1), "loaded_elsewhere");
    d.done().await;
}

#[tokio::test]
async fn a_box_from_a_finished_road_leg_loads_again() {
    let Some(d) = dock().await else { return };
    for (seq, finished) in [(1, "delivered"), (2, "deconsolidated")] {
        let (m, _) = d.shipment(seq, 1).await;
        let road = d.container("planning").await;
        assert_eq!(d.load_into(road, &piece(&m, 1)).await.0, StatusCode::OK);
        d.set_status(road, finished).await;
        let (st, body) = d.load(&piece(&m, 1)).await;
        assert_eq!(st, StatusCode::OK, "{finished}: {body}");
        assert_eq!(d.on_board(road).await, 1, "the road leg keeps its record");
    }
    d.done().await;
}

#[tokio::test]
async fn a_closed_container_takes_nothing() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 2).await;
    d.load(&piece(&m, 1)).await;
    for status in ["manifested", "loading", "sealed", "in_transit", "arrived_at_port", "customs", "released", "deconsolidated", "delivered"] {
        d.set_status(d.container, status).await;
        assert_eq!(code(&d.load(&piece(&m, 2)).await.1), "container_closed", "{status}");
        assert_eq!(code(&d.unload(&piece(&m, 1)).await.1), "container_closed", "{status}");
    }
    assert_eq!(d.on_board(d.container).await, 1);
    d.done().await;
}

#[tokio::test]
async fn taking_the_last_box_off_removes_the_shipment() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 2).await;
    d.load(&piece(&m, 1)).await;
    d.load(&piece(&m, 2)).await;
    assert_eq!(d.unload(&piece(&m, 1)).await.0, StatusCode::OK);
    assert_eq!(d.masters(d.container).await, [m.as_str()]);
    let (st, body) = d.unload(&piece(&m, 1)).await;
    assert_eq!((st, code(&body)), (StatusCode::NOT_FOUND, "not_loaded"), "{body}");
    assert_eq!(d.unload(&piece(&m, 2)).await.0, StatusCode::OK);
    assert!(d.masters(d.container).await.is_empty());
    d.done().await;
}

#[tokio::test]
async fn another_company_sees_404_and_writes_nothing() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 1).await;
    let base = format!("/v1/containers/{}", d.container);
    let pallet = d.pallet("sealed", &[piece(&m, 1)]).await;
    let body = json!({"awb": piece(&m, 1), "piece_awb": piece(&m, 1), "master_awb": m.as_str(), "pallet_id": pallet, "master_awbs": []});
    for (method, path) in [
        ("GET", "loading"), ("POST", "pieces"), ("POST", "unload"), ("POST", "load-loose-piece"),
        ("POST", "load-pallet"), ("POST", "finalise"), ("POST", "reopen"), ("PUT", "depart"),
    ] {
        let body = (method != "GET").then(|| body.clone());
        let (st, reply) = d.w.send(Uuid::new_v4(), Who::Hub, method, &format!("{base}/{path}"), body).await;
        assert_eq!((st, code(&reply)), (StatusCode::NOT_FOUND, "NOT_FOUND"), "{path}: {reply}");
    }
    let (st, reply) = d.w.send(Uuid::new_v4(), Who::Hub, "POST", &format!("/v1/pallets/{pallet}/load"), Some(json!({"container_id": d.container}))).await;
    assert_eq!((st, code(&reply)), (StatusCode::NOT_FOUND, "NOT_FOUND"), "{reply}");
    // A pallet that is not the caller's, into the caller's own container.
    let (st, reply) = d.w.post(Who::Hub, &format!("{base}/load-pallet"), json!({"pallet_id": Uuid::new_v4(), "master_awbs": []})).await;
    assert_eq!((st, code(&reply)), (StatusCode::NOT_FOUND, "NOT_FOUND"), "{reply}");
    assert_eq!(d.on_board(d.container).await, 0);
    assert_eq!(d.w.count("SELECT count(*) FROM hub_ops.container_pallets").await, 0);
    assert_eq!(d.status(d.container).await, "planning");
    d.done().await;
}

#[tokio::test]
async fn a_partner_login_is_refused() {
    let Some(d) = dock().await else { return };
    let base = format!("/v1/containers/{}", d.container);
    for (method, path) in [("GET", "loading"), ("POST", "pieces"), ("POST", "unload"), ("POST", "reopen")] {
        let body = (method == "POST").then(|| json!({"awb": "x"}));
        for who in [Who::Partner(Uuid::new_v4()), Who::Driver] {
            let st = d.w.send(d.w.tenant, who, method, &format!("{base}/{path}"), body.clone()).await.0;
            assert_eq!(st, StatusCode::FORBIDDEN, "{path}");
        }
    }
    d.done().await;
}

/// The older route loads through the same checks.
#[tokio::test]
async fn the_older_route_checks_the_same() {
    let Some(d) = dock().await else { return };
    let (m, id) = d.shipment(1, 1).await;
    let uri = format!("/v1/containers/{}/load-loose-piece", d.container);
    let body = json!({"piece_awb": piece(&m, 1), "master_awb": m.as_str()});
    d.n.unpaid.lock().unwrap().insert(id);
    let (st, reply) = d.w.post(Who::Hub, &uri, body.clone()).await;
    assert_eq!((st, code(&reply)), (StatusCode::PAYMENT_REQUIRED, "billing_clearance_required"), "{reply}");
    d.n.unpaid.lock().unwrap().clear();
    assert_eq!(d.w.post(Who::Hub, &uri, body).await.0, StatusCode::OK);
    assert_eq!(d.on_board(d.container).await, 1);
    d.done().await;
}

// ── pallets ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_pallet_joins_only_an_open_container() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 1).await;
    let pallet = d.pallet("sealed", &[piece(&m, 1)]).await;
    for status in ["manifested", "sealed", "arrived_at_port", "deconsolidated"] {
        d.set_status(d.container, status).await;
        for (st, body) in d.load_pallet_both_ways(pallet).await {
            assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "container_closed"), "{status}: {body}");
        }
    }
    assert_eq!(d.w.count("SELECT count(*) FROM hub_ops.container_pallets").await, 0);
    d.done().await;
}

/// What the pallet carries is checked, whatever the caller says is on it.
#[tokio::test]
async fn a_pallet_is_checked_by_what_it_carries() {
    let Some(d) = dock().await else { return };
    let (owing, owing_id) = d.shipment(1, 1).await;
    let (unproven, unproven_id) = d.shipment(2, 1).await;
    d.n.unpaid.lock().unwrap().insert(owing_id);
    d.n.no_pickup.lock().unwrap().insert(unproven_id);
    let (never, elsewhere) = (awb(3), d.shipment(4, 1).await.0);
    let other = d.container("in_transit").await;
    d.run(&format!("INSERT INTO hub_ops.container_loose_pieces (container_id, tenant_id, piece_awb)
        VALUES ('{other}', '{}', '{}')", d.w.tenant, piece(&elsewhere, 1))).await;
    for (master, status, reason) in [
        (&owing, StatusCode::PAYMENT_REQUIRED, "billing_clearance_required"),
        (&unproven, StatusCode::UNPROCESSABLE_ENTITY, "pop_required"),
        (&never, StatusCode::CONFLICT, "not_in_hub"),
        (&elsewhere, StatusCode::CONFLICT, "loaded_elsewhere"),
    ] {
        let pallet = d.pallet("sealed", &[piece(master, 1)]).await;
        for (st, body) in d.load_pallet_both_ways(pallet).await {
            assert_eq!((st, code(&body)), (status, reason), "{body}");
        }
    }
    let (fine, _) = d.shipment(5, 1).await;
    for (st, body) in d.load_pallet_both_ways(d.pallet("open", &[piece(&fine, 1)]).await).await {
        assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "pallet_not_sealed"), "{body}");
    }
    assert_eq!(d.w.count(&format!("SELECT count(*) FROM hub_ops.container_pallets WHERE container_id = '{}'", d.container)).await, 0);
    d.done().await;
}

#[tokio::test]
async fn a_loaded_pallet_lists_its_shipments() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 1).await;
    let pallet = d.pallet("sealed", &[piece(&m, 1)]).await;
    let [(first, _), (second, body)] = d.load_pallet_both_ways(pallet).await;
    assert_eq!(first, StatusCode::OK);
    assert_eq!((second, code(&body)), (StatusCode::CONFLICT, "already_loaded"), "{body}");
    assert_eq!(d.masters(d.container).await, [m.as_str()]);
    d.done().await;
}

// ── closing ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn closing_needs_every_box() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 3).await;
    d.load(&piece(&m, 1)).await;
    d.load(&piece(&m, 2)).await;
    let (st, body) = d.close().await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "part_loaded"), "{body}");
    assert_eq!(body["error"]["awbs"], json!([m.as_str()]));
    assert_eq!(body["error"]["message"], "Some shipments are missing boxes.");
    assert_eq!(d.status(d.container).await, "planning");
    d.load(&piece(&m, 3)).await;
    let (st, body) = d.close().await;
    assert_eq!((st, &body["status"]), (StatusCode::OK, &json!("manifested")), "{body}");
    assert_eq!(d.status(d.container).await, "manifested");
    let (st, body) = d.close().await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "not_open"), "{body}");
    d.done().await;
}

#[tokio::test]
async fn an_empty_container_cannot_close() {
    let Some(d) = dock().await else { return };
    let (st, body) = d.close().await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "container_empty"), "{body}");
    d.done().await;
}

#[tokio::test]
async fn closing_checks_payment_and_pickup_again() {
    let Some(d) = dock().await else { return };
    let (m, id) = d.shipment(1, 1).await;
    d.load(m.as_str()).await;
    d.n.unpaid.lock().unwrap().insert(id);
    let (st, body) = d.close().await;
    assert_eq!((st, code(&body)), (StatusCode::PAYMENT_REQUIRED, "billing_clearance_required"), "{body}");
    assert_eq!(body["error"]["awbs"], json!([m.as_str()]));
    d.n.unpaid.lock().unwrap().clear();
    d.n.no_pickup.lock().unwrap().insert(id);
    let (st, body) = d.close().await;
    assert_eq!((st, code(&body)), (StatusCode::UNPROCESSABLE_ENTITY, "pop_required"), "{body}");
    assert_eq!(body["error"]["awbs"], json!([m.as_str()]));
    d.n.no_pickup.lock().unwrap().clear();
    assert_eq!(d.w.assign(m.as_str(), "a").await.0, StatusCode::CREATED);
    let (st, body) = d.close().await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "parcel_with_store"), "{body}");
    assert_eq!(d.status(d.container).await, "planning");
    d.done().await;
}

#[tokio::test]
async fn a_scan_during_closing_is_refused_or_included() {
    let Some(d) = dock().await else { return };
    let (first, _) = d.shipment(1, 1).await;
    for round in 0..20 {
        let container = d.container("planning").await;
        // Kept in finished containers, so it can start every round.
        assert_eq!(d.load_into(container, first.as_str()).await.0, StatusCode::OK);
        let (late, _) = d.shipment(100 + round, 1).await;
        let close = format!("/v1/containers/{container}/finalise");
        let ((loaded, body), (closed, reply)) = tokio::join!(
            d.load_into(container, late.as_str()),
            d.w.post(Who::Hub, &close, json!({})),
        );
        assert_eq!(closed, StatusCode::OK, "{reply}");
        if loaded == StatusCode::OK {
            assert_eq!(d.on_board(container).await, 2);
            assert_eq!(d.masters(container).await.len(), 2);
        } else {
            assert_eq!(code(&body), "container_closed", "{body}");
            assert_eq!(d.on_board(container).await, 1);
        }
        d.set_status(container, "delivered").await;
    }
    d.done().await;
}

#[tokio::test]
async fn reopen_then_take_off_then_close() {
    let Some(d) = dock().await else { return };
    let (stuck, id) = d.shipment(1, 1).await;
    let (fine, _) = d.shipment(2, 1).await;
    d.load(stuck.as_str()).await;
    d.load(fine.as_str()).await;
    assert_eq!(d.close().await.0, StatusCode::OK);
    d.n.unpaid.lock().unwrap().insert(id);
    let (st, body) = d.depart(json!({})).await;
    assert_eq!((st, code(&body)), (StatusCode::PAYMENT_REQUIRED, "billing_clearance_required"), "{body}");
    assert_eq!(body["error"]["awbs"], json!([stuck.as_str()]));
    let (st, body) = d.reopen().await;
    assert_eq!((st, &body["status"]), (StatusCode::OK, &json!("planning")), "{body}");
    assert_eq!(d.unload(&piece(&stuck, 1)).await.0, StatusCode::OK);
    assert_eq!(d.close().await.0, StatusCode::OK);
    assert_eq!(d.depart(json!({})).await.0, StatusCode::OK);
    d.done().await;
}

// ── departing ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_container_that_left_cannot_reopen() {
    let Some(d) = dock().await else { return };
    for status in ["planning", "sealed", "in_transit", "delivered"] {
        d.set_status(d.container, status).await;
        let (st, body) = d.reopen().await;
        assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "not_closed"), "{status}: {body}");
        assert_eq!(d.status(d.container).await, status);
    }
    d.done().await;
}

#[tokio::test]
async fn a_parcel_that_comes_back_can_be_received_and_loaded_again() {
    let Some(mut d) = dock().await else { return };
    let (a, a_id) = d.shipment(1, 1).await;
    d.load(a.as_str()).await;
    d.close().await;
    assert_eq!(d.depart(json!({})).await.0, StatusCode::OK);

    // Twice: one parcel, received once more.
    let scan = json!({"hub_id": d.w.hub, "shipment_id": a_id, "tracking_number": a.as_str()});
    for _ in 0..2 {
        let (st, body) = d.w.post(Who::Hub, "/v1/hubs/induct", scan.clone()).await;
        assert_eq!(st, StatusCode::CREATED, "{body}");
    }
    let here = format!("SELECT count(*) FROM hub_ops.parcel_inductions WHERE shipment_id = '{a_id}' AND status = 'inducted'");
    assert_eq!(d.w.count(&here).await, 1);

    d.set_status(d.container, "delivered").await;
    d.container = d.container("planning").await;
    let (st, body) = d.load(a.as_str()).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    d.close().await;
    let (st, body) = d.depart(json!({})).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    d.done().await;
}

#[tokio::test]
async fn departing_clears_the_origin_hub() {
    let Some(d) = dock().await else { return };
    let (a, a_id) = d.shipment(1, 1).await;
    let (b, _) = d.shipment(2, 1).await;
    let (stays, _) = d.shipment(3, 1).await;
    let sharjah = Uuid::from_u128(7);
    d.run(&format!("INSERT INTO hub_ops.hubs (id, tenant_id, name, current_load) VALUES ('{sharjah}', '{}', 'Sharjah', 5)", d.w.tenant)).await;
    d.run(&format!("INSERT INTO hub_ops.parcel_inductions (id, tenant_id, hub_id, shipment_id, tracking_number, status)
        VALUES (gen_random_uuid(), '{}', '{sharjah}', '{a_id}', '{a}', 'inducted')", d.w.tenant)).await;
    d.run(&format!("UPDATE hub_ops.hubs SET current_load = 3 WHERE id = '{}'", d.w.hub)).await;
    d.load(a.as_str()).await;
    d.load(b.as_str()).await;
    let (st, body) = d.depart(json!({})).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "not_closed"), "{body}");
    d.close().await;
    let (st, body) = d.depart(json!({})).await;
    assert_eq!((st, &body["status"]), (StatusCode::OK, &json!("in_transit")), "{body}");
    assert!(body["departed_at"].is_string());

    let here = format!("hub_id = '{}'", d.w.hub);
    let gone = format!("SELECT count(*) FROM hub_ops.parcel_inductions WHERE {here} AND status = 'dispatched' AND dispatched_at IS NOT NULL");
    assert_eq!(d.w.count(&gone).await, 2);
    assert_eq!(d.w.count(&format!("SELECT count(*) FROM hub_ops.parcel_inductions WHERE tracking_number = '{stays}' AND status = 'inducted'")).await, 1);
    assert_eq!(d.w.count(&format!("SELECT count(*) FROM hub_ops.parcel_inductions WHERE hub_id = '{sharjah}' AND status = 'inducted'")).await, 1);
    let load = |hub: Uuid| format!("SELECT current_load::bigint FROM hub_ops.hubs WHERE id = '{hub}'");
    assert_eq!(d.w.count(&load(d.w.hub)).await, 1);
    assert_eq!(d.w.count(&load(sharjah)).await, 5);
    assert_eq!(d.sent(topics::CONTAINER_DEPARTED), 1);

    // Twice: refused, and nothing is counted again.
    let (st, body) = d.depart(json!({})).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "not_closed"), "{body}");
    assert_eq!(d.w.count(&load(d.w.hub)).await, 1);
    assert_eq!(d.sent(topics::CONTAINER_DEPARTED), 1);
    d.done().await;
}

#[tokio::test]
async fn a_bill_of_lading_is_kept() {
    let Some(d) = dock().await else { return };
    for (seq, sent, kept) in [
        (1, json!({}), "MBL-1"),
        (2, json!({"carrier_ref": "  "}), "MBL-1"),
        (3, json!({"carrier_ref": " MBL-2 ", "eta": "2027-01-20T00:00:00Z"}), "MBL-2"),
    ] {
        d.set_status(d.container, "planning").await;
        d.run(&format!("UPDATE hub_ops.containers SET carrier_ref = 'MBL-1' WHERE id = '{}'", d.container)).await;
        let (m, _) = d.shipment(seq, 1).await;
        d.load(m.as_str()).await;
        d.close().await;
        let (st, body) = d.depart(sent).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(d.view().await["carrier_ref"], kept);
    }
    assert_eq!(d.view().await["estimated_arrival"], "2027-01-20T00:00:00Z");
    d.done().await;
}

/// A container filled before its boxes were checked: a box no hub received is
/// not waved through.
#[tokio::test]
async fn a_box_never_received_does_not_depart() {
    let Some(d) = dock().await else { return };
    let never = awb(1);
    d.run(&format!("INSERT INTO hub_ops.container_loose_pieces (container_id, tenant_id, piece_awb)
        VALUES ('{}', '{}', '{}')", d.container, d.w.tenant, piece(&never, 1))).await;
    d.set_status(d.container, "manifested").await;
    let (st, body) = d.depart(json!({})).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "not_in_hub"), "{body}");
    assert_eq!(body["error"]["awbs"], json!([never.as_str()]));
    d.done().await;
}

/// Given to a MicroHub at the same moment: it leaves one way, not both.
#[tokio::test]
async fn a_parcel_leaves_in_the_container_or_with_the_microhub() {
    let Some(d) = dock().await else { return };
    for round in 1..=8 {
        let container = d.container("planning").await;
        let (m, _) = d.shipment(round, 1).await;
        assert_eq!(d.load_into(container, m.as_str()).await.0, StatusCode::OK);
        d.set_status(container, "manifested").await;
        let uri = format!("/v1/containers/{container}/depart");
        let name = format!("r{round}");
        let (left, given) = tokio::join!(
            d.w.send(d.w.tenant, Who::Hub, "PUT", &uri, Some(json!({}))),
            d.w.assign(m.as_str(), &name),
        );
        assert!((left.0 == StatusCode::OK) != (given.0 == StatusCode::CREATED), "{left:?} {given:?}");
    }
    d.done().await;
}

#[tokio::test]
async fn a_loaded_container_goes_the_whole_way() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 2).await;
    d.load(&piece(&m, 1)).await;
    d.load(&piece(&m, 2)).await;
    assert_eq!(d.close().await.0, StatusCode::OK);
    assert_eq!(d.depart(json!({})).await.0, StatusCode::OK);
    for (step, body) in [
        ("arrive-at-port", json!({})),
        ("enter-customs", json!({})),
        ("clear-customs", json!({})),
        ("deconsolidate", json!({"destination_zone": "NCR"})),
    ] {
        let (st, reply) = d.w.post(Who::Hub, &format!("/v1/containers/{}/{step}", d.container), body).await;
        assert_eq!(st, StatusCode::OK, "{step}: {reply}");
    }
    assert_eq!(d.status(d.container).await, "deconsolidated");
    assert_eq!(d.on_board(d.container).await, 2);
    d.done().await;
}

// ── packing plans ────────────────────────────────────────────────────────────

#[tokio::test]
async fn finishing_a_plan_leaves_the_container_open() {
    let Some(d) = dock().await else { return };
    let (a, _) = d.shipment(1, 1).await;
    let (b, _) = d.shipment(2, 1).await;
    let plan = d.plan(&[&a, &b]).await;
    let (st, body) = d.plan_scan(plan, a.as_str()).await;
    assert_eq!((st, &body["plan_status"], &body["loaded_count"]), (StatusCode::OK, &json!("confirmed"), &json!(1)), "{body}");
    assert_eq!(d.sent(topics::CONSOLIDATION_PLAN_LOADED), 0);
    let (st, body) = d.plan_scan(plan, &piece(&b, 1)).await;
    assert_eq!((st, &body["plan_status"], &body["loaded_count"]), (StatusCode::OK, &json!("loaded"), &json!(2)), "{body}");
    assert_eq!(body["awb"], json!(b.as_str()));
    assert_eq!(d.plan_status(plan).await, "loaded");
    assert_eq!(d.status(d.container).await, "planning");
    assert_eq!(d.on_board(d.container).await, 2);
    assert_eq!(d.sent(topics::CONSOLIDATION_PLAN_LOADED), 1);

    // The last scan sent again after a lost answer.
    let (st, body) = d.plan_scan(plan, &piece(&b, 1)).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "already_loaded"), "{body}");
    assert_eq!(d.sent(topics::CONSOLIDATION_PLAN_LOADED), 1);
    d.done().await;
}

#[tokio::test]
async fn a_plan_parcel_counts_once_all_its_boxes_are_in() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 2).await;
    let plan = d.plan(&[&m]).await;
    let (_, first) = d.plan_scan(plan, &piece(&m, 1)).await;
    assert_eq!((&first["awb_complete"], &first["loaded_count"]), (&json!(false), &json!(0)), "{first}");
    assert_eq!((&first["loaded_pieces"], &first["expected_pieces"]), (&json!(1), &json!(2)));
    let (_, second) = d.plan_scan(plan, &piece(&m, 2)).await;
    assert_eq!((&second["awb_complete"], &second["loaded_count"]), (&json!(true), &json!(1)), "{second}");
    d.done().await;
}

#[tokio::test]
async fn loading_page_scans_move_the_plan_too() {
    let Some(d) = dock().await else { return };
    let (a, _) = d.shipment(1, 1).await;
    let (b, _) = d.shipment(2, 1).await;
    let plan = d.plan(&[&a, &b]).await;
    assert_eq!(d.load(a.as_str()).await.0, StatusCode::OK);
    let (_, body) = d.plan_scan(plan, b.as_str()).await;
    assert_eq!(body["loaded_count"], json!(2), "{body}");
    d.done().await;
}

#[tokio::test]
async fn the_loading_page_finishing_a_plan_sends_the_same_news() {
    let Some(d) = dock().await else { return };
    let (a, _) = d.shipment(1, 1).await;
    let plan = d.plan(&[&a]).await;
    assert_eq!(d.load(a.as_str()).await.0, StatusCode::OK);
    assert_eq!(d.plan_status(plan).await, "loaded");
    assert_eq!(d.sent(topics::CONSOLIDATION_PLAN_LOADED), 1);
    d.done().await;
}

#[tokio::test]
async fn a_parcel_outside_the_plan() {
    let Some(d) = dock().await else { return };
    let (a, _) = d.shipment(1, 1).await;
    let (extra, _) = d.shipment(2, 1).await;
    let plan = d.plan(&[&a]).await;
    let (st, body) = d.plan_scan(plan, extra.as_str()).await;
    assert_eq!((st, code(&body)), (StatusCode::UNPROCESSABLE_ENTITY, "AWB_NOT_IN_PLAN"), "{body}");
    assert_eq!(d.load(extra.as_str()).await.0, StatusCode::OK);
    assert_eq!(d.w.count("SELECT count(*) FROM hub_ops.consolidation_plan_loadings").await, 0);

    d.run("UPDATE hub_ops.consolidation_plans SET status = 'draft'").await;
    let (st, body) = d.plan_scan(plan, a.as_str()).await;
    assert_eq!((st, code(&body)), (StatusCode::CONFLICT, "PLAN_NOT_CONFIRMED"), "{body}");
    let foreign = d.w.send(Uuid::new_v4(), Who::Hub, "POST", &format!("/v1/consolidation/plans/{plan}/scan"), Some(json!({"awb": a.as_str()}))).await;
    assert_eq!(foreign.0, StatusCode::NOT_FOUND);
    d.done().await;
}

#[tokio::test]
async fn taking_a_box_off_reopens_a_finished_plan() {
    let Some(d) = dock().await else { return };
    let (m, _) = d.shipment(1, 2).await;
    let plan = d.plan(&[&m]).await;
    d.load(&piece(&m, 1)).await;
    d.load(&piece(&m, 2)).await;
    assert_eq!(d.plan_status(plan).await, "loaded");
    assert_eq!(d.unload(&piece(&m, 2)).await.0, StatusCode::OK);
    assert_eq!(d.plan_status(plan).await, "confirmed");
    assert_eq!(d.w.count("SELECT count(*) FROM hub_ops.consolidation_plan_loadings").await, 0);
    d.done().await;
}
