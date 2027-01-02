/// The whole-home moving catalogue.
pub mod home_catalogue;
/// Booked whole-home moves.
pub mod home_moves;
/// The survey's addendum to a booked home move.
pub mod home_addenda;
pub mod home_waitlist;
pub mod home_photos;
/// Box orders and their boxes.
pub mod box_orders;
/// Shipments waiting for a card payment.
pub mod card_payment;
/// How far checkouts got.
pub mod checkout_steps;
/// Points money owed to partners.
pub mod points_owed;

use std::pin::Pin;
use std::future::Future;

use sqlx::{PgPool, Row};
use uuid::Uuid;

use logisticos_types::{
    Address, Coordinates, Currency, CustomerId, GeocodeQuality, MerchantId, Money,
    PieceStatus, ShipmentId, ShipmentStatus, TenantId,
    awb::Awb,
};

use crate::{
    application::services::shipment_service::{BookingExtras, NewShipmentEvent, ShipmentListFilter, ShipmentRepository, StatusChange},
    domain::{
        entities::{shipment::{PaymentRequirement, Shipment}, piece::Piece},
        value_objects::{customer_price::FreightMode, GeocodingRecord, ServiceType, ShipmentDimensions, ShipmentWeight},
    },
};

/// Whether a neighborhood store still has this parcel, or is bringing it back.
pub(crate) async fn store_holds(conn: &mut sqlx::PgConnection, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        r#"SELECT EXISTS (
               SELECT 1 FROM order_intake.store_jobs
                WHERE tenant_id = $1 AND shipment_id = $2
                  AND COALESCE(job_status, '') NOT IN ('delivered', 'returned', 'cancelled')
                  AND COALESCE(parcel_status, '') NOT IN ('delivered', 'returned'))"#,
    )
    .bind(tenant_id)
    .bind(shipment_id)
    .fetch_one(conn)
    .await?)
}

pub struct PgShipmentRepository {
    pub pool: PgPool,
}

// Flat row returned from PostgreSQL
struct ShipmentRow {
    id:                   Uuid,
    tenant_id:            Uuid,
    merchant_id:          Uuid,
    customer_id:          Uuid,
    customer_name:        String,
    customer_phone:       String,
    customer_email:       Option<String>,
    booked_by_customer:   bool,
    auto_dispatch:        bool,
    awb:                  String,
    piece_count:          i16,
    status:               String,
    service_type:         String,

    origin_line1:         String,
    origin_line2:         Option<String>,
    origin_barangay:      Option<String>,
    origin_city:          String,
    origin_province:      String,
    origin_postal_code:   String,
    origin_country_code:  String,
    origin_lat:           Option<f64>,
    origin_lng:           Option<f64>,

    dest_line1:           String,
    dest_line2:           Option<String>,
    dest_barangay:        Option<String>,
    dest_city:            String,
    dest_province:        String,
    dest_postal_code:     String,
    dest_country_code:    String,
    dest_lat:             Option<f64>,
    dest_lng:             Option<f64>,
    dest_geocoding_quality:    String,
    dest_geocoding_source:     Option<String>,
    dest_geocoding_provider:   Option<String>,
    dest_geocoding_place_id:   Option<String>,
    dest_geocoding_confidence: Option<String>,
    dest_geocoded_at:          Option<chrono::DateTime<chrono::Utc>>,

    weight_grams:         i32,
    length_cm:            Option<i32>,
    width_cm:             Option<i32>,
    height_cm:            Option<i32>,
    declared_value_cents: Option<i64>,
    cod_amount_cents:     Option<i64>,
    special_instructions: Option<String>,
    merchant_reference:   Option<String>,
    source_platform:      Option<String>,
    external_order_id:    Option<String>,

    payment_intent_id:       Option<Uuid>,
    payment_status:          String,
    pending_dispatch_events: Option<serde_json::Value>,
    idempotency_key:         Option<String>,

    created_at:           chrono::DateTime<chrono::Utc>,
    updated_at:           chrono::DateTime<chrono::Utc>,

    scheduled_pickup_at:         Option<chrono::DateTime<chrono::Utc>>,
    sla_due_at:                  Option<chrono::DateTime<chrono::Utc>>,
    cancellation_policy_version: Option<String>,
    booking_amount_cents:        Option<i64>,
    booking_currency:            Option<String>,
    dest_building:               Option<String>,
    dest_unit:                   Option<String>,
    dest_area:                   Option<String>,
}

impl ShipmentRow {
    /// Fallible rather than panicking on an unrecognized `payment_status`.
    ///
    /// This decode path backs both HTTP-request handlers (`find_by_id`, `list`,
    /// `find_by_idempotency_key`) *and* the unattended payment-intent-expiry
    /// sweep (`find_awaiting_payment_older_than`, added alongside this method).
    /// A `.expect()` here would be fine for the request-handler callers — the
    /// panic surfaces as one clean 500 to one caller — but a rolling deploy
    /// where a migration widens the `payment_status` CHECK constraint ahead of
    /// this binary picking up the matching `PaymentRequirement` variant would
    /// panic *inside the background sweep* instead, silently killing that
    /// worker task rather than skipping/erroring on the one bad row. Since one
    /// shared function now feeds both call shapes, propagating a `Result`
    /// keeps the background path safe without weakening the request path (its
    /// callers already turn `Err` into a 500 via `AppError::Internal`).
    fn into_shipment(self) -> anyhow::Result<Shipment> {
        let origin = Address {
            line1:        self.origin_line1,
            line2:        self.origin_line2,
            barangay:     self.origin_barangay,
            city:         self.origin_city,
            province:     self.origin_province,
            postal_code:  self.origin_postal_code,
            country_code: self.origin_country_code,
            coordinates:  match (self.origin_lat, self.origin_lng) {
                (Some(lat), Some(lng)) => Some(Coordinates { lat, lng }),
                _ => None,
            },
        };
        let destination = Address {
            line1:        self.dest_line1,
            line2:        self.dest_line2,
            barangay:     self.dest_barangay,
            city:         self.dest_city,
            province:     self.dest_province,
            postal_code:  self.dest_postal_code,
            country_code: self.dest_country_code,
            coordinates:  match (self.dest_lat, self.dest_lng) {
                (Some(lat), Some(lng)) => Some(Coordinates { lat, lng }),
                _ => None,
            },
        };
        let service_type = match self.service_type.as_str() {
            "express"       => ServiceType::Express,
            "same_day"      => ServiceType::SameDay,
            "balikbayan"    => ServiceType::Balikbayan,
            "international" => ServiceType::International,
            "home_move"     => ServiceType::HomeMove,
            "packing_delivery" => ServiceType::PackingDelivery,
            _               => ServiceType::Standard,
        };
        let status = match self.status.as_str() {
            "confirmed"          => ShipmentStatus::Confirmed,
            "pickup_assigned"    => ShipmentStatus::PickupAssigned,
            "picked_up"          => ShipmentStatus::PickedUp,
            "in_transit"         => ShipmentStatus::InTransit,
            "at_hub"             => ShipmentStatus::AtHub,
            "out_for_delivery"   => ShipmentStatus::OutForDelivery,
            "delivery_attempted" => ShipmentStatus::DeliveryAttempted,
            "delivered"          => ShipmentStatus::Delivered,
            "partial_delivery"   => ShipmentStatus::PartialDelivery,
            "piece_exception"    => ShipmentStatus::PieceException,
            "customs_hold"       => ShipmentStatus::CustomsHold,
            "failed"             => ShipmentStatus::Failed,
            "cancelled"          => ShipmentStatus::Cancelled,
            "returned"           => ShipmentStatus::Returned,
            _                    => ShipmentStatus::Pending,
        };
        // Parse AWB — fall back to a raw string representation if malformed
        let awb = match Awb::parse(&self.awb) {
            Ok(awb) => awb,
            Err(_) => {
                // For legacy or test rows that don't follow the new format
                let tenant = logisticos_types::awb::TenantCode::new("PH1")
                    .map_err(|e| anyhow::anyhow!("fallback tenant code PH1 rejected: {e}"))?;
                Awb::generate(&tenant, logisticos_types::awb::ServiceCode::Standard, 1)
            }
        };
        let payment_status = PaymentRequirement::parse(&self.payment_status).ok_or_else(|| {
            anyhow::anyhow!(
                "shipment {} has unrecognized payment_status value: {:?}",
                self.id,
                self.payment_status
            )
        })?;
        Ok(Shipment {
            id:                   ShipmentId::from_uuid(self.id),
            tenant_id:            TenantId::from_uuid(self.tenant_id),
            merchant_id:          MerchantId::from_uuid(self.merchant_id),
            customer_id:          CustomerId::from_uuid(self.customer_id),
            customer_name:        self.customer_name,
            customer_phone:       self.customer_phone,
            customer_email:       self.customer_email,
            booked_by_customer:   self.booked_by_customer,
            auto_dispatch:        self.auto_dispatch,
            awb,
            piece_count:          self.piece_count as u16,
            status,
            service_type,
            origin,
            destination,
            weight:               ShipmentWeight::from_grams(self.weight_grams as u32),
            dimensions:           match (self.length_cm, self.width_cm, self.height_cm) {
                (Some(l), Some(w), Some(h)) => Some(ShipmentDimensions {
                    length_cm: l as u32, width_cm: w as u32, height_cm: h as u32,
                }),
                _ => None,
            },
            declared_value:       self.declared_value_cents.map(|v| Money::new(v, Currency::PHP)),
            cod_amount:           self.cod_amount_cents.map(|v| Money::new(v, Currency::PHP)),
            special_instructions: self.special_instructions,
            merchant_reference:   self.merchant_reference,
            source_platform:      self.source_platform,
            external_order_id:    self.external_order_id,
            payment_intent_id:       self.payment_intent_id,
            payment_status,
            pending_dispatch_events: self.pending_dispatch_events,
            idempotency_key:         self.idempotency_key,
            created_at:           self.created_at,
            updated_at:           self.updated_at,
            scheduled_pickup_at:         self.scheduled_pickup_at,
            sla_due_at:                  self.sla_due_at,
            cancellation_policy_version: self.cancellation_policy_version,
            booking_amount_cents:        self.booking_amount_cents,
            booking_currency:            self.booking_currency,
            dest_parts: crate::domain::value_objects::AddressParts {
                building: self.dest_building,
                unit:     self.dest_unit,
                area:     self.dest_area,
            },
            dest_geocoding: GeocodingRecord {
                // Anything this build does not recognise reads as UNKNOWN.
                quality:     GeocodeQuality::parse(&self.dest_geocoding_quality),
                source:      self.dest_geocoding_source,
                provider:    self.dest_geocoding_provider,
                place_id:    self.dest_geocoding_place_id,
                confidence:  self.dest_geocoding_confidence,
                geocoded_at: self.dest_geocoded_at,
            },
        })
    }
}

pub(crate) fn status_str(s: &ShipmentStatus) -> &'static str {
    match s {
        ShipmentStatus::Pending           => "pending",
        ShipmentStatus::Confirmed         => "confirmed",
        ShipmentStatus::PickupAssigned    => "pickup_assigned",
        ShipmentStatus::PickedUp          => "picked_up",
        ShipmentStatus::InTransit         => "in_transit",
        ShipmentStatus::AtHub             => "at_hub",
        ShipmentStatus::OutForDelivery    => "out_for_delivery",
        ShipmentStatus::DeliveryAttempted => "delivery_attempted",
        ShipmentStatus::Delivered         => "delivered",
        ShipmentStatus::PartialDelivery   => "partial_delivery",
        ShipmentStatus::PieceException    => "piece_exception",
        ShipmentStatus::CustomsHold       => "customs_hold",
        ShipmentStatus::Failed            => "failed",
        ShipmentStatus::Cancelled         => "cancelled",
        ShipmentStatus::Returned          => "returned",
    }
}

const SHIPMENT_COLS: &str = r#"
    id, tenant_id, merchant_id, customer_id,
    customer_name, customer_phone, customer_email, booked_by_customer, auto_dispatch,
    awb, piece_count, status, service_type,
    origin_line1, origin_line2, origin_barangay, origin_city, origin_province,
    origin_postal_code, origin_country_code, origin_lat, origin_lng,
    dest_line1, dest_line2, dest_barangay, dest_city, dest_province,
    dest_postal_code, dest_country_code, dest_lat, dest_lng,
    dest_geocoding_quality, dest_geocoding_source, dest_geocoding_provider,
    dest_geocoding_place_id, dest_geocoding_confidence, dest_geocoded_at,
    weight_grams, length_cm, width_cm, height_cm,
    declared_value_cents, cod_amount_cents, special_instructions,
    merchant_reference, source_platform, external_order_id,
    payment_intent_id, payment_status, pending_dispatch_events, idempotency_key,
    created_at, updated_at,
    scheduled_pickup_at, cancellation_policy_version, booking_amount_cents, booking_currency,
    dest_building, dest_unit, dest_area, sla_due_at
"#;

/// Maps a dynamic `PgRow` into the typed `ShipmentRow` struct.
fn row_to_shipment_row(r: &sqlx::postgres::PgRow) -> ShipmentRow {
    ShipmentRow {
        id:                   r.get("id"),
        tenant_id:            r.get("tenant_id"),
        merchant_id:          r.get("merchant_id"),
        customer_id:          r.get("customer_id"),
        customer_name:        r.get("customer_name"),
        customer_phone:       r.get("customer_phone"),
        customer_email:       r.get("customer_email"),
        booked_by_customer:   r.get("booked_by_customer"),
        auto_dispatch:        r.get("auto_dispatch"),
        awb:                  r.get("awb"),
        piece_count:          r.get("piece_count"),
        status:               r.get("status"),
        service_type:         r.get("service_type"),
        origin_line1:         r.get("origin_line1"),
        origin_line2:         r.get("origin_line2"),
        origin_barangay:      r.get("origin_barangay"),
        origin_city:          r.get("origin_city"),
        origin_province:      r.get("origin_province"),
        origin_postal_code:   r.get("origin_postal_code"),
        origin_country_code:  r.get("origin_country_code"),
        origin_lat:           r.get("origin_lat"),
        origin_lng:           r.get("origin_lng"),
        dest_line1:           r.get("dest_line1"),
        dest_line2:           r.get("dest_line2"),
        dest_barangay:        r.get("dest_barangay"),
        dest_city:            r.get("dest_city"),
        dest_province:        r.get("dest_province"),
        dest_postal_code:     r.get("dest_postal_code"),
        dest_country_code:    r.get("dest_country_code"),
        dest_lat:             r.get("dest_lat"),
        dest_lng:             r.get("dest_lng"),
        dest_geocoding_quality:    r.get("dest_geocoding_quality"),
        dest_geocoding_source:     r.get("dest_geocoding_source"),
        dest_geocoding_provider:   r.get("dest_geocoding_provider"),
        dest_geocoding_place_id:   r.get("dest_geocoding_place_id"),
        dest_geocoding_confidence: r.get("dest_geocoding_confidence"),
        dest_geocoded_at:          r.get("dest_geocoded_at"),
        weight_grams:         r.get("weight_grams"),
        length_cm:            r.get("length_cm"),
        width_cm:             r.get("width_cm"),
        height_cm:            r.get("height_cm"),
        declared_value_cents: r.get("declared_value_cents"),
        cod_amount_cents:     r.get("cod_amount_cents"),
        special_instructions: r.get("special_instructions"),
        merchant_reference:   r.get("merchant_reference"),
        source_platform:      r.get("source_platform"),
        external_order_id:    r.get("external_order_id"),
        payment_intent_id:       r.get("payment_intent_id"),
        payment_status:          r.get("payment_status"),
        pending_dispatch_events: r.get("pending_dispatch_events"),
        idempotency_key:         r.get("idempotency_key"),
        created_at:           r.get("created_at"),
        updated_at:           r.get("updated_at"),
        scheduled_pickup_at:         r.get("scheduled_pickup_at"),
        sla_due_at:                  r.get("sla_due_at"),
        cancellation_policy_version: r.get("cancellation_policy_version"),
        booking_amount_cents:        r.get("booking_amount_cents"),
        booking_currency:            r.get("booking_currency"),
        dest_building:               r.get("dest_building"),
        dest_unit:                   r.get("dest_unit"),
        dest_area:                   r.get("dest_area"),
    }
}

/// The one write of a shipment row, on the pool or inside a transaction. The
/// status is set on insert only: a change needs its timeline row with it.
async fn upsert<'e>(executor: impl sqlx::PgExecutor<'e>, s: &Shipment) -> anyhow::Result<()> {
    let status = status_str(&s.status);
    let service_type = s.service_type.as_str();

    sqlx::query(
        r#"INSERT INTO order_intake.shipments (
            id, tenant_id, merchant_id, customer_id,
            customer_name, customer_phone, customer_email, booked_by_customer, auto_dispatch,
            awb, piece_count, status, service_type,
            origin_line1, origin_line2, origin_barangay, origin_city, origin_province,
            origin_postal_code, origin_country_code, origin_lat, origin_lng,
            dest_line1, dest_line2, dest_barangay, dest_city, dest_province,
            dest_postal_code, dest_country_code, dest_lat, dest_lng,
            dest_geocoding_quality, dest_geocoding_source, dest_geocoding_provider,
            dest_geocoding_place_id, dest_geocoding_confidence, dest_geocoded_at,
            weight_grams, length_cm, width_cm, height_cm,
            declared_value_cents, cod_amount_cents, special_instructions,
            merchant_reference, source_platform, external_order_id,
            payment_intent_id, payment_status, pending_dispatch_events, idempotency_key,
            created_at, updated_at,
            scheduled_pickup_at, cancellation_policy_version, booking_amount_cents, booking_currency,
            dest_building, dest_unit, dest_area, sla_due_at
        ) VALUES (
            $1,$2,$3,$4,$5,$6,$7,$8,$9,
            $10,$11,$12,$13,
            $14,$15,$16,$17,$18,$19,$20,$21,$22,
            $23,$24,$25,$26,$27,$28,$29,$30,$31,
            $32,$33,$34,$35,$36,$37,
            $38,$39,$40,$41,$42,$43,$44,$45,$46,$47,
            $48,$49,$50,$51,$52,$53,
            $54,$55,$56,$57,
            $58,$59,$60,$61
        )
        ON CONFLICT (id) DO UPDATE SET
            customer_name        = EXCLUDED.customer_name,
            customer_phone       = EXCLUDED.customer_phone,
            customer_email       = EXCLUDED.customer_email,
            booked_by_customer   = EXCLUDED.booked_by_customer,
            auto_dispatch        = EXCLUDED.auto_dispatch,
            origin_lat           = EXCLUDED.origin_lat,
            origin_lng           = EXCLUDED.origin_lng,
            dest_lat             = EXCLUDED.dest_lat,
            dest_lng             = EXCLUDED.dest_lng,
            dest_geocoding_quality    = EXCLUDED.dest_geocoding_quality,
            dest_geocoding_source     = EXCLUDED.dest_geocoding_source,
            dest_geocoding_provider   = EXCLUDED.dest_geocoding_provider,
            dest_geocoding_place_id   = EXCLUDED.dest_geocoding_place_id,
            dest_geocoding_confidence = EXCLUDED.dest_geocoding_confidence,
            dest_geocoded_at          = EXCLUDED.dest_geocoded_at,
            dest_building             = EXCLUDED.dest_building,
            dest_unit                 = EXCLUDED.dest_unit,
            dest_area                 = EXCLUDED.dest_area,
            special_instructions = EXCLUDED.special_instructions,
            merchant_reference   = EXCLUDED.merchant_reference,
            source_platform      = EXCLUDED.source_platform,
            external_order_id    = EXCLUDED.external_order_id,
            payment_intent_id       = EXCLUDED.payment_intent_id,
            payment_status          = EXCLUDED.payment_status,
            pending_dispatch_events = EXCLUDED.pending_dispatch_events,
            idempotency_key         = EXCLUDED.idempotency_key,
            scheduled_pickup_at  = EXCLUDED.scheduled_pickup_at,
            -- sla_due_at is set once at create and intentionally not updated on conflict.
            -- The version and the quoted total are fixed at booking.
            cancellation_policy_version = COALESCE(order_intake.shipments.cancellation_policy_version, EXCLUDED.cancellation_policy_version),
            booking_amount_cents = COALESCE(order_intake.shipments.booking_amount_cents, EXCLUDED.booking_amount_cents),
            booking_currency     = COALESCE(order_intake.shipments.booking_currency, EXCLUDED.booking_currency),
            updated_at           = EXCLUDED.updated_at"#,
    )
    .bind(s.id.inner())
    .bind(s.tenant_id.inner())
    .bind(s.merchant_id.inner())
    .bind(s.customer_id.inner())
    .bind(&s.customer_name)
    .bind(&s.customer_phone)
    .bind(s.customer_email.as_deref())
    .bind(s.booked_by_customer)
    .bind(s.auto_dispatch)
    .bind(s.awb.as_str())
    .bind(s.piece_count as i16)
    .bind(status)
    .bind(service_type)
    // origin
    .bind(&s.origin.line1)
    .bind(s.origin.line2.as_deref())
    .bind(s.origin.barangay.as_deref())
    .bind(&s.origin.city)
    .bind(&s.origin.province)
    .bind(&s.origin.postal_code)
    .bind(&s.origin.country_code)
    .bind(s.origin.coordinates.map(|c| c.lat))
    .bind(s.origin.coordinates.map(|c| c.lng))
    // destination
    .bind(&s.destination.line1)
    .bind(s.destination.line2.as_deref())
    .bind(s.destination.barangay.as_deref())
    .bind(&s.destination.city)
    .bind(&s.destination.province)
    .bind(&s.destination.postal_code)
    .bind(&s.destination.country_code)
    .bind(s.destination.coordinates.map(|c| c.lat))
    .bind(s.destination.coordinates.map(|c| c.lng))
    .bind(s.dest_geocoding.quality.as_str())
    .bind(s.dest_geocoding.source.as_deref())
    .bind(s.dest_geocoding.provider.as_deref())
    .bind(s.dest_geocoding.place_id.as_deref())
    .bind(s.dest_geocoding.confidence.as_deref())
    .bind(s.dest_geocoding.geocoded_at)
    // parcel
    .bind(s.weight.grams as i32)
    .bind(s.dimensions.map(|d| d.length_cm as i32))
    .bind(s.dimensions.map(|d| d.width_cm as i32))
    .bind(s.dimensions.map(|d| d.height_cm as i32))
    .bind(s.declared_value.map(|m| m.amount))
    .bind(s.cod_amount.map(|m| m.amount))
    .bind(s.special_instructions.as_deref())
    .bind(s.merchant_reference.as_deref())
    .bind(s.source_platform.as_deref())
    .bind(s.external_order_id.as_deref())
    .bind(s.payment_intent_id)
    .bind(s.payment_status.as_str())
    .bind(&s.pending_dispatch_events)
    .bind(s.idempotency_key.as_deref())
    .bind(s.created_at)
    .bind(s.updated_at)
    .bind(s.scheduled_pickup_at)
    .bind(s.cancellation_policy_version.as_deref())
    .bind(s.booking_amount_cents)
    .bind(s.booking_currency.as_deref())
    .bind(s.dest_parts.building.as_deref())
    .bind(s.dest_parts.unit.as_deref())
    .bind(s.dest_parts.area.as_deref())
    .bind(s.sla_due_at)
    .execute(executor)
    .await?;
    Ok(())
}

async fn insert_pieces(conn: &mut sqlx::PgConnection, pieces: &[Piece]) -> anyhow::Result<()> {
    for p in pieces {
        let status = match p.status {
            PieceStatus::Pending    => "pending",
            PieceStatus::ScannedIn  => "at_hub",
            PieceStatus::InTransit  => "in_transit",
            PieceStatus::ScannedOut => "out_for_delivery",
            PieceStatus::Delivered  => "delivered",
            PieceStatus::Missing    => "exception",
            PieceStatus::Damaged    => "exception",
        };
        sqlx::query(
            r#"INSERT INTO order_intake.shipment_pieces (
                id, shipment_id, tenant_id, piece_number, piece_awb,
                declared_weight_g,
                length_cm, width_cm, height_cm,
                description, status,
                created_at, updated_at
            )
            SELECT $1, $2,
                   (SELECT tenant_id FROM order_intake.shipments WHERE id = $2),
                   $3, $4, $5, $6, $7, $8, $9, $10, $11, $12
            ON CONFLICT (id) DO UPDATE SET
                status     = EXCLUDED.status,
                updated_at = EXCLUDED.updated_at"#,
        )
        .bind(p.id)
        .bind(p.shipment_id.inner())
        .bind(p.piece_number as i16)
        .bind(p.piece_awb.as_str())
        .bind(p.declared_weight.grams as i32)
        .bind(p.dimensions.map(|d| d.length_cm as i32))
        .bind(p.dimensions.map(|d| d.width_cm as i32))
        .bind(p.dimensions.map(|d| d.height_cm as i32))
        .bind(p.description.as_deref())
        .bind(status)
        .bind(p.created_at)
        .bind(p.updated_at)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

impl ShipmentRepository for PgShipmentRepository {
    fn store_holds<'a>(
        &'a self,
        tenant_id: Uuid,
        shipment_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            let mut conn = self.pool.acquire().await?;
            store_holds(&mut conn, tenant_id, shipment_id).await
        })
    }

    fn is_linked<'a>(
        &'a self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        carrier_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            let linked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM order_intake.shipment_partner_links \
                  WHERE tenant_id = $1 AND shipment_id = $2 AND carrier_id = $3)",
            )
            .bind(tenant_id)
            .bind(shipment_id)
            .bind(carrier_id)
            .fetch_one(&self.pool)
            .await?;
            Ok(linked)
        })
    }

    fn list<'a>(
        &'a self,
        filter: &'a ShipmentListFilter,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<(Vec<Shipment>, i64)>> + Send + 'a>> {
        Box::pin(async move {
            let total: i64 = sqlx::query_scalar(
                r#"SELECT COUNT(*) FROM order_intake.shipments
                   WHERE tenant_id = $1
                     AND ($2::uuid IS NULL OR merchant_id = $2)
                     AND ($3::text IS NULL OR status = $3)
                     AND ($4::timestamptz IS NULL OR updated_at >= $4)
                     AND ($5::timestamptz IS NULL OR updated_at < $5)
                     AND ($6::uuid IS NULL OR EXISTS (
                           SELECT 1 FROM order_intake.shipment_partner_links l
                            WHERE l.shipment_id = shipments.id
                              AND l.tenant_id   = shipments.tenant_id
                              AND l.carrier_id  = $6))
                     AND ($7::text IS NULL OR awb = $7)"#,
            )
            .bind(filter.tenant_id)
            .bind(filter.merchant_id)
            .bind(filter.status.as_deref())
            .bind(filter.updated_from)
            .bind(filter.updated_to)
            .bind(filter.partner_id)
            .bind(filter.awb.as_deref())
            .fetch_one(&self.pool)
            .await?;

            let query = format!(
                r#"SELECT {} FROM order_intake.shipments
                   WHERE tenant_id = $1
                     AND ($2::uuid IS NULL OR merchant_id = $2)
                     AND ($3::text IS NULL OR status = $3)
                     AND ($4::timestamptz IS NULL OR updated_at >= $4)
                     AND ($5::timestamptz IS NULL OR updated_at < $5)
                     AND ($8::uuid IS NULL OR EXISTS (
                           SELECT 1 FROM order_intake.shipment_partner_links l
                            WHERE l.shipment_id = shipments.id
                              AND l.tenant_id   = shipments.tenant_id
                              AND l.carrier_id  = $8))
                     AND ($9::text IS NULL OR awb = $9)
                   ORDER BY created_at DESC
                   LIMIT $6 OFFSET $7"#,
                SHIPMENT_COLS,
            );

            let rows = sqlx::query(&query)
                .bind(filter.tenant_id)
                .bind(filter.merchant_id)
                .bind(filter.status.as_deref())
                .bind(filter.updated_from)
                .bind(filter.updated_to)
                .bind(filter.limit)
                .bind(filter.offset)
                .bind(filter.partner_id)
                .bind(filter.awb.as_deref())
                .fetch_all(&self.pool)
                .await?;

            let shipments = rows
                .into_iter()
                .map(|r| row_to_shipment_row(&r).into_shipment())
                .collect::<anyhow::Result<Vec<_>>>()?;

            Ok((shipments, total))
        })
    }

    fn find_by_id<'a>(
        &'a self,
        id: &'a ShipmentId,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<Shipment>>> + Send + 'a>> {
        Box::pin(async move {
            let query = format!(
                "SELECT {} FROM order_intake.shipments WHERE id = $1",
                SHIPMENT_COLS,
            );
            let row = sqlx::query(&query)
                .bind(id.inner())
                .fetch_optional(&self.pool)
                .await?;
            row.map(|r| row_to_shipment_row(&r).into_shipment()).transpose()
        })
    }

    fn save<'a>(
        &'a self,
        s: &'a Shipment,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(upsert(&self.pool, s))
    }

    fn save_status<'a>(
        &'a self,
        s: &'a Shipment,
        change: StatusChange,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            let status = status_str(&s.status);
            let mut tx = self.pool.begin().await?;
            // Locked first: the row's `seq` must be taken in the order the changes happen.
            let from: Option<String> =
                sqlx::query_scalar("SELECT status FROM order_intake.shipments WHERE id = $1 FOR UPDATE")
                    .bind(s.id.inner())
                    .fetch_optional(&mut *tx)
                    .await?;
            let Some(from) = from else { return Ok(false) };
            if change.only_from.is_some_and(|only| status_str(&only) != from) {
                return Ok(false);
            }
            sqlx::query("UPDATE order_intake.shipments SET status = $2, updated_at = $3 WHERE id = $1")
                .bind(s.id.inner())
                .bind(status)
                .bind(s.updated_at)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                r#"INSERT INTO order_intake.shipment_events
                       (tenant_id, shipment_id, event_type, from_status, to_status, actor_id, actor_type, metadata)
                   SELECT tenant_id, id, $2, $3, $4, $5, $6,
                          jsonb_strip_nulls(jsonb_build_object(
                              'location', CASE WHEN $4 IN ('pending','confirmed','pickup_assigned','picked_up')
                                               THEN origin_city ELSE dest_city END,
                              'reason', $7::text,
                              'override', CASE WHEN $8::boolean THEN true END))
                     FROM order_intake.shipments WHERE id = $1"#,
            )
            .bind(s.id.inner())
            .bind(change.event_type)
            .bind(from)
            .bind(status)
            .bind(change.actor_id)
            .bind(change.actor_type)
            .bind(change.reason)
            .bind(change.is_override)
            .execute(&mut *tx)
            .await?;
            if let Some(event) = &change.cancel_event {
                // The row just written: the shipment is locked, so no other is newer.
                sqlx::query(
                    "UPDATE order_intake.shipment_events SET cancel_event = $2
                      WHERE seq = (SELECT MAX(seq) FROM order_intake.shipment_events WHERE shipment_id = $1)",
                )
                .bind(s.id.inner())
                .bind(event)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok(true)
        })
    }

    fn reached<'a>(
        &'a self,
        shipment_id: Uuid,
        statuses: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            Ok(sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM order_intake.shipment_events
                  WHERE shipment_id = $1 AND to_status = ANY($2))",
            )
            .bind(shipment_id)
            .bind(statuses)
            .fetch_one(&self.pool)
            .await?)
        })
    }

    fn save_booking<'a>(
        &'a self,
        s: &'a Shipment,
        extras: &'a BookingExtras,
        pieces: &'a [Piece],
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let breakdown = extras.price.as_ref().map(serde_json::to_value).transpose()?;
            let mut tx = self.pool.begin().await?;
            upsert(&mut *tx, s).await?;
            // Written here only: `upsert` never names these columns.
            sqlx::query(
                "UPDATE order_intake.shipments
                    SET fragile = $2, fee_cents = $3, fee_currency = $4, fee_breakdown = $5, booking_kind = $6,
                        partner_carrier_id = $7, partner_rate_version = $8, partner_origin = $9,
                        freight_mode = $10, visit_on = $11, checkout_url = $12
                  WHERE id = $1",
            )
            .bind(s.id.inner())
            .bind(extras.fragile)
            .bind(extras.price.as_ref().map(|p| p.amount_cents))
            .bind(extras.price.as_ref().map(|p| p.currency.as_str()))
            .bind(breakdown)
            .bind(extras.kind.map(|k| k.as_str()))
            .bind(extras.partner.as_ref().map(|p| p.carrier_id))
            .bind(extras.partner.as_ref().map(|p| p.rate_version))
            .bind(extras.partner.as_ref().map(|p| p.origin_name.as_str()))
            .bind(extras.freight_mode.map(|m| match m {
                FreightMode::Sea => "sea",
                FreightMode::Air => "air",
            }))
            .bind(extras.visit_on)
            .bind(extras.checkout_url.as_deref())
            .execute(&mut *tx)
            .await?;
            // The order is the partner's from the start.
            if let Some(partner) = &extras.partner {
                sqlx::query(
                    "INSERT INTO order_intake.shipment_partner_links (tenant_id, shipment_id, carrier_id, source)
                     VALUES ($1, $2, $3, 'booking') ON CONFLICT (shipment_id, carrier_id) DO NOTHING",
                )
                .bind(s.tenant_id.inner())
                .bind(s.id.inner())
                .bind(partner.carrier_id)
                .execute(&mut *tx)
                .await?;
            }
            insert_pieces(&mut tx, pieces).await?;
            tx.commit().await?;
            Ok(())
        })
    }

    fn booking_fee<'a>(
        &'a self,
        shipment_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<(i64, String)>>> + Send + 'a>> {
        Box::pin(async move {
            let row: Option<(Option<i64>, Option<String>)> = sqlx::query_as(
                "SELECT fee_cents, fee_currency FROM order_intake.shipments WHERE id = $1",
            )
            .bind(shipment_id)
            .fetch_optional(&self.pool)
            .await?;
            Ok(row.and_then(|(cents, currency)| cents.zip(currency)))
        })
    }

    fn booking_kind<'a>(
        &'a self,
        shipment_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send + 'a>> {
        Box::pin(async move {
            let kind: Option<Option<String>> = sqlx::query_scalar(
                "SELECT booking_kind FROM order_intake.shipments WHERE id = $1",
            )
            .bind(shipment_id)
            .fetch_optional(&self.pool)
            .await?;
            Ok(kind.flatten())
        })
    }

    fn partner_carrier_id<'a>(
        &'a self,
        shipment_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<Uuid>>> + Send + 'a>> {
        Box::pin(async move {
            let partner: Option<Option<Uuid>> = sqlx::query_scalar(
                "SELECT partner_carrier_id FROM order_intake.shipments WHERE id = $1",
            )
            .bind(shipment_id)
            .fetch_optional(&self.pool)
            .await?;
            Ok(partner.flatten())
        })
    }

    fn points_off_cents<'a>(
        &'a self,
        shipment_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<i64>> + Send + 'a>> {
        Box::pin(async move {
            let points: Option<Option<i64>> = sqlx::query_scalar(
                "SELECT (fee_breakdown->>'points_discount_cents')::bigint
                   FROM order_intake.shipments WHERE id = $1",
            )
            .bind(shipment_id)
            .fetch_optional(&self.pool)
            .await?;
            Ok(points.flatten().unwrap_or(0))
        })
    }

    fn booking_fees<'a>(
        &'a self,
        shipment_ids: &'a [Uuid],
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<std::collections::HashMap<Uuid, (i64, String)>>> + Send + 'a>> {
        Box::pin(async move {
            let rows: Vec<(Uuid, i64, String)> = sqlx::query_as(
                "SELECT id, fee_cents, fee_currency FROM order_intake.shipments
                  WHERE id = ANY($1) AND fee_cents IS NOT NULL AND fee_currency IS NOT NULL",
            )
            .bind(shipment_ids)
            .fetch_all(&self.pool)
            .await?;
            Ok(rows.into_iter().map(|(id, cents, currency)| (id, (cents, currency))).collect())
        })
    }

    fn find_by_idempotency_key<'a>(
        &'a self,
        tenant_id: Uuid,
        idempotency_key: &'a str,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<Shipment>>> + Send + 'a>> {
        Box::pin(async move {
            let query = format!(
                "SELECT {SHIPMENT_COLS} FROM order_intake.shipments WHERE tenant_id = $1 AND idempotency_key = $2"
            );
            let row = sqlx::query(&query)
                .bind(tenant_id)
                .bind(idempotency_key)
                .fetch_optional(&self.pool)
                .await?;
            row.map(|r| row_to_shipment_row(&r).into_shipment()).transpose()
        })
    }

    fn take_paid<'a>(
        &'a self,
        shipment_id: Uuid,
        intent_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<serde_json::Value>>> + Send + 'a>> {
        Box::pin(card_payment::take_paid(&self.pool, shipment_id, intent_id))
    }

    fn mark_cancelled_paid<'a>(
        &'a self,
        shipment_id: Uuid,
        intent_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(card_payment::mark_cancelled_paid(&self.pool, shipment_id, intent_id))
    }

    fn to_cash<'a>(
        &'a self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        intent_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(card_payment::to_cash(&self.pool, tenant_id, shipment_id, intent_id))
    }

    fn held<'a>(
        &'a self,
        older_than: chrono::DateTime<chrono::Utc>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Vec<Uuid>>> + Send + 'a>> {
        Box::pin(card_payment::held(&self.pool, older_than))
    }

    fn forget_held<'a>(
        &'a self,
        shipment_id: Uuid,
        sent: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(card_payment::forget_held(&self.pool, shipment_id, sent))
    }

    fn clear_held<'a>(
        &'a self,
        shipment_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(card_payment::clear_held(&self.pool, shipment_id))
    }

    fn checkout_url<'a>(
        &'a self,
        shipment_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send + 'a>> {
        Box::pin(card_payment::checkout_url(&self.pool, shipment_id))
    }

    fn outboxes_cancellations(&self) -> bool {
        true
    }

    fn stale_held<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<(i64, Vec<Uuid>)>> + Send + 'a>> {
        Box::pin(card_payment::stale_held(&self.pool))
    }

    fn cancel_if_awaiting_payment<'a>(
        &'a self,
        shipment_id: Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        self.cancel_unpaid(shipment_id, serde_json::Value::Null)
    }

    fn cancel_unpaid<'a>(
        &'a self,
        shipment_id: Uuid,
        event: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            // The whole condition is evaluated by Postgres as part of the
            // write, so a concurrent payment capture (which sets
            // payment_status = 'paid') makes this match zero rows rather than
            // being clobbered by a stale in-memory copy.
            let result = sqlx::query(
                r#"WITH cur AS (
                       SELECT id, status AS from_status FROM order_intake.shipments
                        WHERE id = $1
                          AND payment_status = 'awaiting_payment'
                          AND status IN ('pending', 'confirmed')
                          FOR UPDATE
                   ), upd AS (
                       UPDATE order_intake.shipments s SET status = 'cancelled', updated_at = NOW()
                         FROM cur WHERE s.id = cur.id
                       RETURNING s.id, s.tenant_id, s.dest_city, cur.from_status
                   )
                   INSERT INTO order_intake.shipment_events
                       (tenant_id, shipment_id, event_type, from_status, to_status, actor_type, metadata, cancel_event)
                   SELECT tenant_id, id, 'status_changed', from_status, 'cancelled', 'system',
                          jsonb_build_object('location', dest_city, 'reason_code', 'payment_expired'), $2
                     FROM upd"#,
            )
            .bind(shipment_id)
            .bind(Some(event).filter(|e| !e.is_null()))
            .execute(&self.pool)
            .await?;
            Ok(result.rows_affected() > 0)
        })
    }

    fn find_awaiting_payment_older_than<'a>(
        &'a self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Vec<Shipment>>> + Send + 'a>> {
        Box::pin(async move {
            let query = format!(
                "SELECT {SHIPMENT_COLS} FROM order_intake.shipments \
                 WHERE payment_status = 'awaiting_payment' AND created_at < $1"
            );
            let rows = sqlx::query(&query).bind(cutoff).fetch_all(&self.pool).await?;
            rows.iter()
                .map(|r| row_to_shipment_row(r).into_shipment())
                .collect::<anyhow::Result<Vec<_>>>()
        })
    }

    fn record_event<'a>(
        &'a self,
        event: NewShipmentEvent,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            // Booking milestones: `shipment.created` and `shipment.confirmed`
            // announce these, so they are born published.
            sqlx::query(
                r#"INSERT INTO order_intake.shipment_events
                       (tenant_id, shipment_id, event_type, from_status, to_status, actor_type, metadata, published_at)
                   VALUES ($1, $2, $3, $4, $5, $6,
                           jsonb_build_object('location', $7::text), NOW())"#,
            )
            .bind(event.tenant_id)
            .bind(event.shipment_id.inner())
            .bind(&event.event_type)
            .bind(event.from_status.as_deref())
            .bind(&event.to_status)
            .bind(&event.actor_type)
            .bind(event.location.as_deref())
            .execute(&self.pool)
            .await?;
            Ok(())
        })
    }

    fn settle_home_addendum<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        addendum_id: uuid::Uuid,
        captured: bool,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<crate::application::services::shipment_service::SettledAddendum>>> + Send + 'a>> {
        Box::pin(async move {
            let mut tx = self.pool.begin().await?;
            if !captured {
                sqlx::query(
                    "UPDATE order_intake.home_addenda
                        SET status = 'pending', payment_intent_id = NULL, checkout_url = NULL, decided_at = NULL
                      WHERE id = $1 AND tenant_id = $2 AND status = 'approved'",
                )
                .bind(addendum_id)
                .bind(tenant_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Ok(None);
            }
            // The trucks before, recorded on the addendum: more after it is a
            // major overflow, and an extra truck.
            let paid = sqlx::query(
                "UPDATE order_intake.home_addenda a SET status = 'paid', paid_at = NOW(),
                        trucks_before = (SELECT m.trucks FROM order_intake.home_moves m WHERE m.shipment_id = a.shipment_id)
                  WHERE a.id = $1 AND a.tenant_id = $2 AND a.status = 'approved'
                  RETURNING a.shipment_id, a.tenant_id, a.items, a.total_cents, a.trucks, a.helpers, a.crew_total,
                            a.large_estate, a.trucks_before",
            )
            .bind(addendum_id)
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let mut settled = None;
            // Already paid (a redelivery), or never approved: nothing to apply.
            if let Some(r) = paid {
                let shipment_id: uuid::Uuid = r.get("shipment_id");
                settled = Some(crate::application::services::shipment_service::SettledAddendum {
                    tenant_id: r.get("tenant_id"),
                    shipment_id,
                    addendum_id,
                    total_cents: r.get("total_cents"),
                    trucks_before: r.get::<Option<i32>, _>("trucks_before").unwrap_or(0),
                    trucks_after: r.get("trucks"),
                });
                sqlx::query(
                    "UPDATE order_intake.home_moves
                        SET items = items || $2, total_cents = total_cents + $3,
                            trucks = $4, helpers = $5, crew_total = $6, large_estate = $7
                      WHERE shipment_id = $1",
                )
                .bind(shipment_id)
                .bind(r.get::<serde_json::Value, _>("items"))
                .bind(r.get::<i64, _>("total_cents"))
                .bind(r.get::<i32, _>("trucks"))
                .bind(r.get::<i32, _>("helpers"))
                .bind(r.get::<i32, _>("crew_total"))
                .bind(r.get::<bool, _>("large_estate"))
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok(settled)
        })
    }

    fn home_survey<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<crate::domain::value_objects::home_move::HomeSurvey>>> + Send + 'a>> {
        Box::pin(async move {
            type SurveyRow = (Option<chrono::DateTime<chrono::Utc>>, i64, Option<chrono::DateTime<chrono::Utc>>);
            let row: Option<SurveyRow> = sqlx::query_as(
                "SELECT survey_at, survey_cents, survey_submitted_at FROM order_intake.home_moves WHERE shipment_id = $1",
            )
            .bind(shipment_id)
            .fetch_optional(&self.pool)
            .await?;
            Ok(row.map(|(survey_at, survey_cents, submitted_at)| crate::domain::value_objects::home_move::HomeSurvey {
                survey_at,
                survey_cents,
                submitted: submitted_at.is_some(),
            }))
        })
    }

    fn record_intake<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        shipment_id: uuid::Uuid,
        intake: (String, Option<String>, Option<f64>, serde_json::Value),
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let (source, intent, confidence, extracted) = intake;
            sqlx::query(
                r#"INSERT INTO order_intake.shipment_intake
                       (shipment_id, tenant_id, source, intent, confidence, extracted)
                   VALUES ($1, $2, $3, $4, $5, $6)
                   ON CONFLICT (shipment_id) DO NOTHING"#,
            )
            .bind(shipment_id)
            .bind(tenant_id)
            .bind(source)
            .bind(intent)
            .bind(confidence)
            .bind(extracted)
            .execute(&self.pool)
            .await?;
            Ok(())
        })
    }
}
