use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use logisticos_types::TenantId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarrierId(Uuid);

impl CarrierId {
    pub fn new() -> Self { Self(Uuid::new_v4()) }
    pub fn from_uuid(id: Uuid) -> Self { Self(id) }
    pub fn inner(&self) -> Uuid { self.0 }
}

impl Default for CarrierId {
    fn default() -> Self { Self::new() }
}

/// Delivery performance grade based on SLA compliance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PerformanceGrade {
    Excellent,  // ≥ 95%
    Good,       // ≥ 85%
    Fair,       // ≥ 70%
    Poor,       // < 70%
}

impl PerformanceGrade {
    pub fn from_rate(on_time_rate: f64) -> Self {
        if on_time_rate >= 95.0 { Self::Excellent }
        else if on_time_rate >= 85.0 { Self::Good }
        else if on_time_rate >= 70.0 { Self::Fair }
        else { Self::Poor }
    }
}

/// Per-service-type rate card entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateCard {
    pub service_type:       String,    // "same_day" | "next_day" | "standard"
    pub base_rate_cents:    i64,       // flat fee per shipment
    pub per_kg_cents:       i64,       // incremental per kg
    pub max_weight_kg:      f32,
    pub coverage_zones:     Vec<String>, // zone codes covered
}

/// SLA commitment from the carrier.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlaCommitment {
    pub on_time_target_pct:    f64,   // e.g. 95.0
    pub max_delivery_days:     u8,
    pub penalty_per_breach:    i64,   // cents deducted per SLA miss
}

impl Default for SlaCommitment {
    fn default() -> Self {
        Self {
            on_time_target_pct: 90.0,
            max_delivery_days: 3,
            penalty_per_breach: 0,
        }
    }
}

/// KYB / document verification state for the carrier.
/// Managed by admin compliance review; independent of operational status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum ComplianceStatus {
    /// No documents submitted yet (default for newly onboarded carriers).
    #[default]
    PendingSubmission,
    /// Documents received and under admin review.
    UnderReview,
    /// Fully verified and compliant.
    Compliant,
    /// Compliant but expiring within 30 days.
    ExpiringSoon,
    /// Compliance documents have expired — partner must re-submit.
    Expired,
    /// Submission was rejected; partner must correct and resubmit.
    Rejected,
    /// Compliance suspended (e.g. regulatory hold).
    Suspended,
}


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CarrierStatus {
    PendingVerification,
    Active,
    Suspended,
    Deactivated,
}

/// A 3PL carrier partner onboarded to the platform.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Carrier {
    pub id:               CarrierId,
    pub tenant_id:        TenantId,

    pub name:             String,
    pub code:             String,      // Short code e.g. "JNT", "LBC", "GRAB"
    pub contact_email:    String,
    pub contact_phone:    Option<String>,
    pub api_endpoint:     Option<String>,  // 3PL API base URL (for webhook integrations)
    /// SHA-256 hash of the carrier's API key. Never serialized to API responses.
    /// Frontend reads `has_api_key` (a bool) to know whether a key is configured.
    #[serde(skip_serializing)]
    pub api_key_hash:     Option<String>,
    /// True when `api_key_hash` is set. Computed on load; not persisted separately.
    pub has_api_key:      bool,

    pub status:             CarrierStatus,
    /// KYB / document verification state. Managed by admin; not affected by
    /// operational activate/suspend calls.
    pub compliance_status:  ComplianceStatus,
    pub sla:              SlaCommitment,
    pub rate_cards:       Vec<RateCard>,  // JSONB in DB

    // Running performance metrics
    pub total_shipments:  i64,
    pub on_time_count:    i64,
    pub failed_count:     i64,
    pub performance_grade: PerformanceGrade,

    pub onboarded_at:     DateTime<Utc>,
    pub updated_at:       DateTime<Utc>,
}

impl Carrier {
    pub fn new(
        tenant_id: TenantId,
        name: String,
        code: String,
        contact_email: String,
        sla: SlaCommitment,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: CarrierId::new(),
            tenant_id,
            name,
            code: code.to_uppercase(),
            contact_email,
            contact_phone: None,
            api_endpoint: None,
            api_key_hash: None,
            has_api_key:  false,
            status: CarrierStatus::PendingVerification,
            compliance_status: ComplianceStatus::PendingSubmission,
            sla,
            rate_cards: Vec::new(),
            total_shipments: 0,
            on_time_count: 0,
            failed_count: 0,
            performance_grade: PerformanceGrade::Good,
            onboarded_at: now,
            updated_at: now,
        }
    }

    pub fn activate(&mut self) -> anyhow::Result<()> {
        if self.status == CarrierStatus::Deactivated {
            anyhow::bail!("Cannot reactivate a deactivated carrier");
        }
        self.status = CarrierStatus::Active;
        self.updated_at = Utc::now();
        Ok(())
    }

    pub fn suspend(&mut self, _reason: &str) {
        self.status = CarrierStatus::Suspended;
        self.updated_at = Utc::now();
    }

    /// Record a delivery outcome and recompute performance grade.
    pub fn record_delivery(&mut self, on_time: bool) {
        self.total_shipments += 1;
        if on_time { self.on_time_count += 1; } else { self.failed_count += 1; }
        let rate = if self.total_shipments > 0 {
            self.on_time_count as f64 / self.total_shipments as f64 * 100.0
        } else { 0.0 };
        self.performance_grade = PerformanceGrade::from_rate(rate);
        self.updated_at = Utc::now();
    }

    pub fn on_time_rate(&self) -> f64 {
        if self.total_shipments == 0 { return 0.0; }
        self.on_time_count as f64 / self.total_shipments as f64 * 100.0
    }

    /// Find the cheapest rate card for a given service type and weight.
    pub fn quote(&self, service_type: &str, weight_kg: f32) -> Option<i64> {
        self.rate_cards
            .iter()
            .find(|r| r.service_type == service_type && r.max_weight_kg >= weight_kg)
            .map(|r| r.base_rate_cents + (r.per_kg_cents as f32 * weight_kg) as i64)
    }
}

// ── SLA record ────────────────────────────────────────────────────────────────

/// Status of a carrier's SLA commitment for a specific shipment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlaStatus {
    InTransit,
    Delivered,
    Failed,
}

impl SlaStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InTransit => "in_transit",
            Self::Delivered => "delivered",
            Self::Failed    => "failed",
        }
    }
}

/// Per-shipment SLA commitment record.
/// Created by dispatch when a carrier is allocated to a shipment.
/// Updated by the carrier Kafka consumer when delivery.completed/failed fires.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlaRecord {
    pub id:             Uuid,
    pub tenant_id:      Uuid,
    pub carrier_id:     Uuid,
    pub shipment_id:    Uuid,
    /// Destination zone, e.g. "Metro Manila", "Visayas". Used for zone-level SLA reporting.
    pub zone:           String,
    pub service_level:  String,   // "standard" | "next_day" | "same_day"
    /// When the carrier committed to deliver by.
    pub promised_by:    DateTime<Utc>,
    /// Actual delivery time — None while in-transit.
    pub delivered_at:   Option<DateTime<Utc>>,
    pub status:         SlaStatus,
    /// True = delivered on or before promised_by. None = still in transit.
    pub on_time:        Option<bool>,
    pub failure_reason: Option<String>,
    pub created_at:     DateTime<Utc>,
}

impl SlaRecord {
    pub fn new(
        tenant_id: Uuid,
        carrier_id: Uuid,
        shipment_id: Uuid,
        zone: String,
        service_level: String,
        promised_by: DateTime<Utc>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            tenant_id,
            carrier_id,
            shipment_id,
            zone,
            service_level,
            promised_by,
            delivered_at: None,
            status: SlaStatus::InTransit,
            on_time: None,
            failure_reason: None,
            created_at: now,
        }
    }

    /// Mark this record as delivered, computing on_time from promised_by.
    pub fn mark_delivered(&mut self, delivered_at: DateTime<Utc>) {
        self.delivered_at = Some(delivered_at);
        self.on_time = Some(delivered_at <= self.promised_by);
        self.status = SlaStatus::Delivered;
        // An earlier failed attempt's reason would otherwise show as a breach reason.
        self.failure_reason = None;
    }

    /// Mark this record as failed (undeliverable).
    pub fn mark_failed(&mut self, reason: &str) {
        self.status = SlaStatus::Failed;
        self.on_time = Some(false);
        self.failure_reason = Some(reason.to_owned());
    }
}

/// Aggregated SLA row per zone — returned by `GET /v1/carriers/:id/sla-summary`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneSlaRow {
    pub zone:         String,
    pub total:        i64,
    pub on_time:      i64,
    pub failed:       i64,
    /// on_time / total * 100, or 0.0 if total == 0.
    pub on_time_rate: f64,
}

// ── Marketplace entities ──────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeClass {
    Motorcycle,
    Sedan,
    Van,
    L300,
    #[serde(rename = "6wheeler")]
    SixWheeler,
    #[serde(rename = "10wheeler")]
    TenWheeler,
    Trailer,
}

impl SizeClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Motorcycle  => "motorcycle",
            Self::Sedan       => "sedan",
            Self::Van         => "van",
            Self::L300        => "l300",
            Self::SixWheeler  => "6wheeler",
            Self::TenWheeler  => "10wheeler",
            Self::Trailer     => "trailer",
        }
    }

    /// Human-readable vehicle name, for the consumer Review screen's base-fee
    /// row ("Cargo van callout"). `as_str` is the wire value and stays stable;
    /// this is display copy and may be localised later.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Motorcycle => "Motorcycle",
            Self::Sedan      => "Sedan",
            Self::Van        => "Cargo van",
            Self::L300       => "L300",
            Self::SixWheeler => "6-wheeler",
            Self::TenWheeler => "10-wheeler",
            Self::Trailer    => "Trailer",
        }
    }

    // Inherent `from_str` is total (unknown input maps to a variant); `FromStr` implies fallible.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "motorcycle"  => Ok(Self::Motorcycle),
            "sedan"       => Ok(Self::Sedan),
            "van"         => Ok(Self::Van),
            "l300"        => Ok(Self::L300),
            "6wheeler"    => Ok(Self::SixWheeler),
            "10wheeler"   => Ok(Self::TenWheeler),
            "trailer"     => Ok(Self::Trailer),
            other         => anyhow::bail!("Unknown size class: {other}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListingStatus {
    Active,
    Paused,
    Booked,
    Expired,
}

impl ListingStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active  => "active",
            Self::Paused  => "paused",
            Self::Booked  => "booked",
            Self::Expired => "expired",
        }
    }

    // Inherent `from_str` is total (unknown input maps to a variant); `FromStr` implies fallible.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "active"  => Ok(Self::Active),
            "paused"  => Ok(Self::Paused),
            "booked"  => Ok(Self::Booked),
            "expired" => Ok(Self::Expired),
            other     => anyhow::bail!("Unknown listing status: {other}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BookingStatus {
    Pending,
    Accepted,
    Rejected,
    InTransit,
    Delivered,
    Cancelled,
    Disputed,
}

impl BookingStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending   => "pending",
            Self::Accepted  => "accepted",
            Self::Rejected  => "rejected",
            Self::InTransit => "in_transit",
            Self::Delivered => "delivered",
            Self::Cancelled => "cancelled",
            Self::Disputed  => "disputed",
        }
    }

    // Inherent `from_str` is total (unknown input maps to a variant); `FromStr` implies fallible.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "pending"    => Ok(Self::Pending),
            "accepted"   => Ok(Self::Accepted),
            "rejected"   => Ok(Self::Rejected),
            "in_transit" => Ok(Self::InTransit),
            "delivered"  => Ok(Self::Delivered),
            "cancelled"  => Ok(Self::Cancelled),
            "disputed"   => Ok(Self::Disputed),
            other        => anyhow::bail!("Unknown booking status: {other}"),
        }
    }
}

/// How a marketplace booking is paid for.
///
/// `Invoice` is what every carrier-side handler implicitly assumed before the
/// buy side existed: the price lands on the merchant's ordinary invoice run and
/// the booking goes to the carrier immediately. `Online` puts a card
/// authorization in front of that.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BookingPaymentMethod {
    #[default]
    Invoice,
    Online,
}

impl BookingPaymentMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Invoice => "invoice",
            Self::Online  => "online",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "invoice" => Ok(Self::Invoice),
            "online"  => Ok(Self::Online),
            other     => anyhow::bail!("Unknown booking payment method: {other}"),
        }
    }
}

/// Where an `Online` booking's authorization hold stands.
///
/// The lifecycle is the same authorize-then-capture-or-void shape OmniDeliv
/// orders use, and for the same reason: a booking is `Pending` until a carrier
/// answers, so charging at request time would charge a merchant for a truck
/// that gets rejected.
///
/// `Pending` -> `Authorized` -> `Captured` (carrier accepted), or
/// `Pending`/`Authorized` -> `Voided` (rejected, or the response window
/// expired) / `Failed` (declined, or the checkout session expired unused).
/// Meaningless for `Invoice`, which never leaves `Pending`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BookingPaymentStatus {
    #[default]
    Pending,
    Authorized,
    Captured,
    Voided,
    Failed,
}

impl BookingPaymentStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending    => "pending",
            Self::Authorized => "authorized",
            Self::Captured   => "captured",
            Self::Voided     => "voided",
            Self::Failed     => "failed",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "pending"    => Ok(Self::Pending),
            "authorized" => Ok(Self::Authorized),
            "captured"   => Ok(Self::Captured),
            "voided"     => Ok(Self::Voided),
            "failed"     => Ok(Self::Failed),
            other        => anyhow::bail!("Unknown booking payment status: {other}"),
        }
    }

    /// Nothing more will happen to this payment.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Captured | Self::Voided | Self::Failed)
    }
}

/// A carrier's idle vehicle available for spot bookings on the marketplace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VehicleListing {
    pub id:                           Uuid,
    pub tenant_id:                    Uuid,
    pub carrier_id:                   Uuid,
    pub vehicle_plate:                String,
    pub size_class:                   SizeClass,
    pub max_weight_kg:                f32,
    pub max_volume_m3:                Option<f32>,
    pub base_price_cents:             i64,
    pub per_km_cents:                 i64,
    pub per_kg_cents:                 Option<i64>,
    pub service_area_label:           String,
    pub idle_from:                    DateTime<Utc>,
    pub idle_until:                   DateTime<Utc>,
    pub status:                       ListingStatus,
    pub carrier_response_window_mins: i32,
    pub bookings_today:               i64,
    pub revenue_today_cents:          i64,
    pub created_at:                   DateTime<Utc>,
    pub updated_at:                   DateTime<Utc>,
}

impl VehicleListing {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tenant_id:                    Uuid,
        carrier_id:                   Uuid,
        vehicle_plate:                String,
        size_class:                   SizeClass,
        max_weight_kg:                f32,
        max_volume_m3:                Option<f32>,
        base_price_cents:             i64,
        per_km_cents:                 i64,
        per_kg_cents:                 Option<i64>,
        service_area_label:           String,
        idle_from:                    DateTime<Utc>,
        idle_until:                   DateTime<Utc>,
        carrier_response_window_mins: i32,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            tenant_id,
            carrier_id,
            vehicle_plate,
            size_class,
            max_weight_kg,
            max_volume_m3,
            base_price_cents,
            per_km_cents,
            per_kg_cents,
            service_area_label,
            idle_from,
            idle_until,
            status: ListingStatus::Active,
            carrier_response_window_mins,
            bookings_today: 0,
            revenue_today_cents: 0,
            created_at: now,
            updated_at: now,
        }
    }
}

/// A spot booking placed against a `VehicleListing` by a merchant.
/// Lifecycle: pending → accepted|rejected; accepted → in_transit → delivered.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketplaceBooking {
    pub id:                 Uuid,
    pub tenant_id:          Uuid,
    pub listing_id:         Uuid,
    pub carrier_id:         Uuid,
    pub shipment_id:        Uuid,
    pub awb:                String,
    /// Masked pre-accept; unmasked after carrier accepts.
    pub consumer_name:      String,
    pub consumer_phone:     Option<String>,
    pub pickup_label:       String,
    pub dropoff_label:      String,
    pub cargo_weight_kg:    f32,
    pub cargo_volume_m3:    Option<f32>,
    pub quoted_price_cents: i64,
    pub status:             BookingStatus,
    pub pickup_at:          DateTime<Utc>,
    pub picked_up_at:       Option<DateTime<Utc>>,
    pub picked_up_by:       Option<String>,
    pub pickup_notes:       Option<String>,
    /// The merchant user who placed this booking. `None` for rows that predate
    /// the buy side -- of which there are none, since nothing could create a
    /// booking before it existed.
    pub booked_by_user_id:  Option<Uuid>,
    pub payment_method:     BookingPaymentMethod,
    pub payment_status:     BookingPaymentStatus,
    pub payment_intent_id:  Option<Uuid>,
    /// The NI hosted-checkout page this booking's hold was opened against.
    /// Read through `resumable_checkout_url`, never directly.
    pub payment_checkout_url: Option<String>,
    /// When the hold landed. The response-window clock counts from here and
    /// not from `created_at`, which predates authorization by however long the
    /// merchant spent on the card page.
    pub payment_authorized_at: Option<DateTime<Utc>>,
    /// Copied off the listing at booking time. The listing's own value is
    /// editable, and a window that moves under a booking already placed is a
    /// window nobody can be held to.
    pub response_window_mins: i32,
    /// The distance the price was computed from. Kept because the rate card on
    /// the listing is mutable, so the quote cannot be re-derived later from the
    /// listing alone.
    pub distance_km:        f32,
    /// The carrier's own driver the job is dispatched to. `None` for a booking
    /// the carrier completes by hand from the portal.
    pub driver_id:          Option<Uuid>,
    /// Last dispatch refusal code, e.g. `DRIVER_BUSY`. Cleared on a driver change.
    pub dispatch_error:     Option<String>,
    pub dispatch_assignment_id: Option<Uuid>,
    pub dispatched_at:      Option<DateTime<Utc>>,
    pub hold_placed_at:     Option<DateTime<Utc>>,
    pub hold_released_at:   Option<DateTime<Utc>>,
    pub delivered_at:       Option<DateTime<Utc>>,
    pub delivered_by:       Option<String>,
    pub delivery_notes:     Option<String>,
    pub pop_id:             Option<Uuid>,
    pub pod_id:             Option<Uuid>,
    /// For event refs only. Never serialised: booking JSON is read by carriers.
    #[serde(default, skip_serializing)]
    pub booked_by_email:    Option<String>,
    pub dispute_reason:     Option<String>,
    pub disputed_at:        Option<DateTime<Utc>>,
    pub disputed_by:        Option<Uuid>,
    pub dispute_outcome:    Option<DisputeOutcome>,
    pub dispute_resolution_notes: Option<String>,
    pub dispute_resolved_at: Option<DateTime<Utc>>,
    pub dispute_resolved_by: Option<Uuid>,
    /// Set when an operator cancelled an accepted booking.
    #[serde(default)]
    pub admin_cancelled_at: Option<DateTime<Utc>>,
    /// Never serialised: booking JSON is read by carriers and merchants.
    #[serde(default, skip_serializing)]
    pub admin_cancelled_by: Option<Uuid>,
    #[serde(default)]
    pub admin_cancel_reason: Option<String>,
    /// Captured money the merchant is owed back. Refunds are made by hand.
    #[serde(default)]
    pub refund_due:         bool,
    pub created_at:         DateTime<Utc>,
    pub updated_at:         DateTime<Utc>,
}

/// How long after a dispatch assign was attempted an operator cancel is
/// refused, so a call still running cannot put a driver on a cancelled
/// booking. Must exceed the dispatch client's timeout.
pub const DISPATCH_ATTEMPT_WINDOW_SECS: i64 = 30;

/// How an admin resolved a disputed booking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisputeOutcome {
    Delivered,
    Cancelled,
}

impl DisputeOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Cancelled => "cancelled",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "delivered" => Ok(Self::Delivered),
            "cancelled" => Ok(Self::Cancelled),
            other       => anyhow::bail!("Unknown dispute outcome: {other}"),
        }
    }
}

/// Who reported a pickup or delivery: the driver's app (via driver-ops events)
/// or the carrier's portal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionSource {
    DriverApp,
    Portal,
}

impl CompletionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DriverApp => "driver_app",
            Self::Portal    => "portal",
        }
    }
}

/// What a booking costs, from a listing's rate card and the job's quantities.
///
/// Server-side and nowhere else: the merchant states the job, never the price.
/// The quantities themselves are the merchant's word -- there is no geocoder in
/// this service to check a distance against -- but that is a commercial matter
/// rather than a security one, because the carrier sees the pickup and dropoff
/// labels and the resulting quote before accepting, and rejecting is free.
pub fn quote_price_cents(listing: &VehicleListing, distance_km: f32, weight_kg: f32) -> i64 {
    // Delegates so the marketplace booking path and the consumer quote path
    // cannot drift. See quote_breakdown.rs for the arithmetic.
    quote_breakdown_cents(listing, distance_km, weight_kg).total_cents
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BookingPaymentError {
    #[error("cannot go from payment status {from:?} to {to:?}")]
    Illegal { from: BookingPaymentStatus, to: BookingPaymentStatus },
}

impl MarketplaceBooking {
    /// A booking placed by a merchant against `listing`.
    ///
    /// `quoted_price_cents` is computed here from the listing's own rate card
    /// rather than accepted from the caller -- see `quote_price_cents`.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        listing:           &VehicleListing,
        booked_by_user_id: Uuid,
        shipment_id:       Uuid,
        awb:               String,
        consumer_name:     String,
        consumer_phone:    Option<String>,
        pickup_label:      String,
        dropoff_label:     String,
        cargo_weight_kg:   f32,
        cargo_volume_m3:   Option<f32>,
        distance_km:       f32,
        pickup_at:         DateTime<Utc>,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            tenant_id:  listing.tenant_id,
            listing_id: listing.id,
            carrier_id: listing.carrier_id,
            shipment_id,
            awb,
            consumer_name,
            consumer_phone,
            pickup_label,
            dropoff_label,
            cargo_weight_kg,
            cargo_volume_m3,
            quoted_price_cents: quote_price_cents(listing, distance_km, cargo_weight_kg),
            status: BookingStatus::Pending,
            pickup_at,
            picked_up_at: None,
            picked_up_by: None,
            pickup_notes: None,
            booked_by_user_id: Some(booked_by_user_id),
            payment_method: BookingPaymentMethod::Invoice,
            payment_status: BookingPaymentStatus::Pending,
            payment_intent_id: None,
            payment_checkout_url: None,
            payment_authorized_at: None,
            response_window_mins: listing.carrier_response_window_mins,
            distance_km,
            driver_id: None,
            dispatch_error: None,
            dispatch_assignment_id: None,
            dispatched_at: None,
            hold_placed_at: None,
            hold_released_at: None,
            delivered_at: None,
            delivered_by: None,
            delivery_notes: None,
            pop_id: None,
            pod_id: None,
            booked_by_email: None,
            dispute_reason: None,
            disputed_at: None,
            disputed_by: None,
            dispute_outcome: None,
            dispute_resolution_notes: None,
            dispute_resolved_at: None,
            dispute_resolved_by: None,
            admin_cancelled_at: None,
            admin_cancelled_by: None,
            admin_cancel_reason: None,
            refund_due: false,
            created_at: now,
            updated_at: now,
        }
    }

    /// Marks this booking as paid online. Separate from `place` so the
    /// `Invoice` path constructs exactly what it constructed before.
    pub fn with_online_payment(mut self) -> Self {
        self.payment_method = BookingPaymentMethod::Online;
        self
    }

    /// The hold landed. Idempotent against Kafka's at-least-once redelivery,
    /// and deliberately does NOT re-stamp `payment_authorized_at` on a repeat:
    /// that timestamp is the response-window clock, and restamping it would
    /// silently push the window out on every redelivery.
    pub fn payment_authorized(&mut self, intent_id: Uuid) -> Result<(), BookingPaymentError> {
        match self.payment_status {
            BookingPaymentStatus::Pending => {
                self.payment_status = BookingPaymentStatus::Authorized;
                self.payment_intent_id = Some(intent_id);
                self.payment_authorized_at = Some(Utc::now());
                self.updated_at = Utc::now();
                Ok(())
            }
            BookingPaymentStatus::Authorized => Ok(()),
            from => Err(BookingPaymentError::Illegal { from, to: BookingPaymentStatus::Authorized }),
        }
    }

    /// The carrier accepted -- take the money that was held.
    pub fn payment_captured(&mut self) -> Result<(), BookingPaymentError> {
        match self.payment_status {
            BookingPaymentStatus::Authorized => {
                self.payment_status = BookingPaymentStatus::Captured;
                self.updated_at = Utc::now();
                Ok(())
            }
            BookingPaymentStatus::Captured => Ok(()),
            from => Err(BookingPaymentError::Illegal { from, to: BookingPaymentStatus::Captured }),
        }
    }

    /// Rejected, or nobody answered inside the window -- release the hold.
    pub fn payment_voided(&mut self) -> Result<(), BookingPaymentError> {
        match self.payment_status {
            BookingPaymentStatus::Authorized => {
                self.payment_status = BookingPaymentStatus::Voided;
                self.updated_at = Utc::now();
                Ok(())
            }
            BookingPaymentStatus::Voided => Ok(()),
            from => Err(BookingPaymentError::Illegal { from, to: BookingPaymentStatus::Voided }),
        }
    }

    /// A hold landed on a booking that had already been cancelled while its
    /// checkout was open. The caller voids it at the provider first; this only
    /// records that the intent exists and is released. Never moves a booking
    /// whose payment is anything but `Pending`.
    pub fn late_hold_voided(&mut self, intent_id: Uuid) -> Result<(), BookingPaymentError> {
        match self.payment_status {
            BookingPaymentStatus::Pending => {
                self.payment_status = BookingPaymentStatus::Voided;
                self.payment_intent_id = Some(intent_id);
                self.updated_at = Utc::now();
                Ok(())
            }
            BookingPaymentStatus::Voided => Ok(()),
            from => Err(BookingPaymentError::Illegal { from, to: BookingPaymentStatus::Voided }),
        }
    }

    /// Declined at the gateway, or the checkout session expired unused.
    /// Reachable from `Pending` as well as `Authorized` -- a decline happens
    /// before any hold exists.
    pub fn payment_failed(&mut self) -> Result<(), BookingPaymentError> {
        match self.payment_status {
            BookingPaymentStatus::Pending | BookingPaymentStatus::Authorized => {
                self.payment_status = BookingPaymentStatus::Failed;
                self.updated_at = Utc::now();
                Ok(())
            }
            BookingPaymentStatus::Failed => Ok(()),
            from => Err(BookingPaymentError::Illegal { from, to: BookingPaymentStatus::Failed }),
        }
    }

    /// Whether this booking is visible to the carrier at all.
    ///
    /// An online booking whose hold has not landed must not be: it is an offer
    /// the merchant has not yet paid for, and showing it would have a carrier
    /// hold a truck for a job that may never be funded. `Invoice` bookings are
    /// visible immediately, exactly as before this feature.
    pub fn is_offered_to_carrier(&self) -> bool {
        match self.payment_method {
            BookingPaymentMethod::Invoice => true,
            BookingPaymentMethod::Online  => self.payment_status != BookingPaymentStatus::Pending,
        }
    }

    /// The hosted card page to send the merchant back to, or `None`.
    ///
    /// Gated on `Pending` rather than on the URL merely existing: once a hold
    /// is authorized the page is spent, and re-opening it invites a second
    /// authorization against the same booking -- one nothing would capture and
    /// nothing would void, since both paths only know `payment_intent_id`.
    pub fn resumable_checkout_url(&self) -> Option<&str> {
        if self.payment_method != BookingPaymentMethod::Online {
            return None;
        }
        if self.payment_status != BookingPaymentStatus::Pending {
            return None;
        }
        if self.status != BookingStatus::Pending {
            return None;
        }
        self.payment_checkout_url.as_deref()
    }

    /// Whether the carrier has run out of time to answer.
    ///
    /// Counts from `payment_authorized_at` for an online booking and from
    /// `created_at` otherwise, because an online booking is not shown to the
    /// carrier at all until the hold lands.
    pub fn response_window_expired(&self, now: DateTime<Utc>) -> bool {
        if self.status != BookingStatus::Pending {
            return false;
        }
        let from = self.payment_authorized_at.unwrap_or(self.created_at);
        (now - from).num_minutes() >= self.response_window_mins.max(1) as i64
    }

    /// Nobody answered in time. Distinct from `reject`, which is a carrier
    /// saying no; this is a carrier saying nothing.
    pub fn expire(&mut self) -> anyhow::Result<()> {
        if self.status != BookingStatus::Pending {
            anyhow::bail!("Only a pending booking can expire, current status: {}", self.status.as_str());
        }
        self.status = BookingStatus::Cancelled;
        self.updated_at = Utc::now();
        Ok(())
    }

    /// The merchant withdrew a booking the carrier has not answered yet.
    /// Distinct from `expire` (nobody answered) and `reject` (the carrier said
    /// no) so the audit trail and the log say who ended it.
    pub fn cancel_by_consumer(&mut self) -> anyhow::Result<()> {
        if self.status != BookingStatus::Pending {
            anyhow::bail!("Only a pending booking can be cancelled by the merchant, current status: {}", self.status.as_str());
        }
        self.status = BookingStatus::Cancelled;
        self.updated_at = Utc::now();
        Ok(())
    }

    /// `driver_id` is the carrier's own driver to dispatch to, or `None` when
    /// the carrier will complete the job by hand from the portal.
    pub fn accept(&mut self, driver_id: Option<Uuid>) -> anyhow::Result<()> {
        if self.status != BookingStatus::Pending {
            anyhow::bail!("Booking can only be accepted when pending, current status: {}", self.status.as_str());
        }
        self.status = BookingStatus::Accepted;
        self.driver_id = driver_id;
        self.updated_at = Utc::now();
        Ok(())
    }

    pub fn reject(&mut self) -> anyhow::Result<()> {
        if self.status != BookingStatus::Pending {
            anyhow::bail!("Booking can only be rejected when pending, current status: {}", self.status.as_str());
        }
        self.status = BookingStatus::Rejected;
        self.updated_at = Utc::now();
        Ok(())
    }

    /// True when a driver owns this job, so the carrier's portal may not
    /// report pickup or delivery on the driver's behalf.
    pub fn is_refused_for_portal(&self) -> bool { self.driver_id.is_some() }

    fn guard_source(&self, source: CompletionSource) -> anyhow::Result<()> {
        if source == CompletionSource::Portal && self.is_refused_for_portal() {
            anyhow::bail!("This booking is assigned to a driver; pickup and delivery are reported from the driver app");
        }
        Ok(())
    }

    pub fn record_pickup(
        &mut self,
        source:       CompletionSource,
        picked_up_by: Option<String>,
        notes:        Option<String>,
        at:           DateTime<Utc>,
        pop_id:       Option<Uuid>,
    ) -> anyhow::Result<()> {
        if self.status != BookingStatus::Accepted {
            anyhow::bail!("Pickup can only be recorded for accepted bookings, current status: {}", self.status.as_str());
        }
        self.guard_source(source)?;
        self.status = BookingStatus::InTransit;
        self.picked_up_at = Some(at);
        self.picked_up_by = picked_up_by;
        self.pickup_notes = notes;
        if pop_id.is_some() { self.pop_id = pop_id; }
        self.updated_at = Utc::now();
        Ok(())
    }

    /// `InTransit -> Delivered`. The driver app may also deliver straight from
    /// `Accepted` (its pickup event was lost); the portal may not.
    pub fn mark_delivered(
        &mut self,
        source:       CompletionSource,
        at:           DateTime<Utc>,
        pod_id:       Option<Uuid>,
        delivered_by: Option<String>,
        notes:        Option<String>,
    ) -> anyhow::Result<()> {
        match (&self.status, source) {
            (BookingStatus::InTransit, _) => {}
            (BookingStatus::Accepted, CompletionSource::DriverApp) => {
                if self.picked_up_at.is_none() { self.picked_up_at = Some(at); }
            }
            _ => anyhow::bail!(
                "Delivery can only be recorded for in-transit bookings, current status: {}",
                self.status.as_str()
            ),
        }
        self.guard_source(source)?;
        self.status = BookingStatus::Delivered;
        self.delivered_at = Some(at);
        if pod_id.is_some() { self.pod_id = pod_id; }
        self.delivered_by = delivered_by;
        self.delivery_notes = notes;
        self.updated_at = Utc::now();
        Ok(())
    }

    /// The merchant disputes a job in transit, or a delivery within
    /// `window_hours` of `delivered_at` (inclusive). One dispute per booking.
    pub fn dispute(&mut self, by: Uuid, reason: String, now: DateTime<Utc>, window_hours: i64) -> anyhow::Result<()> {
        if self.disputed_at.is_some() {
            anyhow::bail!("This booking has already been disputed");
        }
        match self.status {
            BookingStatus::InTransit => {}
            BookingStatus::Delivered => {
                let delivered_at = self.delivered_at
                    .ok_or_else(|| anyhow::anyhow!("Delivered booking has no delivery time to measure the dispute window from"))?;
                if now > delivered_at + chrono::Duration::hours(window_hours) {
                    anyhow::bail!("The {window_hours}-hour dispute window has closed");
                }
            }
            _ => anyhow::bail!(
                "Only an in-transit or delivered booking can be disputed, current status: {}",
                self.status.as_str()
            ),
        }
        self.status = BookingStatus::Disputed;
        self.dispute_reason = Some(reason);
        self.disputed_at = Some(now);
        self.disputed_by = Some(by);
        self.updated_at = Utc::now();
        Ok(())
    }

    /// `Disputed -> Delivered | Cancelled`. Payment is deliberately untouched:
    /// money movement after a dispute is a separate, human decision.
    pub fn resolve_dispute(&mut self, by: Uuid, outcome: DisputeOutcome, notes: String, now: DateTime<Utc>) -> anyhow::Result<()> {
        if self.status != BookingStatus::Disputed {
            anyhow::bail!("Only a disputed booking can be resolved, current status: {}", self.status.as_str());
        }
        match outcome {
            DisputeOutcome::Delivered => {
                self.status = BookingStatus::Delivered;
                if self.delivered_at.is_none() { self.delivered_at = Some(now); }
            }
            DisputeOutcome::Cancelled => self.status = BookingStatus::Cancelled,
        }
        self.dispute_outcome = Some(outcome);
        self.dispute_resolution_notes = Some(notes);
        self.dispute_resolved_at = Some(now);
        self.dispute_resolved_by = Some(by);
        self.updated_at = Utc::now();
        Ok(())
    }

    /// Whether an operator may cancel this booking: `Accepted` only, and not
    /// while its online payment is still in progress.
    pub fn check_admin_cancel(&self) -> anyhow::Result<()> {
        match self.status {
            BookingStatus::Accepted => {}
            BookingStatus::Pending => anyhow::bail!(
                "This booking is not accepted yet: the merchant can cancel it or the carrier can decline it"
            ),
            BookingStatus::InTransit | BookingStatus::Delivered => anyhow::bail!(
                "The cargo has been picked up: use a dispute instead"
            ),
            BookingStatus::Disputed => anyhow::bail!("This booking is disputed: resolve the dispute instead"),
            BookingStatus::Cancelled => anyhow::bail!("This booking is already cancelled"),
            BookingStatus::Rejected => anyhow::bail!("This booking was rejected by the carrier"),
        }
        if self.payment_method == BookingPaymentMethod::Online
            && self.payment_status == BookingPaymentStatus::Pending
        {
            anyhow::bail!("The online payment for this booking is still in progress");
        }
        Ok(())
    }

    /// `Accepted -> Cancelled` by an operator. An authorized hold must be
    /// voided first; captured money is flagged as a refund due, never moved.
    pub fn admin_cancel(&mut self, by: Uuid, reason: String, now: DateTime<Utc>) -> anyhow::Result<()> {
        self.check_admin_cancel()?;
        if self.payment_status == BookingPaymentStatus::Authorized {
            anyhow::bail!("The payment hold must be released before the booking is cancelled");
        }
        self.status = BookingStatus::Cancelled;
        self.refund_due = self.payment_status == BookingPaymentStatus::Captured;
        self.admin_cancelled_at = Some(now);
        self.admin_cancelled_by = Some(by);
        self.admin_cancel_reason = Some(reason);
        self.updated_at = now;
        Ok(())
    }

    /// A driver event that arrives after the booking has already moved on
    /// (disputed, cancelled, ...). Fills evidence gaps only; never changes
    /// status. Returns whether anything changed.
    pub fn record_late_evidence(&mut self, pop_id: Option<Uuid>, pod_id: Option<Uuid>, delivered_at: Option<DateTime<Utc>>) -> bool {
        let mut changed = false;
        if self.pop_id.is_none() && pop_id.is_some() { self.pop_id = pop_id; changed = true; }
        if self.pod_id.is_none() && pod_id.is_some() { self.pod_id = pod_id; changed = true; }
        if self.delivered_at.is_none() && delivered_at.is_some() { self.delivered_at = delivered_at; changed = true; }
        if changed { self.updated_at = Utc::now(); }
        changed
    }

    /// Swap the assigned driver. Only while the job has not been dispatched.
    pub fn change_driver(&mut self, driver_id: Option<Uuid>) -> anyhow::Result<()> {
        if self.status != BookingStatus::Accepted || self.dispatched_at.is_some() {
            anyhow::bail!("The driver can only be changed on an accepted booking that has not been dispatched");
        }
        self.driver_id = driver_id;
        self.dispatch_error = None;
        self.updated_at = Utc::now();
        Ok(())
    }
}

pub mod quote_breakdown;
pub use quote_breakdown::{quote_breakdown_cents, QuoteBreakdown};

#[cfg(test)]
mod booking_lifecycle_tests {
    use super::*;
    use chrono::Duration;

    fn booking() -> MarketplaceBooking {
        let l = VehicleListing::new(
            Uuid::new_v4(), Uuid::new_v4(), "ABC-1234".into(), SizeClass::L300,
            1_500.0, Some(12.0), 5_000, 200, Some(10), "Metro Manila".into(),
            Utc::now() - Duration::hours(1), Utc::now() + Duration::hours(6), 15,
        );
        MarketplaceBooking::place(
            &l, Uuid::new_v4(), Uuid::new_v4(), "AWB".into(), "N".into(), None,
            "p".into(), "d".into(), 100.0, None, 5.0, Utc::now(),
        )
    }

    fn in_transit() -> MarketplaceBooking {
        let mut b = booking();
        b.accept(None).unwrap();
        b.record_pickup(CompletionSource::Portal, None, None, Utc::now(), None).unwrap();
        b
    }

    fn delivered_at(t: DateTime<Utc>) -> MarketplaceBooking {
        let mut b = in_transit();
        b.mark_delivered(CompletionSource::Portal, t, None, None, None).unwrap();
        b
    }

    #[test]
    fn accept_with_driver_stores_it() {
        let d = Uuid::new_v4();
        let mut b = booking();
        b.accept(Some(d)).unwrap();
        assert_eq!(b.status, BookingStatus::Accepted);
        assert_eq!(b.driver_id, Some(d));
    }

    #[test]
    fn portal_pickup_and_delivery_are_refused_when_a_driver_is_assigned() {
        let mut b = booking();
        b.accept(Some(Uuid::new_v4())).unwrap();
        assert!(b.is_refused_for_portal());
        assert!(b.record_pickup(CompletionSource::Portal, None, None, Utc::now(), None).is_err());
        assert!(b.mark_delivered(CompletionSource::Portal, Utc::now(), None, None, None).is_err());
        assert_eq!(b.status, BookingStatus::Accepted);
        b.record_pickup(CompletionSource::DriverApp, None, None, Utc::now(), None).unwrap();
        assert!(b.mark_delivered(CompletionSource::Portal, Utc::now(), None, None, None).is_err());
        b.mark_delivered(CompletionSource::DriverApp, Utc::now(), None, None, None).unwrap();
        assert_eq!(b.status, BookingStatus::Delivered);
    }

    #[test]
    fn driver_app_delivery_may_skip_a_lost_pickup() {
        let mut b = booking();
        b.accept(Some(Uuid::new_v4())).unwrap();
        let t = Utc::now();
        b.mark_delivered(CompletionSource::DriverApp, t, Some(Uuid::new_v4()), None, None).unwrap();
        assert_eq!(b.status, BookingStatus::Delivered);
        assert_eq!(b.picked_up_at, Some(t));
        assert_eq!(b.delivered_at, Some(t));
    }

    #[test]
    fn portal_delivery_requires_in_transit() {
        let mut b = booking();
        b.accept(None).unwrap();
        assert!(b.mark_delivered(CompletionSource::Portal, Utc::now(), None, None, None).is_err());
        b.record_pickup(CompletionSource::Portal, Some("Ana".into()), None, Utc::now(), None).unwrap();
        b.mark_delivered(CompletionSource::Portal, Utc::now(), None, Some("Ben".into()), None).unwrap();
        assert_eq!(b.status, BookingStatus::Delivered);
        assert_eq!(b.delivered_by.as_deref(), Some("Ben"));
    }

    #[test]
    fn dispute_window_edges() {
        let t = Utc::now() - Duration::hours(100);
        let b = delivered_at(t);
        let mut ok = b.clone();
        ok.dispute(Uuid::new_v4(), "damaged".into(), t + Duration::hours(48), 48).unwrap();
        assert_eq!(ok.status, BookingStatus::Disputed);
        assert_eq!(ok.dispute_reason.as_deref(), Some("damaged"));
        let mut late = b.clone();
        assert!(late.dispute(Uuid::new_v4(), "damaged".into(), t + Duration::hours(48) + Duration::seconds(1), 48).is_err());
        assert_eq!(late.status, BookingStatus::Delivered);
    }

    #[test]
    fn dispute_from_in_transit_is_allowed() {
        let mut b = in_transit();
        b.dispute(Uuid::new_v4(), "never arrived".into(), Utc::now(), 48).unwrap();
        assert_eq!(b.status, BookingStatus::Disputed);
    }

    #[test]
    fn dispute_from_accepted_is_refused() {
        let mut b = booking();
        b.accept(None).unwrap();
        assert!(b.dispute(Uuid::new_v4(), "x".into(), Utc::now(), 48).is_err());
    }

    #[test]
    fn a_resolved_booking_cannot_be_disputed_again() {
        let mut b = delivered_at(Utc::now());
        let admin = Uuid::new_v4();
        b.dispute(Uuid::new_v4(), "damaged".into(), Utc::now(), 48).unwrap();
        b.resolve_dispute(admin, DisputeOutcome::Delivered, "checked".into(), Utc::now()).unwrap();
        assert_eq!(b.status, BookingStatus::Delivered);
        assert_eq!(b.dispute_outcome, Some(DisputeOutcome::Delivered));
        assert!(b.dispute(Uuid::new_v4(), "again".into(), Utc::now(), 48).is_err());
    }

    #[test]
    fn resolve_as_cancelled_keeps_payment_untouched() {
        let mut b = in_transit();
        b.payment_status = BookingPaymentStatus::Captured;
        b.dispute(Uuid::new_v4(), "lost".into(), Utc::now(), 48).unwrap();
        b.resolve_dispute(Uuid::new_v4(), DisputeOutcome::Cancelled, "refund offline".into(), Utc::now()).unwrap();
        assert_eq!(b.status, BookingStatus::Cancelled);
        assert_eq!(b.payment_status, BookingPaymentStatus::Captured);
        assert!(b.resolve_dispute(Uuid::new_v4(), DisputeOutcome::Delivered, "n".into(), Utc::now()).is_err());
    }

    #[test]
    fn resolve_as_delivered_sets_delivered_at_when_missing() {
        let mut b = in_transit();
        b.dispute(Uuid::new_v4(), "late".into(), Utc::now(), 48).unwrap();
        let now = Utc::now();
        b.resolve_dispute(Uuid::new_v4(), DisputeOutcome::Delivered, "ok".into(), now).unwrap();
        assert_eq!(b.delivered_at, Some(now));
    }

    #[test]
    fn late_evidence_never_changes_status() {
        let (pop, pod) = (Uuid::new_v4(), Uuid::new_v4());
        let t = Utc::now();
        let mut d = in_transit();
        d.dispute(Uuid::new_v4(), "x".into(), Utc::now(), 48).unwrap();
        assert!(d.record_late_evidence(Some(pop), Some(pod), Some(t)));
        assert_eq!(d.status, BookingStatus::Disputed);
        assert_eq!((d.pop_id, d.pod_id, d.delivered_at), (Some(pop), Some(pod), Some(t)));
        assert!(!d.record_late_evidence(Some(Uuid::new_v4()), Some(Uuid::new_v4()), Some(Utc::now())));
        assert_eq!((d.pop_id, d.pod_id, d.delivered_at), (Some(pop), Some(pod), Some(t)));

        let mut c = in_transit();
        c.dispute(Uuid::new_v4(), "x".into(), Utc::now(), 48).unwrap();
        c.resolve_dispute(Uuid::new_v4(), DisputeOutcome::Cancelled, "n".into(), Utc::now()).unwrap();
        assert!(c.record_late_evidence(None, Some(pod), Some(t)));
        assert_eq!(c.status, BookingStatus::Cancelled);
    }

    #[test]
    fn late_pickup_evidence_leaves_delivered_at_unset() {
        let pop = Uuid::new_v4();
        let mut b = in_transit();
        assert!(b.record_late_evidence(Some(pop), None, None));
        assert_eq!(b.pop_id, Some(pop));
        assert_eq!(b.delivered_at, None);
        assert_eq!(b.status, BookingStatus::InTransit);
        assert!(!b.record_late_evidence(Some(Uuid::new_v4()), None, None));
    }

    #[test]
    fn driver_can_change_only_before_dispatch() {
        let (d1, d2) = (Uuid::new_v4(), Uuid::new_v4());
        let mut b = booking();
        assert!(b.change_driver(Some(d1)).is_err(), "pending");
        b.accept(Some(d1)).unwrap();
        b.dispatch_error = Some("DRIVER_BUSY".into());
        b.change_driver(Some(d2)).unwrap();
        assert_eq!(b.driver_id, Some(d2));
        assert!(b.dispatch_error.is_none());
        b.dispatched_at = Some(Utc::now());
        assert!(b.change_driver(Some(d1)).is_err());
        assert_eq!(b.driver_id, Some(d2));
    }
}
