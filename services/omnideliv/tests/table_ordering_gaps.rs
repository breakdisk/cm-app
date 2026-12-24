//! The SQL behind the table-ordering fixes, against a real Postgres:
//!
//! * a kitchen ticket that says what to cook and for which table (`list_open`),
//! * "Served" refused for a delivery leg (`transition`),
//! * one order per basket (`claim_for_checkout` / `release_checkout`),
//! * the session cap counted over a window, and "Clear table"
//!   (`count_recent_sessions` / `end_live_sessions`).
//!
//! All runtime `sqlx::query` strings, so nothing at compile time checks them
//! against the schema; the unit tests run on fakes that only mirror them.
//!
//! Requires a running Postgres: skipped locally when DATABASE_URL is unset,
//! fatal in CI where a missing database means the harness broke.

use std::sync::Arc;

use chrono::{Duration, Utc};
use uuid::Uuid;

use logisticos_omnideliv::application::services::{BasketService, VendorNotAccepting};

use logisticos_omnideliv::domain::entities::{
    Basket, BasketLine, BasketStatus, CatalogItem, CatalogSource, LegStatus, LineState, Order, SelectedModifier, Table,
    TableSession, Vendor, VendorLeg, Venue, VenueKind, Vertical,
};
use logisticos_omnideliv::domain::repositories::{
    BasketRepository, CatalogRepository, LegTransition, OrderRepository, VendorLegRepository, VendorRepository,
    VenueRepository,
};
use logisticos_omnideliv::infrastructure::db::{
    PgBasketRepository, PgCatalogRepository, PgOrderRepository, PgVendorLegRepository, PgVendorRepository,
    PgVenueRepository,
};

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

struct Fixture {
    pool:    sqlx::PgPool,
    tenant:  Uuid,
    vendor:  Uuid,
    table:   Table,
    venue:   Uuid,
    /// Real catalog rows: `basket_lines.item_id` is a foreign key.
    items:   [Uuid; 3],
    baskets: PgBasketRepository,
    legs:    PgVendorLegRepository,
    venues:  PgVenueRepository,
}

impl Fixture {
    async fn new(url: &str) -> Self {
        let pool = connect(url).await;
        let tenant = Uuid::new_v4();
        let now = Utc::now();

        let mut vendor = Vendor::new(
            tenant, Vertical::Restaurant, "Kuya's Lutong Bahay".into(),
            "123 Mabini St".into(), 14.5995, 120.9842,
        );
        vendor.activate();
        PgVendorRepository::new(pool.clone()).save(&vendor).await.expect("save vendor");

        let venues = PgVenueRepository::new(pool.clone());
        let venue = Venue::new(tenant, "Food Hall", VenueKind::Foodcourt, vec![], 480, now)
            .expect("venue");
        venues.create_venue(&venue).await.expect("create venue");
        let table = Table::new(venue.id, tenant, "T12", now).expect("table");
        venues.create_tables(std::slice::from_ref(&table)).await.expect("create table");

        let catalog = PgCatalogRepository::new(pool.clone());
        let mut items = [Uuid::nil(); 3];
        for (slot, (sku, name)) in items.iter_mut().zip([
            ("adobo", "Chicken Adobo"), ("rice", "Garlic Rice"), ("halo", "Halo-Halo"),
        ]) {
            let item = CatalogItem {
                id: Uuid::new_v4(), tenant_id: tenant, vendor_id: vendor.id,
                sku: sku.into(), name: name.into(), description: None, price_cents: 10_000,
                modifiers: Vec::new(), allergens: vec![], dietary_tags: vec![],
                category: None,
                allergens_declared_at: Some(now),
                vertical_attrs: serde_json::json!({}), is_listed: true,
                source: CatalogSource::Manual, external_id: None, synced_at: None,
                image_key: None,
                created_at: now, updated_at: now,
            };
            catalog.save_item(&item).await.expect("save item");
            *slot = item.id;
        }

        Fixture {
            items,
            baskets: PgBasketRepository::new(pool.clone()),
            legs: PgVendorLegRepository::new(pool.clone()),
            venues,
            pool, tenant, vendor: vendor.id, table, venue: venue.id,
        }
    }

    async fn session(&self, created_ago_mins: i64) -> TableSession {
        let created = Utc::now() - Duration::minutes(created_ago_mins);
        let s = TableSession {
            id: Uuid::new_v4(),
            table_id: self.table.id,
            venue_id: self.venue,
            tenant_id: self.tenant,
            created_at: created,
            expires_at: created + Duration::minutes(120),
            ended_at: None,
        };
        self.venues.create_session(&s).await.expect("create session");
        s
    }

    /// A saved basket for `customer` with two lines from our vendor (one with
    /// modifiers) and one rejected line that must never reach the kitchen.
    async fn basket(&self, customer: Uuid) -> Basket {
        let mut b = Basket::new(self.tenant, customer);
        let si = b.browse_sub_intent(Vertical::Restaurant);
        b.add_line(BasketLine::propose(b.id, si, self.tenant, self.vendor, self.items[0], 2, 12_000, "browse")
            .with_modifiers(vec![SelectedModifier {
                group_id: Uuid::new_v4(), group_name: "Size".into(),
                option_id: Uuid::new_v4(), option_name: "Large".into(),
                price_delta_cents: 2_000,
            }]));
        b.add_line(BasketLine::propose(b.id, si, self.tenant, self.vendor, self.items[1], 1, 9_000, "browse"));
        let mut gone = BasketLine::propose(b.id, si, self.tenant, self.vendor, self.items[2], 5, 1_000, "browse");
        gone.state = LineState::Rejected;
        b.add_line(gone);
        self.baskets.save(&b).await.expect("save basket");
        b
    }

    /// An order with one Ready leg for our vendor.
    async fn order(&self, dine_in_session: Option<&TableSession>) -> Order {
        let customer = dine_in_session.map_or_else(Uuid::new_v4, |s| s.id);
        let basket = self.basket(customer).await;
        let mut leg = VendorLeg::settle(self.tenant, self.vendor, 33_000, 1_500);
        leg.status = LegStatus::Ready;
        let mut o = Order::place(
            self.tenant, customer, basket.id, Uuid::new_v4(),
            vec![leg], 7_900, 0, 5_800, 14.5995, 120.9842,
        );
        if dine_in_session.is_some() {
            o = o.for_dine_in();
        }
        PgOrderRepository::new(self.pool.clone()).save(&o).await.expect("save order");
        o
    }
}

#[tokio::test]
async fn the_kitchen_ticket_carries_items_table_and_fulfilment() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let s = f.session(1).await;
    let dine = f.order(Some(&s)).await;
    let delivery = f.order(None).await;

    let rows = f.legs.list_open(f.tenant, f.vendor).await.expect("list_open");
    let at_table = rows.iter().find(|r| r.order_id == dine.id).expect("dine-in leg listed");
    assert_eq!(at_table.fulfilment, "dine_in");
    assert_eq!(at_table.table_label.as_deref(), Some("T12"));
    assert_eq!(at_table.lines.len(), 2, "the rejected line is not on the ticket: {:?}", at_table.lines);
    let large = at_table.lines.iter().find(|l| l.qty == 2).expect("the 2x line");
    assert_eq!(large.modifiers, vec!["Size: Large".to_string()]);
    assert_eq!(large.name, "Chicken Adobo", "the name is joined from the catalog");

    let courier = rows.iter().find(|r| r.order_id == delivery.id).expect("delivery leg listed");
    assert_eq!(courier.fulfilment, "delivery");
    assert_eq!(courier.table_label, None);
    assert_eq!(courier.lines.len(), 2);
}

#[tokio::test]
async fn served_is_for_table_orders_only() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let s = f.session(1).await;
    let dine = f.order(Some(&s)).await;
    let delivery = f.order(None).await;

    let served = f.legs
        .transition(f.tenant, f.vendor, dine.legs[0].id, LegStatus::Served, None, None)
        .await.expect("transition");
    assert!(matches!(served, LegTransition::Applied { to: LegStatus::Served, .. }), "{served:?}");

    let refused = f.legs
        .transition(f.tenant, f.vendor, delivery.legs[0].id, LegStatus::Served, None, None)
        .await.expect("transition");
    assert!(
        !matches!(refused, LegTransition::Applied { .. }),
        "a delivery leg waits for its courier, it is never 'served': {refused:?}"
    );
    let still = f.legs.list_open(f.tenant, f.vendor).await.expect("list_open");
    assert!(still.iter().any(|r| r.order_id == delivery.id && r.status == "ready"));
}

#[tokio::test]
async fn a_basket_can_be_claimed_for_checkout_once() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let b = f.basket(Uuid::new_v4()).await;

    let v = f.baskets.find_by_id(f.tenant, b.id).await.expect("q").expect("exists").version;

    // A checkout priced at an older version loses to the edit that moved it.
    assert!(!f.baskets.claim_for_checkout(f.tenant, b.id, v - 1).await.expect("stale"));

    let (a, c) = tokio::join!(
        f.baskets.claim_for_checkout(f.tenant, b.id, v),
        f.baskets.claim_for_checkout(f.tenant, b.id, v),
    );
    let wins = [a.expect("claim a"), c.expect("claim b")].iter().filter(|w| **w).count();
    assert_eq!(wins, 1, "exactly one concurrent checkout may win");

    let loaded = f.baskets.find_by_id(f.tenant, b.id).await.expect("q").expect("exists");
    assert_eq!(loaded.status, BasketStatus::Confirmed);

    // A failed checkout hands it back, and it can be claimed again.
    f.baskets.release_checkout(f.tenant, b.id).await.expect("release");
    let loaded = f.baskets.find_by_id(f.tenant, b.id).await.expect("q").expect("exists");
    assert_eq!(loaded.status, BasketStatus::Draft);
    assert!(f.baskets.claim_for_checkout(f.tenant, b.id, loaded.version).await.expect("reclaim"));

    // Another tenant cannot claim it at all.
    assert!(!f.baskets.claim_for_checkout(Uuid::new_v4(), b.id, loaded.version + 1).await.expect("foreign"));
}

#[tokio::test]
async fn the_cap_counts_a_window_and_clear_table_ends_live_sessions() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let _old = f.session(45).await;
    let _recent_a = f.session(5).await;
    let recent_b = f.session(1).await;

    let since = Utc::now() - Duration::minutes(30);
    assert_eq!(f.venues.count_recent_sessions(f.table.id, since).await.expect("count"), 2,
               "a session started 45 min ago is outside a 30 min window");

    // Wrong tenant: nothing ends.
    assert_eq!(f.venues.end_live_sessions(Uuid::new_v4(), f.table.id, Utc::now()).await.expect("end"), 0);

    let ended = f.venues.end_live_sessions(f.tenant, f.table.id, Utc::now()).await.expect("end");
    assert_eq!(ended, 3, "all three are still live (120 min expiry)");
    assert!(f.venues.find_live_session(f.tenant, recent_b.id, Utc::now()).await.expect("q").is_none(),
            "a cleared session can no longer order");
    assert_eq!(f.venues.end_live_sessions(f.tenant, f.table.id, Utc::now()).await.expect("end"), 0,
               "clearing twice is a no-op");
}

#[tokio::test]
async fn an_ended_order_leaves_the_queue() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    let s = f.session(1).await;
    let dine = f.order(Some(&s)).await;
    let open = f.order(None).await;
    let cancelled = f.order(None).await;
    let cancelled_table = f.order(Some(&s)).await;
    let failed = f.order(None).await;

    // Only the order ends; its leg is still `ready`.
    for (id, status) in [(cancelled.id, "cancelled"), (cancelled_table.id, "cancelled"), (failed.id, "failed")] {
        sqlx::query("UPDATE omnideliv.orders SET status = $2 WHERE id = $1")
            .bind(id).bind(status)
            .execute(&f.pool).await.expect("end order");
    }

    let rows = f.legs.list_open(f.tenant, f.vendor).await.expect("list_open");
    let mut listed: Vec<Uuid> = rows.iter().map(|r| r.order_id).collect();
    listed.sort();
    let mut expected = vec![dine.id, open.id];
    expected.sort();
    assert_eq!(listed, expected, "open table and delivery orders only");
}

#[tokio::test]
async fn a_paused_store_is_listed_with_its_status_and_refuses_an_add() {
    let Some(url) = database_url() else { return };
    let f = Fixture::new(&url).await;
    assert!(f.venues.link_vendor(f.tenant, f.venue, f.vendor).await.expect("link"));

    let vendors = Arc::new(PgVendorRepository::new(f.pool.clone()));
    let mut vendor = vendors.find_by_id(f.tenant, f.vendor).await.expect("find").expect("vendor");
    vendor.pause();
    vendors.save(&vendor).await.expect("save");

    let listed = f.venues.list_venue_vendors(f.tenant, f.venue).await.expect("list");
    assert_eq!(listed.len(), 1, "the operator still sees it");
    assert!(!listed[0].2.is_orderable());

    let basket = f.basket(Uuid::new_v4()).await;
    let service = BasketService::new(
        Arc::new(PgBasketRepository::new(f.pool.clone())),
        vendors,
        Arc::new(PgCatalogRepository::new(f.pool.clone())),
    );
    let refused = service
        .add_item(f.tenant, basket.id, f.vendor, f.items[0], 1, &[])
        .await
        .expect_err("a paused store takes nothing");
    assert!(refused.downcast_ref::<VendorNotAccepting>().is_some(), "{refused}");
}
