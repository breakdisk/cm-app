use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;
use crate::domain::entities::{ProofOfDelivery, OtpCode, ProofOfPickup};
use crate::domain::events::OutboxEvent;

#[async_trait]
pub trait PodRepository: Send + Sync {
    /// Always tenant-scoped: another tenant's id reads as absent.
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<ProofOfDelivery>>;
    async fn find_by_shipment(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<Option<ProofOfDelivery>>;
    async fn save(&self, pod: &ProofOfDelivery) -> anyhow::Result<()>;
    /// Saves `pod` in place of another driver's draft, which is deleted. Fails
    /// with [`ProofConflict`], changing nothing, if that one was submitted meanwhile.
    async fn replace_draft(&self, draft: Uuid, pod: &ProofOfDelivery) -> anyhow::Result<()>;
    /// Saves a submitted proof and queues its event, both or neither. False,
    /// with nothing written, when the stored proof is no longer a draft.
    async fn save_submitted(&self, pod: &ProofOfDelivery, event: &OutboxEvent) -> anyhow::Result<bool>;
}

#[async_trait]
pub trait OtpRepository: Send + Sync {
    async fn find_active_by_shipment(&self, shipment_id: Uuid, tenant_id: Uuid) -> anyhow::Result<Option<OtpCode>>;
    async fn save(&self, otp: &OtpCode) -> anyhow::Result<()>;
    /// Atomically spends one attempt against the PIN before it is compared.
    /// Returns the attempts used including this one, or `None` when the PIN is locked.
    async fn claim_attempt(&self, id: Uuid, max_attempts: i32) -> anyhow::Result<Option<i32>>;
    /// Hands back the attempt claimed by a correct PIN, so a legitimate check never counts.
    async fn release_attempt(&self, id: Uuid) -> anyhow::Result<()>;
}

// ── Proof of Pickup ────────────────────────────────────────────────────────────

#[async_trait]
pub trait PickupRepository: Send + Sync {
    /// Always tenant-scoped: another tenant's id reads as absent.
    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<ProofOfPickup>>;
    /// Returns the most recent POP (any status) for a shipment, within the tenant.
    async fn find_by_shipment(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<Option<ProofOfPickup>>;
    /// Returns the completed (submitted) POP for a shipment, or None if pickup has
    /// not yet been captured. Used by the carrier/container assignment guard to block
    /// sea-container loading until the chain of custody is open.
    /// Tenant-bound: another tenant's POP never satisfies this tenant's gate.
    async fn find_completed_by_shipment(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<Option<ProofOfPickup>>;
    /// Upsert — idempotent; uses `ON CONFLICT (id) DO UPDATE` for draft → submitted transitions.
    async fn save(&self, pop: &ProofOfPickup) -> anyhow::Result<()>;
    /// As [`PodRepository::save_submitted`], for a pickup.
    async fn save_submitted(&self, pop: &ProofOfPickup, event: &OutboxEvent) -> anyhow::Result<bool>;
}

// ── Shipment Telemetry ─────────────────────────────────────────────────────────

/// A single immutable telemetry entry in the append-only `shipment_telemetry_logs` table.
/// NEVER update rows — insert new rows for corrections (event_type = "correction").
#[derive(Debug, Clone)]
pub struct TelemetryEntry {
    pub tenant_id:        Uuid,
    pub shipment_id:      Uuid,
    pub task_id:          Option<Uuid>,
    pub driver_id:        Option<Uuid>,
    /// Event classification, e.g. "pickup_scan", "delivery_attempt", "pod_submitted",
    /// "pop_submitted", "out_of_bounds_handover", "correction".
    pub event_type:       String,
    /// Device clock timestamp — canonical event time for SLA calculations.
    pub device_timestamp: DateTime<Utc>,
    /// Backend receipt time.
    pub server_timestamp: DateTime<Utc>,
    pub lat:              Option<f64>,
    pub lng:              Option<f64>,
    /// Freeform JSON payload for event-specific metadata.
    pub metadata:         serde_json::Value,
}

#[async_trait]
pub trait TelemetryRepository: Send + Sync {
    /// Append a single telemetry entry. Must never fail silently — caller decides
    /// whether to propagate the error or swallow it (fire-and-forget paths use `warn!`).
    async fn append(&self, entry: TelemetryEntry) -> anyhow::Result<()>;

    /// Query recent telemetry for a shipment, ordered by device_timestamp DESC.
    async fn list_for_shipment(
        &self,
        tenant_id:   Uuid,
        shipment_id: Uuid,
        limit:       u32,
    ) -> anyhow::Result<Vec<TelemetryEntry>>;
}

// ── Shipment billing context (driven port → order-intake) ──────────────────────

/// What is to be collected at pickup: the booked price of a box not paid
/// online, else 0.
#[derive(Debug, Clone, PartialEq)]
pub struct PickupDue {
    pub cents:       i64,
    pub currency:    String,
    pub paid_online: bool,
}

/// Booking-time billing classification for a shipment, owned by order-intake.
///
/// POP reads this at `initiate_pickup` so the billing track and the amount due
/// come from the booking record rather than from the driver's handset.
#[derive(Debug, Clone)]
pub struct ShipmentBillingContext {
    /// `None` against an order-intake that does not say: not known.
    pub due:                  Option<PickupDue>,
    /// `ServiceType::as_str()` — "standard" | "express" | "same_day" |
    /// "balikbayan" | "international".
    pub service_code:         String,
    /// Declared value in cents; `None` when the merchant booked without one.
    pub declared_value_cents: Option<i64>,
    /// The recipient's phone, from the booking. The delivery PIN is sent here and
    /// nowhere else -- a caller-supplied phone is what let a driver mint their
    /// own PIN. `None` only against an order-intake predating the field.
    pub customer_phone:       Option<String>,
    /// The user who booked the shipment (`shipment.merchant_id`, stamped from
    /// `claims.user_id` for merchants and customers alike). Evidence reads by an
    /// owner-role caller are allowed only when this is the caller. `None` only
    /// against an order-intake predating the field: unverifiable, so refused.
    pub merchant_id:          Option<Uuid>,
}

/// order-intake said, explicitly, that the shipment is not this tenant's: it
/// does not exist, or it belongs to another tenant (the two are deliberately
/// indistinguishable). Carried inside the `anyhow::Error` of a failed lookup so
/// callers can tell it from an outage, which is refused (503) rather than
/// treated as a pass: ownership that cannot be verified writes nothing.
#[derive(Debug)]
pub struct ShipmentNotFound(pub Uuid);

impl std::fmt::Display for ShipmentNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "shipment {} not found", self.0)
    }
}

impl std::error::Error for ShipmentNotFound {}

/// A save that was refused because it would replace a submitted proof, or add a
/// second one for its shipment. Carried inside the `anyhow::Error` of the save.
#[derive(Debug)]
pub struct ProofConflict(pub Uuid);

impl std::fmt::Display for ProofConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proof {} cannot be saved: it, or another for its shipment, is already recorded", self.0)
    }
}

impl std::error::Error for ProofConflict {}

/// Driven port — resolves a shipment's billing classification from order-intake,
/// for the caller's tenant. Implemented in `infrastructure/external/order_intake.rs`.
#[async_trait]
pub trait ShipmentBillingContextSource: Send + Sync {
    /// A shipment that is missing, or belongs to a tenant other than `tenant_id`,
    /// fails with [`ShipmentNotFound`]; every other failure is an outage.
    async fn fetch(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<ShipmentBillingContext>;
}

// ── Repricing a box at the door (driven port → order-intake) ──────────────────

/// The service type of the visit that brings a customer their packing.
pub const PACKING_DELIVERY: &str = "packing_delivery";

#[derive(Debug, Clone, serde::Serialize)]
pub struct BoxPriceRequest {
    pub size_ids: Vec<String>,
    /// Set: the price the customer agreed to, to be stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agreed_total_cents: Option<i64>,
    pub actor_id: Uuid,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BoxPriceAnswer {
    Ok(serde_json::Value),
    /// order-intake's refusal, its body passed to the driver as it is.
    Refused { status: u16, body: serde_json::Value },
}

/// An error means order-intake did not answer.
#[async_trait]
pub trait BoxPricing: Send + Sync {
    async fn box_sizes(&self, shipment_id: Uuid) -> anyhow::Result<BoxPriceAnswer>;
    async fn box_price(&self, shipment_id: Uuid, request: &BoxPriceRequest) -> anyhow::Result<BoxPriceAnswer>;
}

// ── Job holder (driven port → driver-ops) ─────────────────────────────────────

/// Which leg of a shipment a proof is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobLeg {
    Pickup,
    Delivery,
}

impl JobLeg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pickup => "pickup",
            Self::Delivery => "delivery",
        }
    }
}

/// Driven port — whether the driver holds this leg of the shipment. An error
/// means driver-ops did not answer, never "no".
#[async_trait]
pub trait JobHolderSource: Send + Sync {
    async fn holds(
        &self,
        tenant_id: Uuid,
        shipment_id: Uuid,
        driver_id: Uuid,
        leg: JobLeg,
        task_id: Option<Uuid>,
    ) -> anyhow::Result<bool>;
}
