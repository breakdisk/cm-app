//! Points owed to partners against a real database: which bookings count, and
//! in which month, is all SQL.

mod common;

use chrono::{DateTime, Utc};
use common::{ctx, send, token, Ctx};
use logisticos_order_intake::{
    application::services::box_order_service::{BoxOrderRepository as _, NewBoxPrice},
    infrastructure::db::box_orders::PgBoxOrderRepository,
};
use serde_json::{json, Value};
use uuid::Uuid;

fn at(time: &str) -> DateTime<Utc> {
    time.parse().expect("time")
}

/// A box booked with a partner, not yet collected.
async fn booked(c: &Ctx, tenant: Uuid, carrier: Uuid, currency: &str, points: i64) -> Uuid {
    let id = Uuid::new_v4();
    let awb = format!("T-{}", id.simple());
    sqlx::query(
        "INSERT INTO order_intake.shipments
             (id, tenant_id, merchant_id, customer_id, customer_name, customer_phone, tracking_number, awb, status, service_type,
              origin_line1, origin_city, origin_province, origin_postal_code,
              dest_line1, dest_city, dest_province, dest_postal_code, weight_grams,
              partner_carrier_id, fee_cents, fee_currency, fee_breakdown)
         VALUES ($1, $2, $3, $3, 'Ana', '', $4, $4, 'pending', 'balikbayan',
                 '1 Seed Street', 'Dubai', 'Dubai', '00000',
                 '2 Seed Street', 'Manila', 'Metro Manila', '1000', 20000,
                 $5, 10000, $6, $7)",
    )
    .bind(id)
    .bind(tenant)
    .bind(Uuid::new_v4())
    .bind(awb)
    .bind(carrier)
    .bind(currency)
    .bind(json!({ "points_discount_cents": points }))
    .execute(&c.pool)
    .await
    .expect("shipment");
    id
}

async fn reached(c: &Ctx, tenant: Uuid, shipment: Uuid, status: &str, when: &str) {
    sqlx::query("UPDATE order_intake.shipments SET status = $2 WHERE id = $1")
        .bind(shipment)
        .bind(status)
        .execute(&c.pool)
        .await
        .expect("status");
    sqlx::query(
        "INSERT INTO order_intake.shipment_events
             (tenant_id, shipment_id, event_type, to_status, actor_type, created_at, published_at)
         VALUES ($1, $2, 'status_changed', $3, 'system', $4, NOW())",
    )
    .bind(tenant)
    .bind(shipment)
    .bind(status)
    .bind(at(when))
    .execute(&c.pool)
    .await
    .expect("event");
}

async fn owed(c: &Ctx, token: &str, month: &str) -> Value {
    let (status, body) =
        send(c, token, "GET", &format!("/v1/box-orders/points-owed?month={month}"), &Value::Null).await;
    assert_eq!((status, &body["month"]), (200, &json!(month)), "{body}");
    body["partners"].clone()
}

/// `(carrier, currency, total)` of each entry, in order.
fn totals(partners: &Value) -> Vec<(String, String, i64)> {
    partners
        .as_array()
        .expect("partners")
        .iter()
        .map(|p| {
            let text = |k: &str| p[k].as_str().expect(k).to_owned();
            (text("carrier_id"), text("currency"), p["total_cents"].as_i64().expect("total"))
        })
        .collect()
}

fn entry(carrier: Uuid, currency: &str, total: i64) -> (String, String, i64) {
    (carrier.to_string(), currency.to_owned(), total)
}

#[tokio::test]
async fn a_booking_counts_from_pickup_until_cancelled() {
    let Some(c) = ctx().await else { return };
    let (tenant, carrier) = (Uuid::new_v4(), Uuid::new_v4());
    let staff = token(&c, tenant, "admin", None);
    let id = booked(&c, tenant, carrier, "AED", 450).await;
    let unused = booked(&c, tenant, carrier, "AED", 0).await;
    assert_eq!(owed(&c, &staff, "2026-11").await, json!([]));

    reached(&c, tenant, id, "picked_up", "2026-11-10T08:00:00Z").await;
    reached(&c, tenant, unused, "picked_up", "2026-11-10T08:00:00Z").await;
    // Delivered the next month: it stays in the month it was collected.
    reached(&c, tenant, id, "delivered", "2026-12-02T08:00:00Z").await;
    let partners = owed(&c, &staff, "2026-11").await;
    assert_eq!(totals(&partners), [entry(carrier, "AED", 450)]);
    let booking = &partners[0]["bookings"][0];
    assert_eq!(partners[0]["bookings"].as_array().map(Vec::len), Some(1));
    assert_eq!((&booking["shipment_id"], &booking["points_cents"]), (&json!(id), &json!(450)));
    assert!(booking["tracking_number"].as_str().is_some_and(|t| !t.is_empty()), "{booking}");
    let picked_up = booking["picked_up_at"].as_str().expect("time");
    assert_eq!(at(picked_up), at("2026-11-10T08:00:00Z"));
    assert_eq!(owed(&c, &staff, "2026-12").await, json!([]));
    assert_eq!(owed(&c, &token(&c, Uuid::new_v4(), "admin", None), "2026-11").await, json!([]));

    sqlx::query("UPDATE order_intake.shipments SET status = 'cancelled' WHERE id = $1")
        .bind(id)
        .execute(&c.pool)
        .await
        .expect("cancel");
    assert_eq!(owed(&c, &staff, "2026-11").await, json!([]));
}

#[tokio::test]
async fn a_re_price_at_the_door_is_what_is_owed() {
    let Some(c) = ctx().await else { return };
    let (tenant, carrier) = (Uuid::new_v4(), Uuid::new_v4());
    let id = booked(&c, tenant, carrier, "AED", 450).await;
    let stored = PgBoxOrderRepository { pool: c.pool.clone() }
        .store_box_price(&NewBoxPrice {
            tenant_id: tenant,
            shipment_id: id,
            total_cents: 200,
            breakdown: json!({ "points_discount_cents": 300 }),
            size_ids: vec!["xl".into()],
            actor_id: Uuid::new_v4(),
        })
        .await
        .expect("re-price");
    assert!(stored);
    reached(&c, tenant, id, "picked_up", "2026-11-10T08:00:00Z").await;
    let staff = token(&c, tenant, "admin", None);
    assert_eq!(totals(&owed(&c, &staff, "2026-11").await), [entry(carrier, "AED", 300)]);
}

#[tokio::test]
async fn each_partner_and_currency_is_an_entry_and_a_partner_sees_its_own() {
    let Some(c) = ctx().await else { return };
    let tenant = Uuid::new_v4();
    let (first, second) = (Uuid::from_u128(1), Uuid::from_u128(2));
    for (carrier, currency, points, when) in [
        (second, "AED", 100, "2026-11-03T08:00:00Z"),
        (first, "PHP", 2_000, "2026-11-04T08:00:00Z"),
        (first, "AED", 30, "2026-11-06T08:00:00Z"),
        (first, "AED", 20, "2026-11-05T08:00:00Z"),
    ] {
        let id = booked(&c, tenant, carrier, currency, points).await;
        reached(&c, tenant, id, "picked_up", when).await;
    }
    let partners = owed(&c, &token(&c, tenant, "admin", None), "2026-11").await;
    assert_eq!(
        totals(&partners),
        [entry(first, "AED", 50), entry(first, "PHP", 2_000), entry(second, "AED", 100)]
    );
    // By pickup time.
    assert_eq!(partners[0]["bookings"][0]["points_cents"], 20);
    let own = token(&c, tenant, "partner", Some(second));
    assert_eq!(totals(&owed(&c, &own, "2026-11").await), [entry(second, "AED", 100)]);

    let customer = token(&c, tenant, "customer", None);
    let uri = "/v1/box-orders/points-owed";
    assert_eq!(send(&c, &customer, "GET", uri, &Value::Null).await.0, 403);
    assert_eq!(send(&c, &own, "GET", &format!("{uri}?month=2026-13"), &Value::Null).await.0, 422);
}

#[tokio::test]
async fn the_month_is_the_one_where_the_money_is_spent() {
    let Some(c) = ctx().await else { return };
    let (tenant, carrier) = (Uuid::new_v4(), Uuid::new_v4());
    for (currency, points, when) in [
        ("AED", 1, "2026-12-31T21:00:00Z"),
        ("AED", 2, "2026-12-31T19:00:00Z"),
        ("PHP", 4, "2026-12-31T17:00:00Z"),
        ("USD", 8, "2026-12-31T23:00:00Z"),
    ] {
        let id = booked(&c, tenant, carrier, currency, points).await;
        reached(&c, tenant, id, "picked_up", when).await;
    }
    let staff = token(&c, tenant, "admin", None);
    assert_eq!(
        totals(&owed(&c, &staff, "2027-01").await),
        [entry(carrier, "AED", 1), entry(carrier, "PHP", 4)]
    );
    assert_eq!(
        totals(&owed(&c, &staff, "2026-12").await),
        [entry(carrier, "AED", 2), entry(carrier, "USD", 8)]
    );
}
