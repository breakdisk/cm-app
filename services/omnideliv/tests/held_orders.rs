//! The ops list of orders a courier is holding, against a real Postgres.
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

/// An order in `status`, placed `placed_min` ago and, when given, claimed
/// `claimed_min` ago.
async fn an_order(
    pool: &sqlx::PgPool,
    tenant: Uuid,
    status: OrderStatus,
    placed_min: i32,
    claimed_min: Option<i32>,
) -> Uuid {
    let repo = PgOrderRepository::new(pool.clone());
    let basket = Basket::new(tenant, Uuid::new_v4());
    PgBasketRepository::new(pool.clone()).save(&basket).await.expect("save basket");
    let mut order = Order::place(
        tenant, Uuid::new_v4(), basket.id, Uuid::new_v4(),
        vec![], 4_900, 0, 3_500, 14.5995, 120.9842,
    );
    order.status = status;
    repo.save(&order).await.expect("save order");
    sqlx::query("UPDATE omnideliv.orders SET placed_at = NOW() - make_interval(mins => $2) WHERE id = $1")
        .bind(order.id).bind(placed_min)
        .execute(pool).await.expect("age the order");
    if let Some(m) = claimed_min {
        claim_row(pool, tenant, order.id, m).await;
    }
    order.id
}

async fn claim_row(pool: &sqlx::PgPool, tenant: Uuid, order: Uuid, minutes_ago: i32) {
    sqlx::query(
        "INSERT INTO omnideliv.order_telemetry_logs
             (id, order_id, tenant_id, event_type, server_timestamp, payload)
         VALUES ($1, $2, $3, 'courier.claimed', NOW() - make_interval(mins => $4), '{}')",
    )
    .bind(Uuid::new_v4()).bind(order).bind(tenant).bind(minutes_ago)
    .execute(pool).await.expect("claim row");
}

#[tokio::test]
async fn lists_this_tenants_orders_held_long_enough_longest_first() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let repo = PgOrderRepository::new(pool.clone());
    let tenant = Uuid::new_v4();

    let collecting = an_order(&pool, tenant, OrderStatus::Collecting, 500, Some(90)).await;
    let delivering = an_order(&pool, tenant, OrderStatus::Delivering, 200, Some(120)).await;
    // A redelivered claim event appends again; the first one counts.
    claim_row(&pool, tenant, delivering, 1).await;
    // Placed long ago but claimed just now.
    an_order(&pool, tenant, OrderStatus::Collecting, 500, Some(5)).await;
    for status in [OrderStatus::AwaitingCourier, OrderStatus::Delivered, OrderStatus::Failed, OrderStatus::Cancelled] {
        an_order(&pool, tenant, status, 500, Some(400)).await;
    }
    an_order(&pool, Uuid::new_v4(), OrderStatus::Collecting, 500, Some(400)).await;

    let held = repo.list_held(tenant, 60).await.unwrap();

    let ids: Vec<Uuid> = held.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![delivering, collecting]);
    assert!(held.iter().all(|r| r.claimed_at.is_some() && !r.exception_open));
    assert_eq!(held[0].status, "delivering");
    assert_eq!(held[0].payment_method, "cod");
    assert_eq!(repo.list_held(tenant, 0).await.unwrap().len(), 3);
}

/// The claim write is best effort, so an order without one must still show.
#[tokio::test]
async fn an_order_with_no_recorded_claim_is_listed_by_when_it_was_placed() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let repo = PgOrderRepository::new(pool.clone());
    let tenant = Uuid::new_v4();
    let id = an_order(&pool, tenant, OrderStatus::Collecting, 90, None).await;

    let held = repo.list_held(tenant, 60).await.unwrap();

    assert_eq!(held.len(), 1);
    assert_eq!(held[0].id, id);
    assert!(held[0].claimed_at.is_none());
}

#[tokio::test]
async fn an_open_exception_is_flagged_and_a_table_order_is_left_out() {
    let Some(url) = database_url() else { return };
    let pool = connect(&url).await;
    let repo = PgOrderRepository::new(pool.clone());
    let tenant = Uuid::new_v4();
    let flagged = an_order(&pool, tenant, OrderStatus::Collecting, 90, Some(90)).await;
    let table = an_order(&pool, tenant, OrderStatus::Collecting, 90, Some(90)).await;
    sqlx::query("UPDATE omnideliv.orders SET exception_open_at = NOW() WHERE id = $1")
        .bind(flagged).execute(&pool).await.unwrap();
    sqlx::query(
        "UPDATE omnideliv.orders
            SET fulfilment = 'dine_in', delivery_fee_cents = 0, courier_trip_cents = 0,
                grand_total_cents = goods_total_cents + tip_cents
          WHERE id = $1",
    )
    .bind(table).execute(&pool).await.unwrap();

    let held = repo.list_held(tenant, 60).await.unwrap();

    assert_eq!(held.len(), 1);
    assert_eq!(held[0].id, flagged);
    assert!(held[0].exception_open);
}
