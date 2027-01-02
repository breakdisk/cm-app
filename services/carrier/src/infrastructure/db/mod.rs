pub mod booking_repo;
pub mod box_rate_repo;
pub mod partner_service_repo;
pub use box_rate_repo::{BoxRateRepository, PgBoxRateRepository, StoredBoxRates};
pub use booking_repo::{CarrierBookingRecord, CarrierBookingStore, PgCarrierBookingRepository};
pub use partner_service_repo::{PartnerServiceRepository, PgPartnerServiceRepository};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use logisticos_types::TenantId;

use crate::domain::{
    entities::{
        BookingPaymentMethod, BookingPaymentStatus, BookingStatus, Carrier, CarrierId, ComplianceStatus, DisputeOutcome,
        ListingStatus, MarketplaceBooking, SizeClass, SlaRecord, SlaStatus, VehicleListing, ZoneSlaRow,
        DISPATCH_ATTEMPT_WINDOW_SECS,
    },
    repositories::{CarrierRepository, MarketplaceRepository, SlaRecordRepository},
};

#[derive(sqlx::FromRow)]
struct CarrierRow {
    id:                Uuid,
    tenant_id:         Uuid,
    name:              String,
    code:              String,
    contact_email:     String,
    contact_phone:     Option<String>,
    api_endpoint:      Option<String>,
    api_key_hash:      Option<String>,
    status:            String,
    compliance_status: String,
    sla:               serde_json::Value,
    rate_cards:        serde_json::Value,
    total_shipments:   i64,
    on_time_count:     i64,
    failed_count:      i64,
    performance_grade: String,
    onboarded_at:      chrono::DateTime<chrono::Utc>,
    updated_at:        chrono::DateTime<chrono::Utc>,
}

impl TryFrom<CarrierRow> for Carrier {
    type Error = anyhow::Error;
    fn try_from(r: CarrierRow) -> Result<Self, Self::Error> {
        Ok(Carrier {
            id:                CarrierId::from_uuid(r.id),
            tenant_id:         TenantId::from_uuid(r.tenant_id),
            name:              r.name,
            code:              r.code,
            contact_email:     r.contact_email,
            contact_phone:     r.contact_phone,
            api_endpoint:      r.api_endpoint,
            has_api_key:       r.api_key_hash.is_some(),
            api_key_hash:      r.api_key_hash,
            status:            serde_json::from_value(serde_json::Value::String(r.status))?,
            compliance_status: serde_json::from_value(serde_json::Value::String(r.compliance_status))
                               .unwrap_or(ComplianceStatus::PendingSubmission),
            sla:               serde_json::from_value(r.sla)?,
            rate_cards:        serde_json::from_value(r.rate_cards)?,
            total_shipments:   r.total_shipments,
            on_time_count:     r.on_time_count,
            failed_count:      r.failed_count,
            performance_grade: serde_json::from_value(serde_json::Value::String(r.performance_grade))?,
            onboarded_at:      r.onboarded_at,
            updated_at:        r.updated_at,
        })
    }
}

/// A neighborhood store is a carriers row with a store profile. Ordinary
/// carrier work never sees one; `store_partners` reads them itself.
const NOT_A_STORE: &str = "NOT EXISTS (SELECT 1 FROM carrier.store_partner_profiles s \
    WHERE s.carrier_id = carriers.id AND s.tenant_id = carriers.tenant_id)";

pub struct PgCarrierRepository {
    pool: PgPool,
}

impl PgCarrierRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[async_trait]
impl CarrierRepository for PgCarrierRepository {
    async fn find_by_id(&self, id: &CarrierId) -> anyhow::Result<Option<Carrier>> {
        let row = sqlx::query_as::<_, CarrierRow>(&format!(
            "SELECT id, tenant_id, name, code, contact_email, contact_phone, api_endpoint, api_key_hash, \
             status, compliance_status, sla, rate_cards, total_shipments, on_time_count, failed_count, performance_grade, \
             onboarded_at, updated_at FROM carrier.carriers WHERE id = $1 AND {NOT_A_STORE}"
        )).bind(id.inner()).fetch_optional(&self.pool).await?;
        row.map(Carrier::try_from).transpose()
    }

    async fn find_by_code(&self, tenant_id: &TenantId, code: &str) -> anyhow::Result<Option<Carrier>> {
        let row = sqlx::query_as::<_, CarrierRow>(
            "SELECT id, tenant_id, name, code, contact_email, contact_phone, api_endpoint, api_key_hash, \
             status, compliance_status, sla, rate_cards, total_shipments, on_time_count, failed_count, performance_grade, \
             onboarded_at, updated_at FROM carrier.carriers WHERE tenant_id = $1 AND code = $2"
        ).bind(tenant_id.inner()).bind(code).fetch_optional(&self.pool).await?;
        row.map(Carrier::try_from).transpose()
    }

    async fn contact_email_in_use(&self, tenant_id: &TenantId, email: &str, except: Option<&CarrierId>) -> anyhow::Result<bool> {
        let in_use: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM carrier.carriers \
             WHERE tenant_id = $1 AND lower(btrim(contact_email)) = lower(btrim($2)) \
             AND ($3::uuid IS NULL OR id <> $3))"
        )
        .bind(tenant_id.inner())
        .bind(email)
        .bind(except.map(|id| id.inner()))
        .fetch_one(&self.pool)
        .await?;
        Ok(in_use)
    }

    async fn list(&self, tenant_id: &TenantId, limit: i64, offset: i64) -> anyhow::Result<Vec<Carrier>> {
        let rows = sqlx::query_as::<_, CarrierRow>(&format!(
            "SELECT id, tenant_id, name, code, contact_email, contact_phone, api_endpoint, api_key_hash, \
             status, compliance_status, sla, rate_cards, total_shipments, on_time_count, failed_count, performance_grade, \
             onboarded_at, updated_at FROM carrier.carriers \
             WHERE tenant_id = $1 AND status != 'deactivated' AND {NOT_A_STORE} \
             ORDER BY name ASC LIMIT $2 OFFSET $3"
        )).bind(tenant_id.inner()).bind(limit).bind(offset).fetch_all(&self.pool).await?;
        rows.into_iter().map(Carrier::try_from).collect()
    }

    async fn list_active(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<Carrier>> {
        let rows = sqlx::query_as::<_, CarrierRow>(&format!(
            "SELECT id, tenant_id, name, code, contact_email, contact_phone, api_endpoint, api_key_hash, \
             status, compliance_status, sla, rate_cards, total_shipments, on_time_count, failed_count, performance_grade, \
             onboarded_at, updated_at FROM carrier.carriers \
             WHERE tenant_id = $1 AND status = 'active' AND {NOT_A_STORE}"
        )).bind(tenant_id.inner()).fetch_all(&self.pool).await?;
        rows.into_iter().map(Carrier::try_from).collect()
    }

    async fn save(&self, c: &Carrier) -> anyhow::Result<()> {
        let status            = serde_json::to_value(&c.status)?.as_str().unwrap_or("pending_verification").to_owned();
        let compliance_status = serde_json::to_value(&c.compliance_status)?.as_str().unwrap_or("pending_submission").to_owned();
        let grade             = serde_json::to_value(&c.performance_grade)?.as_str().unwrap_or("good").to_owned();
        let sla               = serde_json::to_value(&c.sla)?;
        let rate_cards        = serde_json::to_value(&c.rate_cards)?;

        sqlx::query(
            r#"
            INSERT INTO carrier.carriers (
                id, tenant_id, name, code, contact_email, contact_phone,
                api_endpoint, api_key_hash, status, compliance_status, sla, rate_cards,
                total_shipments, on_time_count, failed_count, performance_grade,
                onboarded_at, updated_at
            ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)
            ON CONFLICT (id) DO UPDATE SET
                name = EXCLUDED.name, contact_email = EXCLUDED.contact_email,
                contact_phone = EXCLUDED.contact_phone, api_endpoint = EXCLUDED.api_endpoint,
                api_key_hash = EXCLUDED.api_key_hash, status = EXCLUDED.status,
                compliance_status = EXCLUDED.compliance_status,
                sla = EXCLUDED.sla, rate_cards = EXCLUDED.rate_cards,
                total_shipments = EXCLUDED.total_shipments, on_time_count = EXCLUDED.on_time_count,
                failed_count = EXCLUDED.failed_count, performance_grade = EXCLUDED.performance_grade,
                updated_at = EXCLUDED.updated_at
            "#
        )
        .bind(c.id.inner()).bind(c.tenant_id.inner()).bind(&c.name).bind(&c.code).bind(&c.contact_email).bind(&c.contact_phone)
        .bind(&c.api_endpoint).bind(&c.api_key_hash).bind(status).bind(compliance_status).bind(sla).bind(rate_cards)
        .bind(c.total_shipments).bind(c.on_time_count).bind(c.failed_count).bind(grade)
        .bind(c.onboarded_at).bind(c.updated_at)
        .execute(&self.pool).await?;
        Ok(())
    }
}

// ── SLA Record Repository ─────────────────────────────────────────────────────

#[derive(sqlx::FromRow)]
struct SlaRecordRow {
    id:             Uuid,
    tenant_id:      Uuid,
    carrier_id:     Uuid,
    shipment_id:    Uuid,
    zone:           String,
    service_level:  String,
    promised_by:    DateTime<Utc>,
    delivered_at:   Option<DateTime<Utc>>,
    status:         String,
    on_time:        Option<bool>,
    failure_reason: Option<String>,
    created_at:     DateTime<Utc>,
}

impl From<SlaRecordRow> for SlaRecord {
    fn from(r: SlaRecordRow) -> Self {
        let status = match r.status.as_str() {
            "delivered" => SlaStatus::Delivered,
            "failed"    => SlaStatus::Failed,
            _           => SlaStatus::InTransit,
        };
        SlaRecord {
            id:             r.id,
            tenant_id:      r.tenant_id,
            carrier_id:     r.carrier_id,
            shipment_id:    r.shipment_id,
            zone:           r.zone,
            service_level:  r.service_level,
            promised_by:    r.promised_by,
            delivered_at:   r.delivered_at,
            status,
            on_time:        r.on_time,
            failure_reason: r.failure_reason,
            created_at:     r.created_at,
        }
    }
}

pub struct PgSlaRecordRepository {
    pool: PgPool,
}

impl PgSlaRecordRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[async_trait]
impl SlaRecordRepository for PgSlaRecordRepository {
    async fn create(&self, r: &SlaRecord) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO carrier.sla_records
                (id, tenant_id, carrier_id, shipment_id, zone, service_level,
                 promised_by, status, created_at)
            VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
            ON CONFLICT (carrier_id, shipment_id) DO NOTHING
            "#
        )
        .bind(r.id).bind(r.tenant_id).bind(r.carrier_id).bind(r.shipment_id)
        .bind(&r.zone).bind(&r.service_level).bind(r.promised_by)
        .bind(r.status.as_str()).bind(r.created_at)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn find_for_tenant(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<Option<SlaRecord>> {
        let row = sqlx::query_as::<_, SlaRecordRow>(
            "SELECT id, tenant_id, carrier_id, shipment_id, zone, service_level, \
             promised_by, delivered_at, status, on_time, failure_reason, created_at \
             FROM carrier.sla_records WHERE tenant_id = $1 AND shipment_id = $2 \
             ORDER BY created_at DESC, id LIMIT 1"
        ).bind(tenant_id).bind(shipment_id).fetch_optional(&self.pool).await?;
        Ok(row.map(SlaRecord::from))
    }

    async fn find_by_shipment(&self, shipment_id: Uuid) -> anyhow::Result<Option<SlaRecord>> {
        let row = sqlx::query_as::<_, SlaRecordRow>(
            "SELECT id, tenant_id, carrier_id, shipment_id, zone, service_level, \
             promised_by, delivered_at, status, on_time, failure_reason, created_at \
             FROM carrier.sla_records WHERE shipment_id = $1 LIMIT 1"
        ).bind(shipment_id).fetch_optional(&self.pool).await?;
        Ok(row.map(SlaRecord::from))
    }

    async fn save_outcome(&self, r: &SlaRecord) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE carrier.sla_records \
             SET delivered_at = $1, status = $2, on_time = $3, failure_reason = $4 \
             WHERE id = $5"
        )
        .bind(r.delivered_at).bind(r.status.as_str()).bind(r.on_time).bind(&r.failure_reason)
        .bind(r.id)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn list_by_carrier(&self, carrier_id: Uuid, limit: i64, offset: i64) -> anyhow::Result<Vec<SlaRecord>> {
        let rows = sqlx::query_as::<_, SlaRecordRow>(
            "SELECT id, tenant_id, carrier_id, shipment_id, zone, service_level, \
             promised_by, delivered_at, status, on_time, failure_reason, created_at \
             FROM carrier.sla_records WHERE carrier_id = $1 \
             ORDER BY created_at DESC LIMIT $2 OFFSET $3"
        ).bind(carrier_id).bind(limit).bind(offset).fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(SlaRecord::from).collect())
    }

    async fn zone_summary(
        &self,
        carrier_id: Uuid,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> anyhow::Result<Vec<ZoneSlaRow>> {
        #[derive(sqlx::FromRow)]
        struct Row { zone: String, total: i64, on_time_count: i64, failed_count: i64 }

        let rows = sqlx::query_as::<_, Row>(
            r#"
            SELECT
                zone,
                COUNT(*)                                      AS total,
                COUNT(*) FILTER (WHERE on_time = true)        AS on_time_count,
                COUNT(*) FILTER (WHERE on_time = false)       AS failed_count
            FROM carrier.sla_records
            WHERE carrier_id = $1
              AND created_at >= $2
              AND created_at <  $3
              AND status != 'in_transit'
            GROUP BY zone
            ORDER BY total DESC
            "#
        ).bind(carrier_id).bind(from).bind(to).fetch_all(&self.pool).await?;

        Ok(rows.into_iter().map(|r| {
            let on_time_rate = if r.total > 0 {
                r.on_time_count as f64 / r.total as f64 * 100.0
            } else { 0.0 };
            ZoneSlaRow {
                zone:         r.zone,
                total:        r.total,
                on_time:      r.on_time_count,
                failed:       r.failed_count,
                on_time_rate,
            }
        }).collect())
    }

    async fn breach_reasons(
        &self,
        carrier_id: Uuid,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> anyhow::Result<Vec<crate::domain::repositories::BreachReasonRow>> {
        #[derive(sqlx::FromRow)]
        struct Row { reason: String, count: i64 }

        let rows = sqlx::query_as::<_, Row>(
            r#"
            SELECT
                COALESCE(NULLIF(TRIM(failure_reason), ''), 'Unspecified') AS reason,
                COUNT(*) AS count
            FROM carrier.sla_records
            WHERE carrier_id = $1
              AND on_time    = false
              AND created_at >= $2
              AND created_at <  $3
            GROUP BY reason
            ORDER BY count DESC
            LIMIT 20
            "#
        )
        .bind(carrier_id).bind(from).bind(to)
        .fetch_all(&self.pool).await?;

        Ok(rows.into_iter().map(|r| crate::domain::repositories::BreachReasonRow {
            reason: r.reason,
            count:  r.count,
        }).collect())
    }
}

// ── Marketplace Repository ────────────────────────────────────────────────────

#[derive(sqlx::FromRow)]
struct VehicleListingRow {
    id:                           Uuid,
    tenant_id:                    Uuid,
    carrier_id:                   Uuid,
    vehicle_plate:                String,
    size_class:                   String,
    max_weight_kg:                f32,
    max_volume_m3:                Option<f32>,
    base_price_cents:             i64,
    per_km_cents:                 i64,
    per_kg_cents:                 Option<i64>,
    service_area_label:           String,
    idle_from:                    DateTime<Utc>,
    idle_until:                   DateTime<Utc>,
    status:                       String,
    carrier_response_window_mins: i32,
    bookings_today:               i64,
    revenue_today_cents:          i64,
    created_at:                   DateTime<Utc>,
    updated_at:                   DateTime<Utc>,
}

impl TryFrom<VehicleListingRow> for VehicleListing {
    type Error = anyhow::Error;
    fn try_from(r: VehicleListingRow) -> Result<Self, Self::Error> {
        Ok(VehicleListing {
            id:                           r.id,
            tenant_id:                    r.tenant_id,
            carrier_id:                   r.carrier_id,
            vehicle_plate:                r.vehicle_plate,
            size_class:                   SizeClass::from_str(&r.size_class)?,
            max_weight_kg:                r.max_weight_kg,
            max_volume_m3:                r.max_volume_m3,
            base_price_cents:             r.base_price_cents,
            per_km_cents:                 r.per_km_cents,
            per_kg_cents:                 r.per_kg_cents,
            service_area_label:           r.service_area_label,
            idle_from:                    r.idle_from,
            idle_until:                   r.idle_until,
            status:                       ListingStatus::from_str(&r.status)?,
            carrier_response_window_mins: r.carrier_response_window_mins,
            bookings_today:               r.bookings_today,
            revenue_today_cents:          r.revenue_today_cents,
            created_at:                   r.created_at,
            updated_at:                   r.updated_at,
        })
    }
}

#[derive(sqlx::FromRow)]
struct MarketplaceBookingRow {
    id:                 Uuid,
    tenant_id:          Uuid,
    listing_id:         Uuid,
    carrier_id:         Uuid,
    shipment_id:        Uuid,
    awb:                String,
    consumer_name:      String,
    consumer_phone:     Option<String>,
    pickup_label:       String,
    dropoff_label:      String,
    cargo_weight_kg:    f32,
    cargo_volume_m3:    Option<f32>,
    quoted_price_cents: i64,
    status:             String,
    pickup_at:          DateTime<Utc>,
    picked_up_at:       Option<DateTime<Utc>>,
    picked_up_by:       Option<String>,
    pickup_notes:       Option<String>,
    booked_by_user_id:  Option<Uuid>,
    payment_method:     String,
    payment_status:     String,
    payment_intent_id:  Option<Uuid>,
    payment_checkout_url: Option<String>,
    payment_authorized_at: Option<DateTime<Utc>>,
    response_window_mins: i32,
    distance_km:        f32,
    driver_id: Option<Uuid>,
    dispatch_error: Option<String>,
    dispatch_assignment_id: Option<Uuid>,
    dispatched_at: Option<DateTime<Utc>>,
    hold_placed_at: Option<DateTime<Utc>>,
    hold_released_at: Option<DateTime<Utc>>,
    delivered_at: Option<DateTime<Utc>>,
    delivered_by: Option<String>,
    delivery_notes: Option<String>,
    pop_id: Option<Uuid>,
    pod_id: Option<Uuid>,
    booked_by_email: Option<String>,
    dispute_reason: Option<String>,
    disputed_at: Option<DateTime<Utc>>,
    disputed_by: Option<Uuid>,
    dispute_outcome: Option<String>,
    dispute_resolution_notes: Option<String>,
    dispute_resolved_at: Option<DateTime<Utc>>,
    dispute_resolved_by: Option<Uuid>,
    admin_cancelled_at: Option<DateTime<Utc>>,
    admin_cancelled_by: Option<Uuid>,
    admin_cancel_reason: Option<String>,
    refund_due: bool,
    created_at:         DateTime<Utc>,
    updated_at:         DateTime<Utc>,
}

impl TryFrom<MarketplaceBookingRow> for MarketplaceBooking {
    type Error = anyhow::Error;
    fn try_from(r: MarketplaceBookingRow) -> Result<Self, Self::Error> {
        Ok(MarketplaceBooking {
            id:                 r.id,
            tenant_id:          r.tenant_id,
            listing_id:         r.listing_id,
            carrier_id:         r.carrier_id,
            shipment_id:        r.shipment_id,
            awb:                r.awb,
            consumer_name:      r.consumer_name,
            consumer_phone:     r.consumer_phone,
            pickup_label:       r.pickup_label,
            dropoff_label:      r.dropoff_label,
            cargo_weight_kg:    r.cargo_weight_kg,
            cargo_volume_m3:    r.cargo_volume_m3,
            quoted_price_cents: r.quoted_price_cents,
            status:             BookingStatus::from_str(&r.status)?,
            pickup_at:          r.pickup_at,
            picked_up_at:       r.picked_up_at,
            picked_up_by:       r.picked_up_by,
            pickup_notes:       r.pickup_notes,
            booked_by_user_id:  r.booked_by_user_id,
            payment_method:     BookingPaymentMethod::from_str(&r.payment_method)?,
            payment_status:     BookingPaymentStatus::from_str(&r.payment_status)?,
            payment_intent_id:  r.payment_intent_id,
            payment_checkout_url: r.payment_checkout_url,
            payment_authorized_at: r.payment_authorized_at,
            response_window_mins: r.response_window_mins,
            distance_km:        r.distance_km,
            driver_id: r.driver_id,
            dispatch_error: r.dispatch_error,
            dispatch_assignment_id: r.dispatch_assignment_id,
            dispatched_at: r.dispatched_at,
            hold_placed_at: r.hold_placed_at,
            hold_released_at: r.hold_released_at,
            delivered_at: r.delivered_at,
            delivered_by: r.delivered_by,
            delivery_notes: r.delivery_notes,
            pop_id: r.pop_id,
            pod_id: r.pod_id,
            booked_by_email: r.booked_by_email,
            dispute_reason: r.dispute_reason,
            disputed_at: r.disputed_at,
            disputed_by: r.disputed_by,
            dispute_outcome: r.dispute_outcome.as_deref().map(DisputeOutcome::from_str).transpose()?,
            dispute_resolution_notes: r.dispute_resolution_notes,
            dispute_resolved_at: r.dispute_resolved_at,
            dispute_resolved_by: r.dispute_resolved_by,
            admin_cancelled_at: r.admin_cancelled_at,
            admin_cancelled_by: r.admin_cancelled_by,
            admin_cancel_reason: r.admin_cancel_reason,
            refund_due: r.refund_due,
            created_at:         r.created_at,
            updated_at:         r.updated_at,
        })
    }
}

const LISTING_COLS: &str =
    "id, tenant_id, carrier_id, vehicle_plate, size_class, max_weight_kg, \
     max_volume_m3, base_price_cents, per_km_cents, per_kg_cents, service_area_label, \
     idle_from, idle_until, status, carrier_response_window_mins, \
     bookings_today, revenue_today_cents, created_at, updated_at";

/// SQL twin of `MarketplaceBooking::is_offered_to_carrier`: an online booking
/// whose hold has not landed is not yet an offer. Applied before `LIMIT` so a
/// page is never short and its `COUNT` matches what the list can reach. Keep
/// the two in step.
const OFFERED_TO_CARRIER: &str =
    "(payment_method <> 'online' OR payment_status <> 'pending')";

const BOOKING_COLS: &str =
    "id, tenant_id, listing_id, carrier_id, shipment_id, awb, consumer_name, \
     consumer_phone, pickup_label, dropoff_label, cargo_weight_kg, cargo_volume_m3, \
     quoted_price_cents, status, pickup_at, picked_up_at, picked_up_by, \
     pickup_notes, booked_by_user_id, payment_method, payment_status, \
     payment_intent_id, payment_checkout_url, payment_authorized_at, \
     response_window_mins, distance_km, \
     driver_id, dispatch_error, dispatch_assignment_id, dispatched_at, hold_placed_at, hold_released_at, delivered_at, delivered_by, delivery_notes, \
     pop_id, pod_id, booked_by_email, dispute_reason, disputed_at, disputed_by, dispute_outcome, dispute_resolution_notes, dispute_resolved_at, dispute_resolved_by, \
     admin_cancelled_at, admin_cancelled_by, admin_cancel_reason, refund_due, \
     created_at, updated_at";

pub struct PgMarketplaceRepository {
    pool: PgPool,
}

impl PgMarketplaceRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

#[async_trait]
impl MarketplaceRepository for PgMarketplaceRepository {
    async fn create_listing(&self, l: &VehicleListing) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO carrier.vehicle_listings (
                id, tenant_id, carrier_id, vehicle_plate, size_class,
                max_weight_kg, max_volume_m3, base_price_cents, per_km_cents,
                per_kg_cents, service_area_label, idle_from, idle_until, status,
                carrier_response_window_mins, bookings_today, revenue_today_cents,
                created_at, updated_at
            ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)
            "#,
        )
        .bind(l.id).bind(l.tenant_id).bind(l.carrier_id).bind(&l.vehicle_plate)
        .bind(l.size_class.as_str()).bind(l.max_weight_kg).bind(l.max_volume_m3)
        .bind(l.base_price_cents).bind(l.per_km_cents).bind(l.per_kg_cents)
        .bind(&l.service_area_label).bind(l.idle_from).bind(l.idle_until)
        .bind(l.status.as_str()).bind(l.carrier_response_window_mins)
        .bind(l.bookings_today).bind(l.revenue_today_cents)
        .bind(l.created_at).bind(l.updated_at)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn find_listing_by_id(&self, id: Uuid) -> anyhow::Result<Option<VehicleListing>> {
        let row = sqlx::query_as::<_, VehicleListingRow>(
            &format!("SELECT {LISTING_COLS} FROM carrier.vehicle_listings WHERE id = $1"),
        ).bind(id).fetch_optional(&self.pool).await?;
        row.map(VehicleListing::try_from).transpose()
    }

    async fn list_listings_by_carrier(
        &self, carrier_id: Uuid, limit: i64, offset: i64,
    ) -> anyhow::Result<Vec<VehicleListing>> {
        let rows = sqlx::query_as::<_, VehicleListingRow>(
            &format!(
                "SELECT {LISTING_COLS} FROM carrier.vehicle_listings \
                 WHERE carrier_id = $1 ORDER BY created_at DESC LIMIT $2 OFFSET $3"
            ),
        ).bind(carrier_id).bind(limit).bind(offset).fetch_all(&self.pool).await?;
        rows.into_iter().map(VehicleListing::try_from).collect()
    }

    async fn list_listings_by_tenant(
        &self, tenant_id: Uuid, limit: i64, offset: i64,
    ) -> anyhow::Result<Vec<VehicleListing>> {
        let rows = sqlx::query_as::<_, VehicleListingRow>(
            &format!(
                "SELECT {LISTING_COLS} FROM carrier.vehicle_listings                  WHERE tenant_id = $1 ORDER BY created_at DESC LIMIT $2 OFFSET $3"
            ),
        ).bind(tenant_id).bind(limit).bind(offset).fetch_all(&self.pool).await?;
        rows.into_iter().map(VehicleListing::try_from).collect()
    }

    async fn count_listings_by_tenant(&self, tenant_id: Uuid) -> anyhow::Result<i64> {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM carrier.vehicle_listings WHERE tenant_id = $1",
        ).bind(tenant_id).fetch_one(&self.pool).await?;
        Ok(n)
    }

    async fn update_listing(&self, l: &VehicleListing) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE carrier.vehicle_listings SET \
             vehicle_plate = $1, size_class = $2, max_weight_kg = $3, max_volume_m3 = $4, \
             base_price_cents = $5, per_km_cents = $6, per_kg_cents = $7, \
             service_area_label = $8, idle_from = $9, idle_until = $10, status = $11, \
             carrier_response_window_mins = $12, bookings_today = $13, \
             revenue_today_cents = $14, updated_at = $15 \
             WHERE id = $16",
        )
        .bind(&l.vehicle_plate).bind(l.size_class.as_str()).bind(l.max_weight_kg)
        .bind(l.max_volume_m3).bind(l.base_price_cents).bind(l.per_km_cents)
        .bind(l.per_kg_cents).bind(&l.service_area_label).bind(l.idle_from)
        .bind(l.idle_until).bind(l.status.as_str()).bind(l.carrier_response_window_mins)
        .bind(l.bookings_today).bind(l.revenue_today_cents).bind(l.updated_at)
        .bind(l.id)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn delete_listing(&self, id: Uuid) -> anyhow::Result<bool> {
        let result = sqlx::query("DELETE FROM carrier.vehicle_listings WHERE id = $1")
            .bind(id)
            .execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    async fn create_booking(&self, b: &MarketplaceBooking) -> anyhow::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO carrier.marketplace_bookings (
                id, tenant_id, listing_id, carrier_id, shipment_id, awb,
                consumer_name, consumer_phone, pickup_label, dropoff_label,
                cargo_weight_kg, cargo_volume_m3, quoted_price_cents, status,
                pickup_at, picked_up_at, picked_up_by, pickup_notes, created_at, updated_at,
                booked_by_user_id, payment_method, payment_status, payment_intent_id,
                payment_checkout_url, payment_authorized_at, response_window_mins, distance_km,
                driver_id, dispatch_error, dispatch_assignment_id, dispatched_at, hold_placed_at, hold_released_at, delivered_at, delivered_by, delivery_notes, pop_id, pod_id, booked_by_email, dispute_reason, disputed_at, disputed_by, dispute_outcome, dispute_resolution_notes, dispute_resolved_at, dispute_resolved_by
            ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,
                      $21,$22,$23,$24,$25,$26,$27,$28,
                      $29,$30,$31,$32,$33,$34,$35,$36,$37,$38,$39,$40,$41,$42,$43,$44,$45,$46,$47)
            "#,
        )
        .bind(b.id).bind(b.tenant_id).bind(b.listing_id).bind(b.carrier_id)
        .bind(b.shipment_id).bind(&b.awb).bind(&b.consumer_name).bind(&b.consumer_phone)
        .bind(&b.pickup_label).bind(&b.dropoff_label).bind(b.cargo_weight_kg)
        .bind(b.cargo_volume_m3).bind(b.quoted_price_cents).bind(b.status.as_str())
        .bind(b.pickup_at).bind(b.picked_up_at).bind(&b.picked_up_by)
        .bind(&b.pickup_notes).bind(b.created_at).bind(b.updated_at)
        .bind(b.booked_by_user_id).bind(b.payment_method.as_str())
        .bind(b.payment_status.as_str()).bind(b.payment_intent_id)
        .bind(&b.payment_checkout_url).bind(b.payment_authorized_at)
        .bind(b.response_window_mins).bind(b.distance_km)
        .bind(b.driver_id)
        .bind(&b.dispatch_error)
        .bind(b.dispatch_assignment_id)
        .bind(b.dispatched_at)
        .bind(b.hold_placed_at)
        .bind(b.hold_released_at)
        .bind(b.delivered_at)
        .bind(&b.delivered_by)
        .bind(&b.delivery_notes)
        .bind(b.pop_id)
        .bind(b.pod_id)
        .bind(&b.booked_by_email)
        .bind(&b.dispute_reason)
        .bind(b.disputed_at)
        .bind(b.disputed_by)
        .bind(b.dispute_outcome.map(|o| o.as_str()))
        .bind(&b.dispute_resolution_notes)
        .bind(b.dispute_resolved_at)
        .bind(b.dispute_resolved_by)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn find_booking_by_id(&self, id: Uuid) -> anyhow::Result<Option<MarketplaceBooking>> {
        let row = sqlx::query_as::<_, MarketplaceBookingRow>(
            &format!("SELECT {BOOKING_COLS} FROM carrier.marketplace_bookings WHERE id = $1"),
        ).bind(id).fetch_optional(&self.pool).await?;
        row.map(MarketplaceBooking::try_from).transpose()
    }

    async fn list_bookings_by_carrier(
        &self, carrier_id: Uuid, limit: i64, offset: i64,
    ) -> anyhow::Result<Vec<MarketplaceBooking>> {
        let rows = sqlx::query_as::<_, MarketplaceBookingRow>(
            &format!(
                "SELECT {BOOKING_COLS} FROM carrier.marketplace_bookings \
                 WHERE carrier_id = $1 ORDER BY created_at DESC LIMIT $2 OFFSET $3"
            ),
        ).bind(carrier_id).bind(limit).bind(offset).fetch_all(&self.pool).await?;
        rows.into_iter().map(MarketplaceBooking::try_from).collect()
    }

    async fn list_bookings_by_tenant(
        &self, tenant_id: Uuid, limit: i64, offset: i64,
    ) -> anyhow::Result<Vec<MarketplaceBooking>> {
        let rows = sqlx::query_as::<_, MarketplaceBookingRow>(
            &format!(
                "SELECT {BOOKING_COLS} FROM carrier.marketplace_bookings                  WHERE tenant_id = $1 AND {OFFERED_TO_CARRIER}                  ORDER BY created_at DESC LIMIT $2 OFFSET $3"
            ),
        ).bind(tenant_id).bind(limit).bind(offset).fetch_all(&self.pool).await?;
        rows.into_iter().map(MarketplaceBooking::try_from).collect()
    }

    async fn count_bookings_by_tenant(&self, tenant_id: Uuid) -> anyhow::Result<i64> {
        let n: i64 = sqlx::query_scalar(
            &format!(
                "SELECT COUNT(*) FROM carrier.marketplace_bookings                  WHERE tenant_id = $1 AND {OFFERED_TO_CARRIER}"
            ),
        ).bind(tenant_id).fetch_one(&self.pool).await?;
        Ok(n)
    }

    async fn save_booking(&self, b: &MarketplaceBooking) -> anyhow::Result<()> {
        // The payment columns join the mutable set: the authorized consumer,
        // accept's capture and reject's void all advance them on an
        // already-persisted row. `payment_method`, `response_window_mins` and
        // `distance_km` are deliberately absent -- all three are fixed when
        // the booking is placed and must not move under it afterwards.
        sqlx::query(
            "UPDATE carrier.marketplace_bookings SET \
             status = $1, picked_up_at = $2, picked_up_by = $3, pickup_notes = $4, \
             updated_at = $5, payment_status = $6, payment_intent_id = $7, \
             payment_authorized_at = $8, driver_id = $9, dispatch_error = $10, dispatch_assignment_id = $11, dispatched_at = $12, hold_placed_at = $13, hold_released_at = $14, delivered_at = $15, delivered_by = $16, delivery_notes = $17, pop_id = $18, pod_id = $19, dispute_reason = $20, disputed_at = $21, disputed_by = $22, dispute_outcome = $23, dispute_resolution_notes = $24, dispute_resolved_at = $25, dispute_resolved_by = $26 WHERE id = $27",
        )
        .bind(b.status.as_str()).bind(b.picked_up_at).bind(&b.picked_up_by)
        .bind(&b.pickup_notes).bind(b.updated_at)
        .bind(b.payment_status.as_str()).bind(b.payment_intent_id)
        .bind(b.payment_authorized_at)
        .bind(b.driver_id)
        .bind(&b.dispatch_error)
        .bind(b.dispatch_assignment_id)
        .bind(b.dispatched_at)
        .bind(b.hold_placed_at)
        .bind(b.hold_released_at)
        .bind(b.delivered_at)
        .bind(&b.delivered_by)
        .bind(&b.delivery_notes)
        .bind(b.pop_id)
        .bind(b.pod_id)
        .bind(&b.dispute_reason)
        .bind(b.disputed_at)
        .bind(b.disputed_by)
        .bind(b.dispute_outcome.map(|o| o.as_str()))
        .bind(&b.dispute_resolution_notes)
        .bind(b.dispute_resolved_at)
        .bind(b.dispute_resolved_by)
        .bind(b.id)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn transition_booking(
        &self,
        b: &MarketplaceBooking,
        expected_status: &crate::domain::entities::BookingStatus,
        expected_payment: crate::domain::entities::BookingPaymentStatus,
    ) -> anyhow::Result<bool> {
        // Same mutable column set as `save_booking`, guarded on the state the
        // caller read. `rows_affected() == 0` means the booking moved first.
        let res = sqlx::query(
            "UPDATE carrier.marketplace_bookings SET \
             status = $1, picked_up_at = $2, picked_up_by = $3, pickup_notes = $4, \
             updated_at = $5, payment_status = $6, payment_intent_id = $7, \
             payment_authorized_at = $8, driver_id = $9, dispatch_error = $10, dispatch_assignment_id = $11, dispatched_at = $12, hold_placed_at = $13, hold_released_at = $14, delivered_at = $15, delivered_by = $16, delivery_notes = $17, pop_id = $18, pod_id = $19, dispute_reason = $20, disputed_at = $21, disputed_by = $22, dispute_outcome = $23, dispute_resolution_notes = $24, dispute_resolved_at = $25, dispute_resolved_by = $26 \
             WHERE id = $27 AND tenant_id = $28 AND status = $29 AND payment_status = $30",
        )
        .bind(b.status.as_str()).bind(b.picked_up_at).bind(&b.picked_up_by)
        .bind(&b.pickup_notes).bind(b.updated_at)
        .bind(b.payment_status.as_str()).bind(b.payment_intent_id)
        .bind(b.payment_authorized_at)
        .bind(b.driver_id)
        .bind(&b.dispatch_error)
        .bind(b.dispatch_assignment_id)
        .bind(b.dispatched_at)
        .bind(b.hold_placed_at)
        .bind(b.hold_released_at)
        .bind(b.delivered_at)
        .bind(&b.delivered_by)
        .bind(&b.delivery_notes)
        .bind(b.pop_id)
        .bind(b.pod_id)
        .bind(&b.dispute_reason)
        .bind(b.disputed_at)
        .bind(b.disputed_by)
        .bind(b.dispute_outcome.map(|o| o.as_str()))
        .bind(&b.dispute_resolution_notes)
        .bind(b.dispute_resolved_at)
        .bind(b.dispute_resolved_by)
        .bind(b.id).bind(b.tenant_id)
        .bind(expected_status.as_str()).bind(expected_payment.as_str())
        .execute(&self.pool).await?;
        Ok(res.rows_affected() == 1)
    }

    async fn save_booking_payment_reference(&self, b: &MarketplaceBooking) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE carrier.marketplace_bookings SET              payment_intent_id = $1, payment_checkout_url = $2, updated_at = $3              WHERE id = $4",
        )
        .bind(b.payment_intent_id).bind(&b.payment_checkout_url).bind(b.updated_at).bind(b.id)
        .execute(&self.pool).await?;
        Ok(())
    }

    async fn find_available_listings(
        &self,
        tenant_id:     Uuid,
        min_weight_kg: f32,
        size_class:    Option<&str>,
        at:            DateTime<Utc>,
        limit:         i64,
        only:          Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<VehicleListing>> {
        // `$3::text IS NULL OR size_class = $3` keeps this one statement rather
        // than two: an optional filter concatenated into the SQL is how a
        // marketplace search grows an injection point.
        let rows = sqlx::query_as::<_, VehicleListingRow>(
            &format!(
                "SELECT {LISTING_COLS} FROM carrier.vehicle_listings \
                 WHERE tenant_id = $1 \
                   AND status = 'active' \
                   AND max_weight_kg >= $2 \
                   AND ($3::text IS NULL OR size_class = $3) \
                   AND idle_from <= $4 AND idle_until > $4 \
                   AND ($6::uuid[] IS NULL OR carrier_id = ANY($6)) \
                 ORDER BY base_price_cents ASC, per_km_cents ASC \
                 LIMIT $5"
            ),
        )
        .bind(tenant_id).bind(min_weight_kg).bind(size_class).bind(at).bind(limit).bind(only)
        .fetch_all(&self.pool).await?;
        rows.into_iter().map(VehicleListing::try_from).collect()
    }

    async fn list_bookings_by_booker(
        &self, tenant_id: Uuid, user_id: Uuid, limit: i64, offset: i64,
    ) -> anyhow::Result<Vec<MarketplaceBooking>> {
        let rows = sqlx::query_as::<_, MarketplaceBookingRow>(
            &format!(
                "SELECT {BOOKING_COLS} FROM carrier.marketplace_bookings \
                 WHERE tenant_id = $1 AND booked_by_user_id = $2 \
                 ORDER BY created_at DESC LIMIT $3 OFFSET $4"
            ),
        ).bind(tenant_id).bind(user_id).bind(limit).bind(offset)
        .fetch_all(&self.pool).await?;
        rows.into_iter().map(MarketplaceBooking::try_from).collect()
    }

    async fn list_pending_bookings(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
        // Oldest first: the ones nearest their deadline are the ones the sweep
        // must not run out of budget before reaching.
        let rows = sqlx::query_as::<_, MarketplaceBookingRow>(
            &format!(
                "SELECT {BOOKING_COLS} FROM carrier.marketplace_bookings \
                 WHERE status = 'pending' ORDER BY created_at ASC LIMIT $1"
            ),
        ).bind(limit).fetch_all(&self.pool).await?;
        rows.into_iter().map(MarketplaceBooking::try_from).collect()
    }

    async fn find_booking_for_driver_event(&self, shipment_id: Uuid) -> anyhow::Result<Option<MarketplaceBooking>> {
        let row = sqlx::query_as::<_, MarketplaceBookingRow>(
            &format!(
                "SELECT {BOOKING_COLS} FROM carrier.marketplace_bookings \
                 WHERE shipment_id = $1 AND driver_id IS NOT NULL \
                   AND status IN ('accepted','in_transit','disputed','delivered','cancelled') \
                 ORDER BY created_at DESC LIMIT 1"
            ),
        ).bind(shipment_id).fetch_optional(&self.pool).await?;
        row.map(MarketplaceBooking::try_from).transpose()
    }

    async fn list_bookings_awaiting_dispatch(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
        // A refusal code stops retries; only 'DISPATCH_UNAVAILABLE' (dispatch
        // was unreachable) is worth trying again.
        let rows = sqlx::query_as::<_, MarketplaceBookingRow>(
            &format!(
                "SELECT {BOOKING_COLS} FROM carrier.marketplace_bookings \
                 WHERE status = 'accepted' AND driver_id IS NOT NULL AND dispatched_at IS NULL \
                   AND (dispatch_error IS NULL OR dispatch_error = 'DISPATCH_UNAVAILABLE') \
                 ORDER BY updated_at ASC LIMIT $1"
            ),
        ).bind(limit).fetch_all(&self.pool).await?;
        rows.into_iter().map(MarketplaceBooking::try_from).collect()
    }

    async fn mark_hold_released(&self, tenant_id: Uuid, booking_id: Uuid, at: DateTime<Utc>) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "UPDATE carrier.marketplace_bookings SET hold_released_at = $1, updated_at = $1 \
             WHERE id = $2 AND tenant_id = $3 AND hold_released_at IS NULL",
        ).bind(at).bind(booking_id).bind(tenant_id).execute(&self.pool).await?;
        Ok(r.rows_affected() == 1)
    }

    async fn record_dispatch_outcome(
        &self,
        tenant_id: Uuid,
        booking_id: Uuid,
        expected_driver_id: Uuid,
        actual_driver_id: Uuid,
        assignment_id: Option<Uuid>,
        dispatched_at: Option<DateTime<Utc>>,
        dispatch_error: Option<String>,
    ) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "UPDATE carrier.marketplace_bookings SET \
                driver_id = $4, \
                dispatch_assignment_id = COALESCE($5, dispatch_assignment_id), \
                dispatched_at = COALESCE($6, dispatched_at), \
                dispatch_error = $7, updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $2 AND driver_id = $3 AND dispatched_at IS NULL",
        )
        .bind(booking_id).bind(tenant_id).bind(expected_driver_id).bind(actual_driver_id)
        .bind(assignment_id).bind(dispatched_at).bind(dispatch_error)
        .execute(&self.pool).await?;
        Ok(r.rows_affected() == 1)
    }

    async fn set_booking_driver(&self, tenant_id: Uuid, booking_id: Uuid, driver_id: Option<Uuid>) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "UPDATE carrier.marketplace_bookings SET driver_id = $3, dispatch_error = NULL, updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $2 AND status = 'accepted' AND dispatched_at IS NULL \
               AND ($3::uuid IS NOT NULL \
                    OR (dispatch_error IS NOT NULL AND dispatch_error <> 'DISPATCH_UNAVAILABLE'))",
        ).bind(booking_id).bind(tenant_id).bind(driver_id).execute(&self.pool).await?;
        Ok(r.rows_affected() == 1)
    }

    async fn transition_lifecycle(
        &self,
        b: &MarketplaceBooking,
        expected_status: &crate::domain::entities::BookingStatus,
    ) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "UPDATE carrier.marketplace_bookings SET \
             status = $1, \
             picked_up_at = COALESCE($2, picked_up_at), picked_up_by = COALESCE($3, picked_up_by), \
             pickup_notes = COALESCE($4, pickup_notes), \
             delivered_at = COALESCE($5, delivered_at), delivered_by = COALESCE($6, delivered_by), \
             delivery_notes = COALESCE($7, delivery_notes), \
             pop_id = COALESCE($8, pop_id), pod_id = COALESCE($9, pod_id), \
             updated_at = $10 \
             WHERE id = $11 AND tenant_id = $12 AND status = $13",
        )
        .bind(b.status.as_str()).bind(b.picked_up_at).bind(&b.picked_up_by).bind(&b.pickup_notes)
        .bind(b.delivered_at).bind(&b.delivered_by).bind(&b.delivery_notes)
        .bind(b.pop_id).bind(b.pod_id).bind(b.updated_at)
        .bind(b.id).bind(b.tenant_id).bind(expected_status.as_str())
        .execute(&self.pool).await?;
        Ok(r.rows_affected() == 1)
    }

    async fn transition_dispute(
        &self,
        b: &MarketplaceBooking,
        expected_status: &crate::domain::entities::BookingStatus,
    ) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "UPDATE carrier.marketplace_bookings SET \
             status = $1, \
             dispute_reason = $2, disputed_at = $3, disputed_by = $4, \
             dispute_outcome = $5, dispute_resolution_notes = $6, \
             dispute_resolved_at = $7, dispute_resolved_by = $8, \
             delivered_at = COALESCE(delivered_at, $9), \
             updated_at = $10 \
             WHERE id = $11 AND tenant_id = $12 AND status = $13",
        )
        .bind(b.status.as_str())
        .bind(&b.dispute_reason).bind(b.disputed_at).bind(b.disputed_by)
        .bind(b.dispute_outcome.map(|o| o.as_str())).bind(&b.dispute_resolution_notes)
        .bind(b.dispute_resolved_at).bind(b.dispute_resolved_by)
        .bind(b.delivered_at).bind(b.updated_at)
        .bind(b.id).bind(b.tenant_id).bind(expected_status.as_str())
        .execute(&self.pool).await?;
        Ok(r.rows_affected() == 1)
    }

    async fn claim_dispatch_attempt(&self, tenant_id: Uuid, booking_id: Uuid, driver_id: Uuid) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "UPDATE carrier.marketplace_bookings SET dispatch_attempted_at = NOW() \
             WHERE id = $1 AND tenant_id = $2 AND driver_id = $3 \
               AND status = 'accepted' AND dispatched_at IS NULL",
        ).bind(booking_id).bind(tenant_id).bind(driver_id).execute(&self.pool).await?;
        Ok(r.rows_affected() == 1)
    }

    async fn transition_admin_cancel(
        &self,
        b: &MarketplaceBooking,
        expected_payment: BookingPaymentStatus,
    ) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "UPDATE carrier.marketplace_bookings SET \
             status = $1, payment_status = $2, \
             admin_cancelled_at = $3, admin_cancelled_by = $4, admin_cancel_reason = $5, \
             refund_due = $6, updated_at = $7 \
             WHERE id = $8 AND tenant_id = $9 AND status = 'accepted' AND picked_up_at IS NULL \
               AND payment_status = $10 \
               AND (dispatch_attempted_at IS NULL \
                    OR dispatch_attempted_at < NOW() - make_interval(secs => $11))",
        )
        .bind(b.status.as_str()).bind(b.payment_status.as_str())
        .bind(b.admin_cancelled_at).bind(b.admin_cancelled_by).bind(&b.admin_cancel_reason)
        .bind(b.refund_due).bind(b.updated_at)
        .bind(b.id).bind(b.tenant_id).bind(expected_payment.as_str())
        .bind(DISPATCH_ATTEMPT_WINDOW_SECS as f64)
        .execute(&self.pool).await?;
        Ok(r.rows_affected() == 1)
    }

    async fn fill_late_evidence(
        &self,
        tenant_id: Uuid,
        booking_id: Uuid,
        pop_id: Option<Uuid>,
        pod_id: Option<Uuid>,
        delivered_at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<bool> {
        let r = sqlx::query(
            "UPDATE carrier.marketplace_bookings SET \
             pop_id = COALESCE(pop_id, $3), pod_id = COALESCE(pod_id, $4), \
             delivered_at = COALESCE(delivered_at, $5), updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $2",
        )
        .bind(booking_id).bind(tenant_id).bind(pop_id).bind(pod_id).bind(delivered_at)
        .execute(&self.pool).await?;
        Ok(r.rows_affected() == 1)
    }

    async fn list_bookings_awaiting_hold_release(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
        let rows = sqlx::query_as::<_, MarketplaceBookingRow>(
            &format!(
                "SELECT {BOOKING_COLS} FROM carrier.marketplace_bookings \
                 WHERE status IN ('rejected','cancelled') \
                   AND hold_placed_at IS NOT NULL AND hold_released_at IS NULL \
                   AND dispute_outcome IS NULL AND admin_cancelled_at IS NULL \
                 ORDER BY updated_at ASC LIMIT $1"
            ),
        ).bind(limit).fetch_all(&self.pool).await?;
        rows.into_iter().map(MarketplaceBooking::try_from).collect()
    }
}
