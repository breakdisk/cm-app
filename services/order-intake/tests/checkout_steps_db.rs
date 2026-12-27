//! Checkout steps against a real database: the repeat, the summary and the
//! dropping of old rows are all SQL.

mod common;

use common::{ctx, send, token, Ctx};
use serde_json::{json, Value};
use uuid::Uuid;

async fn migrated() -> Option<Ctx> {
    let c = ctx().await?;
    // Safe to run twice; CI has run it once already.
    sqlx::raw_sql(include_str!("../migrations/0035_checkout_steps.sql")).execute(&c.pool).await.expect("second run");
    Some(c)
}

fn step(checkout: Uuid, screen: &str, step: &str, total: Option<(&str, i64)>) -> Value {
    json!({
        "checkout_id": checkout, "screen": screen, "step": step,
        "currency": total.map(|t| t.0), "total_cents": total.map(|t| t.1),
    })
}

async fn record(c: &Ctx, token: &str, body: &Value) -> u16 {
    send(c, token, "POST", "/v1/shipments/checkout-steps", body).await.0
}

async fn screens(c: &Ctx, tenant: Uuid) -> Value {
    let staff = token(c, tenant, "admin", None);
    let (status, summary) = send(c, &staff, "GET", "/v1/shipments/checkout-summary", &Value::Null).await;
    assert_eq!((status, &summary["days"]), (200, &json!(30)), "{summary}");
    summary["screens"].clone()
}

fn nothing(screen: &str) -> Value {
    json!({ "screen": screen, "opened": 0, "ordered": 0, "averages": [] })
}

/// A row written as if long ago.
async fn aged(c: &Ctx, tenant: Uuid, checkout: Uuid, step: &str, days: i32) {
    sqlx::query(
        "INSERT INTO order_intake.checkout_steps (tenant_id, checkout_id, screen, step, at)
         VALUES ($1, $2, 'box_ready', $3, NOW() - make_interval(days => $4))",
    )
    .bind(tenant)
    .bind(checkout)
    .bind(step)
    .bind(days)
    .execute(&c.pool)
    .await
    .expect("aged row");
}

async fn rows(c: &Ctx, tenant: Uuid, checkout: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM order_intake.checkout_steps WHERE tenant_id = $1 AND checkout_id = $2")
        .bind(tenant)
        .bind(checkout)
        .fetch_one(&c.pool)
        .await
        .expect("count")
}

#[tokio::test]
async fn a_repeat_is_accepted_and_stored_once() {
    let Some(c) = migrated().await else { return };
    let (tenant, checkout) = (Uuid::new_v4(), Uuid::new_v4());
    let t = token(&c, tenant, "customer", None);
    let opened = step(checkout, "box_booking", "opened", None);
    assert_eq!(record(&c, &t, &opened).await, 204);
    assert_eq!(record(&c, &t, &opened).await, 204);
    assert_eq!(rows(&c, tenant, checkout).await, 1);
    // Another offer is another row.
    for offer in ["tape", "insurance", "tape"] {
        let mut shown = step(checkout, "box_booking", "offer_shown", None);
        shown["offer"] = json!(offer);
        assert_eq!(record(&c, &t, &shown).await, 204);
    }
    assert_eq!(rows(&c, tenant, checkout).await, 3);
}

#[tokio::test]
async fn what_is_not_known_is_refused_and_not_stored() {
    let Some(c) = migrated().await else { return };
    let (tenant, checkout) = (Uuid::new_v4(), Uuid::new_v4());
    let t = token(&c, tenant, "customer", None);
    for (field, value) in [
        ("screen", json!("home")),
        ("step", json!("paid")),
        ("offer", json!("Juan 0917")),
        ("total_cents", json!(100_000_001)),
    ] {
        let mut body = step(checkout, "box_booking", "opened", None);
        body[field] = value;
        assert_eq!(record(&c, &t, &body).await, 422, "{field}");
    }
    assert_eq!(rows(&c, tenant, checkout).await, 0);
    let staff = token(&c, tenant, "admin", None);
    assert_eq!(record(&c, &staff, &step(checkout, "box_booking", "opened", None)).await, 403);
    assert_eq!(send(&c, &t, "GET", "/v1/shipments/checkout-summary", &Value::Null).await.0, 403);
}

#[tokio::test]
async fn the_summary_is_one_companys_opened_checkouts() {
    let Some(c) = migrated().await else { return };
    let (tenant, other) = (Uuid::new_v4(), Uuid::new_v4());
    let t = token(&c, tenant, "customer", None);
    for total in [Some(("AED", 1_000)), Some(("AED", 1_001)), Some(("PHP", 50_000)), None] {
        let checkout = Uuid::new_v4();
        assert_eq!(record(&c, &t, &step(checkout, "box_booking", "opened", None)).await, 204);
        assert_eq!(record(&c, &t, &step(checkout, "box_booking", "ordered", total)).await, 204);
    }
    assert_eq!(record(&c, &t, &step(Uuid::new_v4(), "box_booking", "opened", None)).await, 204);
    // Ordered, but never seen opened.
    assert_eq!(record(&c, &t, &step(Uuid::new_v4(), "box_booking", "ordered", Some(("AED", 9_000)))).await, 204);
    // Before the window.
    let old = Uuid::new_v4();
    aged(&c, tenant, old, "opened", 31).await;
    aged(&c, tenant, old, "ordered", 31).await;

    assert_eq!(
        screens(&c, tenant).await,
        json!([
            nothing("packing_order"),
            nothing("box_ready"),
            { "screen": "box_booking", "opened": 5, "ordered": 4, "averages": [
                { "currency": "AED", "orders": 2, "average_cents": 1_001 },
                { "currency": "PHP", "orders": 1, "average_cents": 50_000 },
            ] },
            nothing("parcel_booking"),
        ])
    );
    assert_eq!(
        screens(&c, other).await,
        json!([nothing("packing_order"), nothing("box_ready"), nothing("box_booking"), nothing("parcel_booking")])
    );
}

#[tokio::test]
async fn opening_a_checkout_drops_rows_past_180_days_of_every_company() {
    let Some(c) = migrated().await else { return };
    let (tenant, other) = (Uuid::new_v4(), Uuid::new_v4());
    let (gone, kept) = (Uuid::new_v4(), Uuid::new_v4());
    aged(&c, other, gone, "opened", 181).await;
    aged(&c, other, kept, "opened", 179).await;
    let t = token(&c, tenant, "customer", None);
    assert_eq!(record(&c, &t, &step(Uuid::new_v4(), "box_booking", "opened", None)).await, 204);
    assert_eq!((rows(&c, other, gone).await, rows(&c, other, kept).await), (0, 1));
}
