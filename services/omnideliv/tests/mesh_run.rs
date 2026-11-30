//! A complete mesh run against a real database, with a stubbed Claude.
//!
//! The test whose absence let the mesh ship without its orchestration method:
//! every unit test called `plan_workers` or `reconcile_results` directly, so
//! nothing noticed there was no way to run the phases in order. Here the real
//! `MeshRunner` drives the real `BasketServiceAdapter` over a real
//! `PgBasketRepository`; only Claude and the catalog are stubbed.
//!
//! Skipped when DATABASE_URL is unset (fatal when CI is set, see
//! `database_url`).

use std::sync::{Arc, Mutex};

use sqlx::postgres::PgPoolOptions;
use sqlx::Row;
use tokio::sync::mpsc;
use uuid::Uuid;

use logisticos_agent_runtime::testing::StubClaude;
use logisticos_types::TenantId;
use omnideliv_mesh::tools::MeshCatalog;
use omnideliv_mesh::{ItemFacts, MeshConfig, MeshEvent, MeshRunner};

use logisticos_omnideliv::application::services::BasketService;
use logisticos_omnideliv::domain::entities::Order;
use logisticos_omnideliv::infrastructure::db::{
    PgBasketRepository, PgCatalogRepository, PgMeshSessionStore, PgVendorRepository,
};
use logisticos_omnideliv::infrastructure::external::BasketServiceAdapter;
use logisticos_omnideliv::infrastructure::messaging::OrderEvents;

fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set -- Postgres provisioning failed."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

struct EmptyCatalog;

#[async_trait::async_trait]
impl MeshCatalog for EmptyCatalog {
    async fn search(&self, _: Uuid, _: Uuid, _: &str, _: &[String], _: i64)
        -> anyhow::Result<serde_json::Value> { Ok(serde_json::json!({ "items": [] })) }
    async fn resolve_facts(&self, _: Uuid, _: &[Uuid]) -> anyhow::Result<Vec<ItemFacts>> { Ok(vec![]) }
    async fn vendors_near(&self, _: Uuid, _: &str, _: f64, _: f64, _: f64, _: i64)
        -> anyhow::Result<serde_json::Value> { Ok(serde_json::json!({ "vendors": [] })) }
    async fn courier_supply(&self, _: Uuid, _: f64, _: f64, _: f64)
        -> anyhow::Result<serde_json::Value> { Ok(serde_json::json!({ "available": 4 })) }
}

/// Records `basket.proposed` publishes; every other event is irrelevant here.
#[derive(Default)]
struct ProposedSpy(Mutex<Vec<(Uuid, Uuid, Uuid, usize)>>);

#[async_trait::async_trait]
impl OrderEvents for ProposedSpy {
    async fn order_placed(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
    async fn order_delivered(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
    async fn order_cancelled(&self, _: &Order, _: &str) -> anyhow::Result<()> { Ok(()) }
    async fn order_failed(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
    async fn order_refunded(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
    async fn basket_proposed(&self, t: Uuid, b: Uuid, c: Uuid, n: usize) -> anyhow::Result<()> {
        self.0.lock().unwrap().push((t, b, c, n));
        Ok(())
    }
    async fn vendor_leg_picked_up(&self, _: Uuid, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<()> { Ok(()) }
    async fn vendor_payout_accrued(&self, _: Uuid, _: Uuid, _: &str, _: i64) -> anyhow::Result<()> { Ok(()) }
}

#[tokio::test]
async fn a_mesh_run_persists_a_basket_and_reports_completion() {
    let Some(url) = database_url() else { return };

    let pool = PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO omnideliv, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(&url).await.expect("connect");

    logisticos_common::migrations::run(&pool, "omnideliv", &sqlx::migrate!("./migrations"))
        .await.expect("migrate");

    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let other_tenant = Uuid::new_v4();
    let customer = Uuid::new_v4();

    let baskets = Arc::new(BasketService::new(
        Arc::new(PgBasketRepository::new(pool.clone())),
        Arc::new(PgVendorRepository::new(pool.clone())),
        Arc::new(PgCatalogRepository::new(pool.clone())),
    ));
    let spy = Arc::new(ProposedSpy::default());
    let adapter = Arc::new(BasketServiceAdapter::new(baskets.clone()).with_events(spy.clone()));

    let runner = MeshRunner::new(
        Arc::new(StubClaude::new(vec![
            StubClaude::tool_call("t1", "decompose_intent", serde_json::json!({
                "sub_intents": [{"vertical": "grocery", "raw_text": "milk and eggs", "constraints": {}}]
            })),
            StubClaude::text("split"),
            StubClaude::tool_call("t2", "propose_lines", serde_json::json!({ "lines": [] })),
            StubClaude::text("nothing in stock"),
            StubClaude::tool_call("t3", "plan_route", serde_json::json!({
                "vendor_order": [], "flat_fee_cents": 4900, "total_minutes": 25
            })),
            StubClaude::text("planned"),
        ])),
        Arc::new(PgMeshSessionStore::new(pool.clone())),
        adapter,
        Arc::new(EmptyCatalog),
        MeshConfig::default(),
    );

    let (tx, mut rx) = mpsc::channel(64);
    runner.run(tenant.clone(), customer, "we're out of milk and eggs".into(), 14.5995, 120.9842, tx).await;

    let mut events = Vec::new();
    while let Ok(e) = rx.try_recv() { events.push(e); }

    let (basket_id, needs_review) = events.iter().find_map(|e| match e {
        MeshEvent::Completed { basket_id, needs_review } => Some((*basket_id, *needs_review)),
        _ => None,
    }).unwrap_or_else(|| panic!("the run must complete, got {events:?}"));

    // The basket is readable afterwards: a Completed event pointing at a basket
    // the customer cannot load is worse than a clean failure.
    let loaded = baskets.get(tenant.inner(), basket_id).await.expect("load").expect("basket exists");
    assert_eq!(loaded.id, basket_id);
    assert_eq!(loaded.customer_id, customer);
    assert_eq!(loaded.sub_intents.len(), 1, "the mesh sub-intent was persisted");

    // Linked to the run that made it, and that run is a real persisted session
    // of the same tenant -- not an invented uuid.
    let session_id = loaded.mesh_session_id.expect("a mesh basket carries its session id");
    let row = sqlx::query("SELECT tenant_id FROM omnideliv.agent_sessions WHERE id = $1")
        .bind(session_id).fetch_one(&pool).await.expect("the mesh session row exists");
    assert_eq!(row.get::<Uuid, _>("tenant_id"), tenant.inner());

    // Exactly one basket for this tenant, and one proposal event for it.
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM omnideliv.baskets WHERE tenant_id = $1")
        .bind(tenant.inner()).fetch_one(&pool).await.unwrap();
    assert_eq!(n, 1, "exactly one basket per run");
    assert_eq!(
        spy.0.lock().unwrap().as_slice(),
        &[(tenant.inner(), basket_id, customer, needs_review)],
        "basket.proposed fires once per run",
    );

    // Tenancy: another tenant can neither load the basket nor see any.
    assert!(baskets.get(other_tenant, basket_id).await.expect("query").is_none(),
            "a second tenant must not load the first tenant's basket");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM omnideliv.baskets WHERE tenant_id = $1")
        .bind(other_tenant).fetch_one(&pool).await.unwrap();
    assert_eq!(n, 0, "a second tenant sees no baskets");
}
