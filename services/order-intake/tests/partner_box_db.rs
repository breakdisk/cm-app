//! A booking with a partner, against a real database: the rate, the link and the
//! shipment are stored together or not at all.
//!
//! Skipped locally when DATABASE_URL is unset; fatal in CI.

use chrono::Utc;
use sqlx::{postgres::PgPoolOptions, PgPool, Row};
use uuid::Uuid;

use logisticos_order_intake::{
    application::services::shipment_service::{BookingExtras, ShipmentRepository},
    domain::{
        entities::{piece::Piece, shipment::{PaymentRequirement, Shipment}},
        value_objects::{
            box_offer::BookedPartner, customer_price::BookingKind, generate_child_awbs, GeocodingRecord,
            ServiceType, ShipmentWeight,
        },
    },
    infrastructure::db::PgShipmentRepository,
};
use logisticos_types::{
    awb::{Awb, ServiceCode, TenantCode},
    Address, CustomerId, MerchantId, PieceStatus, ShipmentId, ShipmentStatus, TenantId,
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
        payment_status: PaymentRequirement::NotRequired,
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

fn piece(s: &Shipment, description: &str) -> Piece {
    let now = Utc::now();
    let child = generate_child_awbs(&s.awb, 1).expect("child").remove(0);
    Piece {
        id: Uuid::new_v4(),
        shipment_id: s.id.clone(),
        piece_number: 1,
        piece_awb: child,
        declared_weight: ShipmentWeight::from_grams(20_000),
        actual_weight: None,
        dimensions: None,
        description: Some(description.into()),
        status: PieceStatus::Pending,
        last_hub_id: None,
        last_scanned_at: None,
        created_at: now,
        updated_at: now,
    }
}

fn extras(partner: Option<BookedPartner>) -> BookingExtras {
    BookingExtras { fragile: false, kind: Some(BookingKind::Box), price: None, partner, freight_mode: None, visit_on: None, checkout_url: None }
}

fn partner() -> BookedPartner {
    BookedPartner { carrier_id: Uuid::new_v4(), rate_version: 3, origin_name: "UAE - Dubai".into() }
}

async fn columns(pool: &PgPool, s: &Shipment) -> (Option<Uuid>, Option<i32>, Option<String>) {
    let r = sqlx::query(
        "SELECT partner_carrier_id, partner_rate_version, partner_origin FROM order_intake.shipments WHERE id = $1",
    )
    .bind(s.id.inner())
    .fetch_one(pool)
    .await
    .expect("row");
    (r.get(0), r.get(1), r.get(2))
}

async fn links(pool: &PgPool, s: &Shipment) -> Vec<(Uuid, Uuid, String)> {
    sqlx::query_as("SELECT tenant_id, carrier_id, source FROM order_intake.shipment_partner_links WHERE shipment_id = $1")
        .bind(s.id.inner())
        .fetch_all(pool)
        .await
        .expect("links")
}

#[tokio::test]
async fn the_partner_is_stored_and_linked_with_the_booking() {
    let Some(pool) = pool().await else { return };
    sqlx::raw_sql(include_str!("../migrations/0032_shipment_partner_rate.sql"))
        .execute(&pool)
        .await
        .expect("second run");
    let repo = PgShipmentRepository { pool: pool.clone() };
    let s = shipment();
    let p = partner();
    repo.save_booking(&s, &extras(Some(p.clone())), &[piece(&s, "Clothes")]).await.expect("book");
    repo.save(&s).await.expect("save again");

    assert_eq!(columns(&pool, &s).await, (Some(p.carrier_id), Some(3), Some("UAE - Dubai".into())));
    assert_eq!(links(&pool, &s).await, vec![(s.tenant_id.inner(), p.carrier_id, "booking".to_string())]);
    assert!(repo.is_linked(s.tenant_id.inner(), s.id.inner(), p.carrier_id).await.expect("linked"));

    let plain = shipment();
    repo.save_booking(&plain, &extras(None), &[]).await.expect("book");
    assert_eq!(columns(&pool, &plain).await, (None, None, None));
    assert!(links(&pool, &plain).await.is_empty());
}

#[tokio::test]
async fn a_failed_booking_leaves_no_shipment_and_no_link() {
    let Some(pool) = pool().await else { return };
    let repo = PgShipmentRepository { pool: pool.clone() };
    let s = shipment();
    // Postgres refuses a NUL in text, so the piece cannot be inserted.
    assert!(repo.save_booking(&s, &extras(Some(partner())), &[piece(&s, "a\u{0}b")]).await.is_err());
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM order_intake.shipments WHERE id = $1")
        .bind(s.id.inner())
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(stored, 0);
    assert!(links(&pool, &s).await.is_empty());
}
