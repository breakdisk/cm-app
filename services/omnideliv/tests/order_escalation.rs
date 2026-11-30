//! `orders.escalated_at` (migration 0031): the once-only stamp, the clear, and
//! the ops queue, against a real Postgres.
//!
//! Requires a running Postgres: skipped locally when DATABASE_URL is unset,
//! fatal in CI where a missing database means the harness broke.

use uuid::Uuid;

use logisticos_omnideliv::domain::entities::{Basket, Order, OrderStatus};
use logisticos_omnideliv::domain::repositories::{BasketRepository, OrderRepository};
use logisticos_omnideliv::infrastructure::db::{PgBasketRepository, PgOrderRepository};

fn database_url() -> Option<String> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(url),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set — Postgres provisioning failed."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

async fn connect(url: &str) -> sqlx::PgPool {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO omnideliv, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(url).await.expect("connect");

    logisticos_common::migrations::run(&pool, "omnideliv", &sqlx::migrate!("./migrations"))
        .await.expect("migrate");
    pool
}

async fn an_awaiting_order(pool: &sqlx::PgPool, repo: &PgOrderRepository, tenant: Uuid) -> Order {
    let baskets = PgBasketRepository::new(pool.clone());
    let basket = Basket::new(tenant, Uuid::new_v4());
    baskets.save(&basket).await.expect("save basket");

    let mut order = Order::place(
        tenant, Uuid::new_v4(), basket.id, Uuid::new_v4(),
        vec![], 4_900, 0, 3_500, 14.5995, 120.9842,
    );
    order.status = OrderStatus::AwaitingCourier;
    repo.save(&order).await.expect("save order");
    order
}

#[tokio::test]
async fn the_stamp_is_applied_once_and_survives_saves() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let repo = PgOrderRepository::new(pool.clone());
    let tenant = Uuid::new_v4();
    let order = an_awaiting_order(&pool, &repo, tenant).await;

    let loaded = repo.find_by_id(tenant, order.id).await.unwrap().unwrap();
    assert!(loaded.escalated_at.is_none(), "a fresh order is not escalated");

    assert!(repo.mark_escalated(tenant, order.id).await.unwrap(), "first stamp wins");
    assert!(!repo.mark_escalated(tenant, order.id).await.unwrap(),
            "the second is a no-op: the sweep acts once");
    let stamped = repo.find_by_id(tenant, order.id).await.unwrap().unwrap();
    let first = stamped.escalated_at.expect("stamped");

    // `save` must neither erase nor move the stamp: the sweep and the courier
    // consumer both save orders they loaded earlier.
    repo.save(&stamped).await.unwrap();
    let after_save = repo.find_by_id(tenant, order.id).await.unwrap().unwrap();
    assert_eq!(after_save.escalated_at, Some(first));
    let mut stale = after_save.clone();
    stale.escalated_at = None;
    repo.save(&stale).await.unwrap();
    assert_eq!(
        repo.find_by_id(tenant, order.id).await.unwrap().unwrap().escalated_at,
        Some(first),
        "saving a stale copy must not clear the stamp"
    );
}

#[tokio::test]
async fn the_stamp_is_tenant_scoped() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let repo = PgOrderRepository::new(pool.clone());
    let tenant = Uuid::new_v4();
    let other = Uuid::new_v4();
    let order = an_awaiting_order(&pool, &repo, tenant).await;

    assert!(!repo.mark_escalated(other, order.id).await.unwrap());
    assert!(repo.mark_escalated(tenant, order.id).await.unwrap());
    assert!(repo.find_by_id(tenant, order.id).await.unwrap().unwrap().escalated_at.is_some());
}

#[tokio::test]
async fn an_order_that_found_a_courier_cannot_be_stamped() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let repo = PgOrderRepository::new(pool.clone());
    let tenant = Uuid::new_v4();
    let mut order = an_awaiting_order(&pool, &repo, tenant).await;

    order.status = OrderStatus::Collecting;
    repo.save(&order).await.unwrap();

    assert!(!repo.mark_escalated(tenant, order.id).await.unwrap(),
            "a claimed order must not be raised to ops by a stale sweep read");
}

#[tokio::test]
async fn the_queue_lists_only_this_tenants_escalated_waiting_orders_oldest_first() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let repo = PgOrderRepository::new(pool.clone());
    let tenant = Uuid::new_v4();

    let newer = an_awaiting_order(&pool, &repo, tenant).await;
    let older = an_awaiting_order(&pool, &repo, tenant).await;
    let unescalated = an_awaiting_order(&pool, &repo, tenant).await;
    let foreign = an_awaiting_order(&pool, &repo, Uuid::new_v4()).await;
    let mut claimed = an_awaiting_order(&pool, &repo, tenant).await;

    sqlx::query("UPDATE omnideliv.orders SET placed_at = NOW() - INTERVAL '2 hours' WHERE id = $1")
        .bind(older.id).execute(&pool).await.unwrap();

    for o in [&newer, &older] {
        assert!(repo.mark_escalated(tenant, o.id).await.unwrap());
    }
    assert!(repo.mark_escalated(foreign.tenant_id, foreign.id).await.unwrap());
    assert!(repo.mark_escalated(tenant, claimed.id).await.unwrap());
    claimed.status = OrderStatus::Collecting;
    repo.save(&claimed).await.unwrap();

    let queue = repo.list_escalated(tenant).await.unwrap();
    let ids: Vec<Uuid> = queue.iter().map(|r| r.id).collect();

    assert_eq!(ids, vec![older.id, newer.id], "oldest first; no other tenant, no claimed order");
    assert!(!ids.contains(&unescalated.id));
    assert_eq!(queue[0].payment_method, "cod");
    assert!(queue[0].last_reoffered_at.is_none());

    sqlx::query(
        "INSERT INTO omnideliv.order_telemetry_logs
             (id, order_id, tenant_id, event_type, server_timestamp, payload)
         VALUES ($1, $2, $3, 'courier.reoffered', NOW(), '{}')",
    )
    .bind(Uuid::new_v4()).bind(older.id).bind(tenant)
    .execute(&pool).await.unwrap();
    let queue = repo.list_escalated(tenant).await.unwrap();
    assert!(queue[0].last_reoffered_at.is_some(), "a re-offer is visible to ops");
    assert!(queue[1].last_reoffered_at.is_none());
    assert_eq!(queue[0].grand_total_cents, older.grand_total_cents);
}
