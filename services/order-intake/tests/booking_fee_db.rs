//! The price fixed at booking, against a real database: written once, never
//! changed by a later save, and the migration runs twice.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use chrono::Utc;
use sqlx::{postgres::PgPoolOptions, PgPool, Row};
use uuid::Uuid;

use logisticos_order_intake::{
    application::services::shipment_service::{BookingExtras, ShipmentRepository, StatusChange},
    domain::{
        entities::shipment::{PaymentRequirement, Shipment},
        value_objects::{
            customer_price::{BookingKind, Discounts, Price, PriceRow},
            GeocodingRecord, ServiceType, ShipmentWeight,
        },
    },
    infrastructure::db::PgShipmentRepository,
};
use logisticos_types::{
    awb::{Awb, ServiceCode, TenantCode},
    Address, CustomerId, MerchantId, ShipmentId, ShipmentStatus, TenantId,
};

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(2).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

fn shipment() -> Shipment {
    let addr = Address {
        line1: "1 Seed Street".into(),
        line2: None,
        barangay: None,
        city: "Manila".into(),
        province: "Metro Manila".into(),
        postal_code: "1000".into(),
        country_code: "PH".into(),
        coordinates: None,
    };
    let now = Utc::now();
    let tenant_code = TenantCode::new("TST").expect("tenant code");
    Shipment {
        id: ShipmentId::new(),
        tenant_id: TenantId::from_uuid(Uuid::new_v4()),
        merchant_id: MerchantId::from_uuid(Uuid::new_v4()),
        customer_id: CustomerId::new(),
        customer_name: "Test Customer".into(),
        customer_phone: "+639171234567".into(),
        customer_email: None,
        booked_by_customer: true,
        auto_dispatch: true,
        awb: Awb::generate(&tenant_code, ServiceCode::Balikbayan, Uuid::new_v4().as_u128() as u32 % 9_000_000 + 1),
        piece_count: 1,
        status: ShipmentStatus::Pending,
        service_type: ServiceType::Balikbayan,
        origin: addr.clone(),
        destination: addr,
        weight: ShipmentWeight::from_grams(20_000),
        dimensions: None,
        declared_value: None,
        cod_amount: None,
        special_instructions: None,
        external_order_id: None,
        merchant_reference: None,
        source_platform: None,
        payment_intent_id: None,
        payment_status: PaymentRequirement::AwaitingPayment,
        pending_dispatch_events: None,
        idempotency_key: None,
        created_at: now,
        updated_at: now,
        scheduled_pickup_at: None,
        sla_due_at: None,
        cancellation_policy_version: None,
        booking_amount_cents: None,
        booking_currency: None,
        dest_geocoding: GeocodingRecord::unknown(),
        dest_parts: Default::default(),
    }
}

async fn stored(pool: &PgPool, s: &Shipment) -> (Option<i64>, Option<String>, Option<serde_json::Value>, bool) {
    let r = sqlx::query(
        "SELECT fee_cents, fee_currency, fee_breakdown, fragile FROM order_intake.shipments WHERE id = $1",
    )
    .bind(s.id.inner())
    .fetch_one(pool)
    .await
    .expect("row");
    (r.get(0), r.get(1), r.get(2), r.get(3))
}

#[tokio::test]
async fn the_booked_price_survives_every_later_write() {
    let Some(pool) = pool().await else { return };
    let repo = PgShipmentRepository { pool: pool.clone() };
    let mut s = shipment();
    let price = Price::new(
        "PHP",
        vec![PriceRow { label: "Boxes".into(), note: "1".into(), amount_cents: 50_000 }],
        Discounts::default(),
    );
    repo.save_booking(&s, &BookingExtras { fragile: true, kind: Some(BookingKind::Box), price: Some(price), partner: None, freight_mode: None, visit_on: None, checkout_url: None }, &[]).await.expect("book");
    let booked = stored(&pool, &s).await;
    assert_eq!((booked.0, booked.1.as_deref(), booked.3), (Some(50_000), Some("PHP"), true));
    assert_eq!(booked.2.as_ref().expect("breakdown")["gross_cents"], 50_000);

    let kind: Option<String> = sqlx::query_scalar("SELECT booking_kind FROM order_intake.shipments WHERE id = $1")
        .bind(s.id.inner())
        .fetch_one(&pool)
        .await
        .expect("kind");
    assert_eq!(kind.as_deref(), Some("box"));

    assert!(repo.cancel_if_awaiting_payment(s.id.inner()).await.expect("cancel"));
    s.status = ShipmentStatus::Delivered;
    s.booking_amount_cents = Some(1);
    repo.save(&s).await.expect("save");
    let change = StatusChange { event_type: "status_changed", actor_type: "system", actor_id: None, reason: None, is_override: true, only_from: None, cancel_event: None };
    assert!(repo.save_status(&s, change).await.expect("save status"));
    assert_eq!(stored(&pool, &s).await, booked);
    assert_eq!(repo.booking_fee(s.id.inner()).await.expect("fee"), Some((50_000, "PHP".into())));
    // The whole chunk in one query, without the shipments that have no price.
    let fees = repo.booking_fees(&[s.id.inner(), Uuid::new_v4()]).await.expect("fees");
    assert_eq!(fees.into_iter().collect::<Vec<_>>(), vec![(s.id.inner(), (50_000, "PHP".to_string()))]);
}

#[tokio::test]
async fn an_unpriced_shipment_has_no_fee_and_the_migration_runs_twice() {
    let Some(pool) = pool().await else { return };
    sqlx::raw_sql(include_str!("../migrations/0029_shipment_booking_fee.sql"))
        .execute(&pool)
        .await
        .expect("second run");
    let repo = PgShipmentRepository { pool: pool.clone() };
    let s = shipment();
    repo.save(&s).await.expect("save");
    assert_eq!(repo.booking_fee(s.id.inner()).await.expect("fee"), None);
}
