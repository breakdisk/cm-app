//! Web ordering against a real Postgres (migration 0039).
//!
//! Requires a running Postgres: skipped locally when DATABASE_URL is unset,
//! fatal in CI where a missing database means the harness broke.

use uuid::Uuid;

use logisticos_omnideliv::domain::entities::{
    Basket, Fulfilment, Order, OrderSource, OrderStatus, PaymentMethod, Vendor, VendorLeg,
    Vertical,
};
use logisticos_omnideliv::domain::repositories::{
    BasketRepository, OrderRepository, VendorRepository,
};
use logisticos_omnideliv::infrastructure::db::{
    PgBasketRepository, PgOrderRepository, PgVendorRepository,
};

async fn pool() -> Option<sqlx::PgPool> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL is unset while CI is set — Postgres provisioning failed."
        );
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .after_connect(|c, _| Box::pin(async move {
            sqlx::query("SET search_path TO omnideliv, public").execute(&mut *c).await?;
            Ok(())
        }))
        .connect(&url).await.expect("connect");
    logisticos_common::migrations::run(&pool, "omnideliv", &sqlx::migrate!("./migrations"))
        .await.expect("migrate");
    Some(pool)
}

async fn a_vendor(repo: &PgVendorRepository, tenant: Uuid) -> Vendor {
    let mut v = Vendor::new(
        tenant, Vertical::Restaurant, "Kanto".into(), "1 Rizal St".into(), 14.5, 121.0,
    );
    v.activate();
    repo.save(&v).await.expect("save vendor");
    v
}

async fn switch_of(repo: &PgVendorRepository, v: &Vendor) -> (bool, Option<String>) {
    let got = repo.find_by_id(v.tenant_id, v.id).await.expect("query").expect("exists");
    (got.web_ordering_enabled, got.web_ordering_tenant_slug)
}

#[tokio::test]
async fn a_new_vendor_does_not_take_web_orders() {
    let Some(pool) = pool().await else { return };
    let repo = PgVendorRepository::new(pool);
    let v = a_vendor(&repo, Uuid::new_v4()).await;
    assert_eq!(switch_of(&repo, &v).await, (false, None));
}

#[tokio::test]
async fn the_switch_is_set_and_cleared_by_its_own_tenant_only() {
    let Some(pool) = pool().await else { return };
    let repo = PgVendorRepository::new(pool);
    let v = a_vendor(&repo, Uuid::new_v4()).await;

    assert!(repo.set_web_ordering(v.tenant_id, v.id, Some("acme")).await.unwrap());
    assert_eq!(switch_of(&repo, &v).await, (true, Some("acme".into())));

    assert!(!repo.set_web_ordering(Uuid::new_v4(), v.id, None).await.unwrap());
    assert_eq!(switch_of(&repo, &v).await, (true, Some("acme".into())));

    assert!(repo.set_web_ordering(v.tenant_id, v.id, None).await.unwrap());
    assert_eq!(switch_of(&repo, &v).await, (false, None));
}

/// `v` was read before the switch, so any save that wrote it would undo it.
#[tokio::test]
async fn other_vendor_saves_leave_the_switch_alone() {
    let Some(pool) = pool().await else { return };
    let repo = PgVendorRepository::new(pool);
    let mut v = a_vendor(&repo, Uuid::new_v4()).await;
    assert!(repo.set_web_ordering(v.tenant_id, v.id, Some("acme")).await.unwrap());

    v.pause();
    repo.save(&v).await.unwrap();
    v.public_enabled = true;
    v.slug = Some(format!("k-{}", Uuid::new_v4().simple()));
    assert!(repo.set_public_handle(v.tenant_id, &v).await.unwrap());

    assert_eq!(switch_of(&repo, &v).await, (true, Some("acme".into())));
}

async fn an_order(pool: &sqlx::PgPool, tenant: Uuid, customer: Uuid, vendor: Uuid) -> Order {
    let basket = Basket::new(tenant, customer);
    PgBasketRepository::new(pool.clone()).save(&basket).await.expect("save basket");
    Order::place(
        tenant, customer, basket.id, Uuid::new_v4(),
        vec![VendorLeg::settle(tenant, vendor, 10_000, 1_500)], 4_900, 0, 3_500, 14.5, 121.0,
    )
}

#[tokio::test]
async fn only_unfinished_cash_deliveries_of_this_customer_are_open() {
    let Some(pool) = pool().await else { return };
    let vendors = PgVendorRepository::new(pool.clone());
    let orders = PgOrderRepository::new(pool.clone());
    let (tenant, customer) = (Uuid::new_v4(), Uuid::new_v4());
    let vendor = a_vendor(&vendors, tenant).await.id;

    let changes: [fn(&mut Order); 7] = [
        |_| {},
        |o| o.status = OrderStatus::Delivering,
        |o| o.status = OrderStatus::Delivered,
        |o| o.status = OrderStatus::Cancelled,
        |o| o.status = OrderStatus::Failed,
        |o| o.fulfilment = Fulfilment::DineIn,
        |o| o.payment_method = PaymentMethod::Online,
    ];
    for change in changes {
        let mut o = an_order(&pool, tenant, customer, vendor).await;
        change(&mut o);
        if o.fulfilment == Fulfilment::DineIn {
            o = o.for_dine_in();
        }
        orders.save(&o).await.expect("save order");
    }
    let someone_else = an_order(&pool, tenant, Uuid::new_v4(), vendor).await;
    orders.save(&someone_else).await.expect("save order");

    assert_eq!(orders.count_open_cash(tenant, customer).await.unwrap(), 2);
    assert_eq!(orders.count_open_cash(Uuid::new_v4(), customer).await.unwrap(), 0);
}

/// The source is fixed at checkout: a later save must not rewrite it.
#[tokio::test]
async fn an_order_keeps_where_it_came_from() {
    let Some(pool) = pool().await else { return };
    let vendors = PgVendorRepository::new(pool.clone());
    let orders = PgOrderRepository::new(pool.clone());
    let (tenant, customer) = (Uuid::new_v4(), Uuid::new_v4());
    let vendor = a_vendor(&vendors, tenant).await.id;

    let mut order = an_order(&pool, tenant, customer, vendor).await.with_source(OrderSource::Web);
    orders.save(&order).await.unwrap();
    order.source = OrderSource::App;
    orders.save(&order).await.unwrap();

    let got = orders.find_by_id(tenant, order.id).await.unwrap().expect("exists");
    assert_eq!(got.source, OrderSource::Web);
    let list = orders.list_summaries_for_customer(tenant, customer, 10).await.unwrap();
    assert_eq!(list[0].basket_id, order.basket_id);
}
