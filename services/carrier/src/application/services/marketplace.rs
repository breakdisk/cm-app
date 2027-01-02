use std::sync::Arc;

use chrono::{DateTime, Utc};
use logisticos_events::{envelope::Event, payloads::MarketplaceBookingRef, producer::KafkaProducer, topics};
use serde::Deserialize;
use uuid::Uuid;

use logisticos_errors::{AppError, AppResult};

use crate::application::services::service_gate::ServiceGate;
use crate::domain::{
    entities::{
        BookingPaymentMethod, BookingPaymentStatus, BookingStatus, CompletionSource, DisputeOutcome, ListingStatus,
        MarketplaceBooking, SizeClass, VehicleListing,
    },
    partner_services::Service,
    repositories::{CarrierRepository, MarketplaceRepository},
};

/// Why a call to `services/dispatch` did not do what was asked.
#[derive(Debug)]
pub enum DispatchCallError {
    /// Dispatch understood and said no, with one of its reason codes
    /// (`ALREADY_BOOKED`, `DRIVER_BUSY`, ...).
    Refused(String),
    /// Transport failure, 5xx, auth failure or an unreadable answer: retryable.
    Unavailable(anyhow::Error),
}

impl std::fmt::Display for DispatchCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(code) => write!(f, "dispatch refused: {code}"),
            Self::Unavailable(e) => write!(f, "dispatch unavailable: {e:#}"),
        }
    }
}

/// What dispatch says it assigned. `driver_id` is the driver actually on the
/// assignment, which differs from the one asked for when dispatch's idempotent
/// assign returned an assignment made earlier for another driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssignedDispatch {
    pub assignment_id: Uuid,
    pub driver_id:     Uuid,
}

/// The shipment side of a marketplace booking. Dispatch owns the shipment; the
/// carrier asks it to hold, validate and assign.
#[async_trait::async_trait]
pub trait MarketplaceDispatch: Send + Sync {
    async fn place_hold(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError>;
    async fn release_hold(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError>;
    /// Operator release for a booking that has ended: also frees a shipment
    /// already dispatched whose driver assignment is over. Refused with
    /// `DRIVER_ACTIVE` while the driver is still on it.
    async fn release_ended_booking(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError>;
    /// Read-only: may an accepted booking's shipment be ended? Refused with
    /// `DRIVER_ACTIVE` or `ALREADY_COLLECTED`.
    async fn can_end_booking(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError>;
    async fn validate_driver(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid, carrier_id: Uuid, driver_id: Uuid) -> Result<(), DispatchCallError>;
    async fn assign_driver(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid, carrier_id: Uuid, driver_id: Uuid) -> Result<AssignedDispatch, DispatchCallError>;
}

/// Who a shipment belongs to, as order-intake records it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ShipmentOwner {
    pub tenant_id:   Uuid,
    /// The id of the user who created the shipment.
    pub merchant_id: Uuid,
    /// The shipment's own tracking number, the only one a booking records.
    pub awb:         String,
}

/// Order-intake owns shipments; the carrier asks it whose one is before
/// booking it, because booking takes the shipment out of platform dispatch.
#[async_trait::async_trait]
pub trait ShipmentDirectory: Send + Sync {
    /// `None` when there is no such shipment. `Err` when that cannot be known.
    async fn owner(&self, shipment_id: Uuid) -> anyhow::Result<Option<ShipmentOwner>>;
}

/// A hold opened at `services/payments`, and where to send the merchant to
/// complete it.
#[derive(Debug, Clone)]
pub struct AuthorizedIntent {
    pub intent_id:    Uuid,
    pub checkout_url: String,
}

/// The money side of a marketplace booking.
///
/// A trait rather than a concrete client so the service is testable without a
/// payments service, and so a deployment with no gateway configured can wire
/// `None` and lose only the `Online` method -- see `MarketplaceService::new`.
#[async_trait::async_trait]
pub trait BookingPayments: Send + Sync {
    /// Ring-fence the quote. Does not take the money: a booking is `Pending`
    /// until a carrier answers, and a merchant must not be charged for a truck
    /// that gets rejected.
    async fn authorize(
        &self,
        tenant_id: Uuid,
        booking_id: Uuid,
        amount_cents: i64,
        currency: &str,
        return_url: &str,
    ) -> anyhow::Result<AuthorizedIntent>;

    /// The carrier accepted -- take what was held.
    async fn capture(&self, intent_id: Uuid) -> anyhow::Result<()>;

    /// Rejected, or the response window ran out -- release it.
    async fn void(&self, intent_id: Uuid) -> anyhow::Result<()>;
}

/// Identity/contact block shared by every marketplace booking event.
/// `merchant_email` comes from the booking; `carrier_email` from the caller that has it.
fn booking_ref(b: &MarketplaceBooking, carrier_email: Option<String>) -> MarketplaceBookingRef {
    MarketplaceBookingRef {
        booking_id:       b.id,
        listing_id:       b.listing_id,
        carrier_id:       b.carrier_id,
        tenant_id:        b.tenant_id,
        shipment_id:      b.shipment_id,
        awb:              b.awb.clone(),
        pickup_label:     b.pickup_label.clone(),
        dropoff_label:    b.dropoff_label.clone(),
        merchant_user_id: b.booked_by_user_id,
        merchant_email:   b.booked_by_email.clone(),
        carrier_email,
    }
}

/// Release `booking`'s dispatch hold if it has one outstanding, and record it.
/// Never fails: a failed release leaves `hold_released_at` NULL so the sweeper
/// retries it.
pub(crate) async fn release_booking_hold(
    repo: &dyn MarketplaceRepository,
    dispatch: Option<&Arc<dyn MarketplaceDispatch>>,
    booking: &mut MarketplaceBooking,
) {
    if booking.hold_placed_at.is_none() || booking.hold_released_at.is_some() {
        return;
    }
    let Some(dispatch) = dispatch else { return };
    match dispatch.release_hold(booking.tenant_id, booking.shipment_id, booking.id).await {
        Ok(()) => {
            // Narrow single-column write: a whole-row save here would clobber
            // concurrent compare-and-set writes made during the dispatch call.
            let at = Utc::now();
            match repo.mark_hold_released(booking.tenant_id, booking.id, at).await {
                Ok(_) => booking.hold_released_at = Some(at),
                // The release happened; only the record is missing. Releasing
                // again is idempotent, so the sweeper will tidy it.
                Err(e) => tracing::error!(booking_id = %booking.id, err = %e, "hold released but not recorded"),
            }
        }
        Err(e) => tracing::error!(booking_id = %booking.id, err = %e,
            "dispatch hold release failed; the sweeper will retry"),
    }
}

/// The compare-and-set lost: the booking moved (accepted, rejected, cancelled,
/// or its payment state changed) between our read and our write. Surfaces as
/// `AppError::BusinessRule`, never a 500, and the expiry sweep treats it as
/// "someone else already dealt with it".
#[derive(Debug, thiserror::Error)]
#[error("booking {0} was changed by someone else while this request was in flight")]
pub struct BookingTransitionConflict(pub Uuid);

pub(crate) const CONFLICT_MESSAGE: &str =
    "This booking was just updated by someone else. Refresh and check its current status.";

/// Why a pending booking is being ended; picks the domain transition and the log line.
#[derive(Clone, Copy)]
enum CancelReason {
    Expired,
    MerchantCancelled,
    PaymentFailed,
    HoldRefused,
    Operator,
}

impl CancelReason {
    /// The `reason` carried on `marketplace.booking.cancelled`.
    fn as_str(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::MerchantCancelled => "merchant",
            Self::PaymentFailed => "payment_failed",
            Self::HoldRefused => "hold_refused",
            Self::Operator => "operator",
        }
    }
}

// ── Input types ───────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct CreateListingCommand {
    pub vehicle_plate:                String,
    pub size_class:                   String,
    pub max_weight_kg:                f32,
    pub max_volume_m3:                Option<f32>,
    pub base_price_cents:             i64,
    pub per_km_cents:                 i64,
    pub per_kg_cents:                 Option<i64>,
    pub service_area_label:           String,
    pub idle_from:                    DateTime<Utc>,
    pub idle_until:                   DateTime<Utc>,
    #[serde(default = "default_response_window")]
    pub carrier_response_window_mins: i32,
}

fn default_response_window() -> i32 { 15 }

#[derive(Debug, Deserialize)]
pub struct UpdateListingPatch {
    pub status:                       Option<String>,
    pub base_price_cents:             Option<i64>,
    pub per_km_cents:                 Option<i64>,
    pub per_kg_cents:                 Option<i64>,
    pub idle_until:                   Option<DateTime<Utc>>,
    pub service_area_label:           Option<String>,
    pub max_weight_kg:                Option<f32>,
    pub max_volume_m3:                Option<f32>,
    pub carrier_response_window_mins: Option<i32>,
}

/// What a merchant states about the job. Deliberately no price field: the
/// quote is computed server-side from the listing's own rate card, and a
/// client-supplied price is a client-supplied discount.
#[derive(Debug, Deserialize)]
pub struct CreateBookingCommand {
    pub listing_id:      Uuid,
    /// The shipment this vehicle is being booked for.
    pub shipment_id:     Uuid,
    /// Accepted so existing clients keep working, and ignored: the booking
    /// records the shipment's own AWB, looked up with its owner.
    #[serde(default)]
    pub awb:             String,
    #[serde(default)]
    pub consumer_name:   String,
    #[serde(default)]
    pub consumer_phone:  Option<String>,
    #[serde(default)]
    pub pickup_label:    String,
    #[serde(default)]
    pub dropoff_label:   String,
    pub cargo_weight_kg: f32,
    #[serde(default)]
    pub cargo_volume_m3: Option<f32>,
    /// Priced against the listing's `per_km_cents`.
    #[serde(default)]
    pub distance_km:     f32,
    pub pickup_at:       DateTime<Utc>,
    /// `"invoice"` (default -- bill it on the merchant's ordinary invoice run,
    /// which is what the carrier-side handlers always implicitly assumed) or
    /// `"online"`.
    #[serde(default)]
    pub payment_method:  BookingPaymentMethod,
}

/// A placed booking, plus the card page when one is needed.
#[derive(Debug)]
pub struct PlacedBooking {
    pub booking:      MarketplaceBooking,
    /// `Some` only for `Online`. The merchant must complete this before the
    /// carrier ever sees the booking.
    pub checkout_url: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum BookingError {
    #[error("listing {0} is not available to book")]
    Unavailable(Uuid),
    #[error("this vehicle cannot carry {requested}kg (max {max}kg)")]
    TooHeavy { requested: f32, max: f32 },
    #[error("online payment is not configured for this deployment")]
    OnlineUnavailable,
    /// Dispatch refused the hold; carries its reason code, which the portal
    /// matches on (`ALREADY_BOOKED`, `ALREADY_DISPATCHED`, ...).
    #[error("{0}")]
    HoldRefused(String),
    #[error("The dispatch service is unavailable, so this shipment cannot be booked right now. Try again shortly.")]
    DispatchUnavailable,
    /// Missing, another tenant's or another merchant's: one answer for all
    /// three, so shipment ids cannot be probed.
    #[error("shipment {0} not found")]
    ShipmentNotFound(Uuid),
    #[error("The shipment service is unavailable, so this shipment cannot be booked right now. Try again shortly.")]
    DirectoryUnavailable,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<BookingError> for AppError {
    fn from(e: BookingError) -> Self {
        match e {
            BookingError::Unavailable(id) =>
                AppError::NotFound { resource: "VehicleListing", id: id.to_string() },
            BookingError::TooHeavy { .. } | BookingError::OnlineUnavailable =>
                AppError::BusinessRule(e.to_string()),
            BookingError::HoldRefused(code) => AppError::Conflict(code),
            BookingError::DispatchUnavailable | BookingError::DirectoryUnavailable =>
                AppError::ServiceUnavailable(e.to_string()),
            BookingError::ShipmentNotFound(id) =>
                AppError::NotFound { resource: "Shipment", id: id.to_string() },
            BookingError::Other(inner) => AppError::internal(inner),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct RecordPickupInput {
    pub picked_up_by:  Option<String>,
    pub pickup_notes:  Option<String>,
}

/// Body of `POST .../deliver`: the carrier completes an outside-driver job from
/// the portal. Unknown keys are refused so a misspelled field is not silently
/// dropped.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverBookingInput {
    /// Who received the cargo (<= 200 chars).
    #[serde(default)]
    pub received_by: Option<String>,
    /// Free-text delivery notes (<= 1000 chars).
    #[serde(default)]
    pub notes: Option<String>,
}

/// Which driver-ops topic a completion event came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverEventKind {
    Pickup,
    Delivery,
}

/// What `apply_driver_event` did with an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverEventOutcome {
    /// Not a marketplace booking's shipment (or another tenant's): ignored.
    NotMarketplace,
    /// The booking moved to its next status.
    Applied,
    /// The booking had already moved on; only missing proof ids / times were filled.
    Evidence,
    /// Nothing to change (a redelivery).
    Noop,
}

/// Body of `POST .../accept`. No driver means the carrier completes the job
/// from the portal ("outside driver"). A misspelled key (`driverId`) is a 422,
/// never "no driver": this call takes the merchant's money.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptBookingInput {
    #[serde(default)]
    pub driver_id: Option<Uuid>,
}

/// Parses the accept body. Empty means "outside driver"; anything else must
/// be exactly `{"driver_id": <uuid|null>}`.
pub fn parse_accept_body(body: &[u8]) -> AppResult<AcceptBookingInput> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(AcceptBookingInput::default());
    }
    serde_json::from_slice(body).map_err(|e| AppError::Validation(format!("invalid accept body: {e}")))
}

/// Trim; empty after trim is absent; longer than `max` chars is refused.
fn bounded_text(field: &str, v: Option<String>, max: usize) -> AppResult<Option<String>> {
    let Some(v) = v else { return Ok(None) };
    let v = v.trim();
    if v.is_empty() { return Ok(None) }
    if v.chars().count() > max {
        return Err(AppError::Validation(format!("{field} must be at most {max} characters")));
    }
    Ok(Some(v.to_string()))
}

/// The booking after an accept / change of driver. `dispatch_pending` is true
/// while the assignment is still being retried because dispatch was unreachable.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AcceptedBooking {
    #[serde(flatten)]
    pub booking: MarketplaceBooking,
    pub dispatch_pending: bool,
}

/// Body of `POST .../dispute`. `reason` is 1..=1000 chars after trimming.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisputeBookingInput {
    pub reason: String,
}

/// Body of `POST .../admin-cancel`. `reason` is 1..=1000 chars after trimming.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminCancelBookingInput {
    pub reason: String,
}

/// The booking after an operator cancel. `shipment_released` is false when
/// freeing it failed and "release shipment" is still owed.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AdminCancellation {
    pub booking: MarketplaceBooking,
    pub shipment_released: bool,
}

/// Body of `POST .../resolve-dispute`. `resolution_notes` is 1..=2000 chars
/// after trimming.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveDisputeInput {
    pub outcome:          DisputeOutcome,
    pub resolution_notes: String,
}

/// Trim; empty after trim or longer than `max` chars is a validation error.
fn required_text(field: &str, v: String, max: usize) -> AppResult<String> {
    let v = v.trim();
    if v.is_empty() {
        return Err(AppError::Validation(format!("{field} is required")));
    }
    if v.chars().count() > max {
        return Err(AppError::Validation(format!("{field} must be at most {max} characters")));
    }
    Ok(v.to_string())
}

/// A booking accepted but not dispatched for this long is flagged
/// `DISPATCH_UNAVAILABLE` (and keeps being retried).
const DISPATCH_UNAVAILABLE_AFTER_MINS: i64 = 30;
/// Bookings handled per sweeper tick.
const DISPATCH_SWEEP_BATCH: i64 = 50;

// ── Service ───────────────────────────────────────────────────────────────────

pub struct MarketplaceService {
    repo:  Arc<dyn MarketplaceRepository>,
    kafka: Arc<KafkaProducer>,
    /// `None` when no payments URL is configured. Online booking is then
    /// refused with a clear business-rule error rather than the service
    /// failing to start -- payment is an optional capability here, exactly as
    /// it is in OmniDeliv and order-intake.
    payments: Option<Arc<dyn BookingPayments>>,
    currency: String,
    payment_return_url_base: String,
    /// `None` when no dispatch URL is configured. Booking then fails closed:
    /// a booking that cannot hold its shipment could be dispatched twice.
    dispatch: Option<Arc<dyn MarketplaceDispatch>>,
    /// `None` when no order-intake URL is configured. Booking then fails
    /// closed: without it a caller could reserve someone else's shipment.
    shipments: Option<Arc<dyn ShipmentDirectory>>,
    /// Source of the carrier's `contact_email` for event refs.
    carriers: Option<Arc<dyn CarrierRepository>>,
    /// Asked before a partner's listing is shown or booked. Not optional, so
    /// no wiring can skip the check by leaving it out.
    gate: Arc<ServiceGate>,
    /// Hours after delivery a merchant may still dispute. Always within the
    /// bound `sanitize_dispute_window_hours` enforces.
    dispute_window_hours: i64,
    #[cfg(test)]
    pub(crate) published: std::sync::Mutex<Vec<(String, serde_json::Value)>>,
}

impl MarketplaceService {
    pub fn new(
        repo: Arc<dyn MarketplaceRepository>,
        kafka: Arc<KafkaProducer>,
        gate: Arc<ServiceGate>,
    ) -> Self {
        Self {
            repo,
            kafka,
            payments: None,
            currency: "AED".into(),
            payment_return_url_base: String::new(),
            dispatch: None,
            shipments: None,
            carriers: None,
            gate,
            dispute_window_hours: crate::config::DEFAULT_DISPUTE_WINDOW_HOURS,
            #[cfg(test)]
            published: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub fn with_dispatch(mut self, d: Arc<dyn MarketplaceDispatch>) -> Self {
        self.dispatch = Some(d);
        self
    }

    pub fn with_shipments(mut self, d: Arc<dyn ShipmentDirectory>) -> Self {
        self.shipments = Some(d);
        self
    }

    #[cfg(test)]
    pub fn with_gate(mut self, gate: Arc<ServiceGate>) -> Self {
        self.gate = gate;
        self
    }

    pub fn with_carriers(mut self, repo: Arc<dyn CarrierRepository>) -> Self {
        self.carriers = Some(repo);
        self
    }

    /// Sets the post-delivery dispute window. A value outside `1..=720` falls
    /// back to the default (`Duration::hours` panics on overflow).
    pub fn with_dispute_window(mut self, hours: i64) -> Self {
        self.dispute_window_hours = crate::config::sanitize_dispute_window_hours(hours);
        self
    }

    /// The carrier's contact email for event refs. `None` when unconfigured or
    /// the lookup fails: a missing email must never fail the business operation.
    async fn carrier_email(&self, carrier_id: Uuid) -> Option<String> {
        let repo = self.carriers.as_ref()?;
        match repo.find_by_id(&crate::domain::entities::CarrierId::from_uuid(carrier_id)).await {
            Ok(c) => c.map(|c| c.contact_email),
            Err(e) => {
                tracing::warn!(%carrier_id, err = %e, "carrier email lookup failed; event goes without it");
                None
            }
        }
    }

    /// Publish one marketplace event; failures are logged, never propagated.
    async fn emit<T: serde::Serialize>(&self, topic: &str, event_type: &str, tenant_id: Uuid, payload: T) {
        #[cfg(test)]
        if let Ok(v) = serde_json::to_value(&payload) {
            if let Ok(mut g) = self.published.lock() { g.push((topic.to_string(), v)); }
        }
        let ev = Event::new("logisticos/carrier", event_type, tenant_id, payload);
        if let Err(e) = self.kafka.publish_event(topic, &ev).await {
            tracing::warn!("Failed to publish {event_type}: {e}");
        }
    }

    /// Releases the dispatch hold for a booking that has ended, recording
    /// `hold_released_at`. A failure leaves it NULL for `sweep_hold_releases`.
    pub(crate) async fn release_hold_for(&self, booking: &mut MarketplaceBooking) {
        release_booking_hold(self.repo.as_ref(), self.dispatch.as_ref(), booking).await;
    }

    /// Ends a booking whose payment failed: cancelled event + hold release.
    /// The status write is the caller's.
    pub(crate) async fn after_payment_failed(&self, booking: &mut MarketplaceBooking, newly_cancelled: bool) {
        if newly_cancelled {
            self.publish_cancelled(booking, CancelReason::PaymentFailed).await;
        }
        self.release_hold_for(booking).await;
    }

    /// Retries every hold release that failed (or was lost to a crash) after
    /// its booking ended.
    pub async fn sweep_hold_releases(&self) -> anyhow::Result<usize> {
        const BATCH: i64 = 200;
        let mut released = 0;
        for mut booking in self.repo.list_bookings_awaiting_hold_release(BATCH).await? {
            self.release_hold_for(&mut booking).await;
            if booking.hold_released_at.is_some() { released += 1; }
        }
        Ok(released)
    }

    async fn publish_cancelled(&self, booking: &MarketplaceBooking, reason: CancelReason) {
        let payload = logisticos_events::payloads::MarketplaceBookingCancelled {
            booking:      booking_ref(booking, self.carrier_email(booking.carrier_id).await),
            reason:       reason.as_str().to_string(),
            cancelled_at: Utc::now().to_rfc3339(),
            refund_due:   booking.refund_due,
            reason_text:  booking.admin_cancel_reason.clone(),
        };
        self.emit(topics::MARKETPLACE_BOOKING_CANCELLED, "marketplace.booking.cancelled", booking.tenant_id, payload).await;
    }

    /// Enables the `Online` payment method. Without this every booking is
    /// `Invoice`, which is the behaviour that predates this feature.
    pub fn with_payments(
        mut self,
        payments: Arc<dyn BookingPayments>,
        currency: String,
        payment_return_url_base: String,
    ) -> Self {
        self.payments = Some(payments);
        self.currency = currency;
        self.payment_return_url_base = payment_return_url_base;
        self
    }

    pub async fn create_listing(
        &self,
        tenant_id: Uuid,
        carrier_id: Uuid,
        cmd: CreateListingCommand,
    ) -> AppResult<VehicleListing> {
        let size_class = SizeClass::from_str(&cmd.size_class)
            .map_err(|e| AppError::BusinessRule(e.to_string()))?;

        if cmd.idle_until <= cmd.idle_from {
            return Err(AppError::BusinessRule("idle_until must be after idle_from".into()));
        }

        let listing = VehicleListing::new(
            tenant_id,
            carrier_id,
            cmd.vehicle_plate,
            size_class,
            cmd.max_weight_kg,
            cmd.max_volume_m3,
            cmd.base_price_cents,
            cmd.per_km_cents,
            cmd.per_kg_cents,
            cmd.service_area_label,
            cmd.idle_from,
            cmd.idle_until,
            cmd.carrier_response_window_mins,
        );
        self.repo.create_listing(&listing).await.map_err(AppError::internal)?;
        Ok(listing)
    }

    pub async fn list_listings(
        &self,
        carrier_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> AppResult<Vec<VehicleListing>> {
        self.repo
            .list_listings_by_carrier(carrier_id, limit.clamp(1, 100), offset.max(0))
            .await
            .map_err(AppError::internal)
    }

    /// The page window the admin lists actually serve: `limit` is held to
    /// 1..=100 and `offset` to 0 or more. Exposed so the route can echo back
    /// the window it really applied rather than the one the caller asked for.
    pub fn clamp_page(limit: i64, offset: i64) -> (i64, i64) {
        (limit.clamp(1, 100), offset.max(0))
    }

    /// Tenant-wide listing read for admin oversight. `tenant_id` must come
    /// from the validated token.
    pub async fn list_listings_for_tenant(
        &self,
        tenant_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> AppResult<Vec<VehicleListing>> {
        let (limit, offset) = Self::clamp_page(limit, offset);
        self.repo
            .list_listings_by_tenant(tenant_id, limit, offset)
            .await
            .map_err(AppError::internal)
    }

    /// Total listings in the tenant, for the `total` beside a paged list.
    pub async fn count_listings_for_tenant(&self, tenant_id: Uuid) -> AppResult<i64> {
        self.repo.count_listings_by_tenant(tenant_id).await.map_err(AppError::internal)
    }

    /// Tenant-wide booking read for admin oversight. Same visibility rule as
    /// the carrier inbox: an online booking whose hold has not landed is not
    /// an offer yet, so it is not listed. The repository applies that rule in
    /// SQL, before `LIMIT`, so a page is never short and `offset` never skips
    /// rows the caller cannot see.
    pub async fn list_bookings_for_tenant(
        &self,
        tenant_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> AppResult<Vec<MarketplaceBooking>> {
        let (limit, offset) = Self::clamp_page(limit, offset);
        self.repo
            .list_bookings_by_tenant(tenant_id, limit, offset)
            .await
            .map_err(AppError::internal)
    }

    /// Total bookings in the tenant the admin list can show.
    pub async fn count_bookings_for_tenant(&self, tenant_id: Uuid) -> AppResult<i64> {
        self.repo.count_bookings_by_tenant(tenant_id).await.map_err(AppError::internal)
    }

    pub async fn update_listing(
        &self,
        listing_id: Uuid,
        carrier_id: Uuid,
        patch: UpdateListingPatch,
    ) -> AppResult<VehicleListing> {
        let mut listing = self
            .repo
            .find_listing_by_id(listing_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::NotFound { resource: "VehicleListing", id: listing_id.to_string() })?;

        if listing.carrier_id != carrier_id {
            return Err(AppError::NotFound { resource: "VehicleListing", id: listing_id.to_string() });
        }

        if let Some(s) = patch.status {
            listing.status = ListingStatus::from_str(&s)
                .map_err(|e| AppError::BusinessRule(e.to_string()))?;
        }
        if let Some(v) = patch.base_price_cents             { listing.base_price_cents = v; }
        if let Some(v) = patch.per_km_cents                 { listing.per_km_cents = v; }
        if patch.per_kg_cents.is_some()                     { listing.per_kg_cents = patch.per_kg_cents; }
        if let Some(v) = patch.idle_until                   { listing.idle_until = v; }
        if let Some(v) = patch.service_area_label           { listing.service_area_label = v; }
        if let Some(v) = patch.max_weight_kg                { listing.max_weight_kg = v; }
        if patch.max_volume_m3.is_some()                    { listing.max_volume_m3 = patch.max_volume_m3; }
        if let Some(v) = patch.carrier_response_window_mins { listing.carrier_response_window_mins = v; }
        listing.updated_at = Utc::now();

        self.repo.update_listing(&listing).await.map_err(AppError::internal)?;
        Ok(listing)
    }

    pub async fn delete_listing(&self, listing_id: Uuid, carrier_id: Uuid) -> AppResult<()> {
        let listing = self
            .repo
            .find_listing_by_id(listing_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::NotFound { resource: "VehicleListing", id: listing_id.to_string() })?;

        if listing.carrier_id != carrier_id {
            return Err(AppError::NotFound { resource: "VehicleListing", id: listing_id.to_string() });
        }
        self.repo.delete_listing(listing_id).await.map_err(AppError::internal)?;
        Ok(())
    }

    /// Listings a merchant can book right now. The one marketplace read that
    /// deliberately crosses carriers -- choosing between them is the product.
    pub async fn find_available_listings(
        &self,
        tenant_id:     Uuid,
        min_weight_kg: f32,
        size_class:    Option<&str>,
        limit:         i64,
    ) -> AppResult<Vec<VehicleListing>> {
        if let Some(sc) = size_class {
            // Validated rather than passed straight to SQL, so an unknown class
            // is a 400 and not an empty result that reads as "nothing available".
            SizeClass::from_str(sc).map_err(|e| AppError::BusinessRule(e.to_string()))?;
        }
        // Filtered inside the query, so hidden listings do not use up the limit.
        let only = self.gate.only(tenant_id, Service::Freight).await?;
        let listings = self.repo
            .find_available_listings(
                tenant_id, min_weight_kg.max(0.0), size_class, Utc::now(), limit.clamp(1, 100), only.as_deref(),
            )
            .await
            .map_err(AppError::internal)?;
        // Report mode hid nothing: note whose listings it would have.
        if only.is_none() {
            let partners: Vec<Uuid> = listings.iter().map(|l| l.carrier_id).collect();
            self.gate.keep(tenant_id, Service::Freight, &partners, "listings").await?;
        }
        Ok(listings)
    }

    /// Place a booking against a listing.
    ///
    /// Two shapes, and the difference is when the carrier learns about it:
    ///
    ///  - `Invoice` -- the booking is `Pending` and immediately visible to the
    ///    carrier, exactly as the carrier-side handlers have always assumed.
    ///  - `Online` -- an authorization hold is opened and a card page returned.
    ///    The carrier is shown nothing until `payment.intent.authorized` lands
    ///    (see `infrastructure::booking_payment_consumer`), because a booking
    ///    the merchant has not funded is a truck held for a job that may never
    ///    be paid for.
    pub async fn create_booking(
        &self,
        tenant_id: Uuid,
        booked_by_user_id: Uuid,
        // Whether the caller may act on any shipment in the tenant. Derived
        // from the token by the handler, never from the request body.
        shipments_tenant_wide: bool,
        booked_by_email: Option<String>,
        cmd: CreateBookingCommand,
    ) -> Result<PlacedBooking, BookingError> {
        let listing = self
            .repo
            .find_listing_by_id(cmd.listing_id)
            .await?
            .ok_or(BookingError::Unavailable(cmd.listing_id))?;

        // Cross-tenant listings read as absent rather than forbidden, so ids
        // cannot be enumerated across tenants.
        if listing.tenant_id != tenant_id || listing.status != ListingStatus::Active {
            return Err(BookingError::Unavailable(cmd.listing_id));
        }

        let now = Utc::now();
        if listing.idle_from > now || listing.idle_until <= now {
            return Err(BookingError::Unavailable(cmd.listing_id));
        }

        if cmd.cargo_weight_kg > listing.max_weight_kg {
            return Err(BookingError::TooHeavy {
                requested: cmd.cargo_weight_kg,
                max: listing.max_weight_kg,
            });
        }

        // New work only for an open partner, asked before anything is held or
        // written. A booking already made is never asked about again.
        let open = self
            .gate
            .keep(tenant_id, Service::Freight, &[listing.carrier_id], "booking")
            .await
            .map_err(anyhow::Error::from)?;
        if !open.contains(&listing.carrier_id) {
            return Err(BookingError::Unavailable(cmd.listing_id));
        }

        // Fail closed: without dispatch there is no way to reserve the shipment,
        // and an unreserved shipment can be auto-assigned to a platform driver
        // while a truck is also booked for it.
        let dispatch = self.dispatch.as_ref().ok_or(BookingError::DispatchUnavailable)?;
        // Checked before the hold so a refusal here leaves nothing to release.
        let payments = match cmd.payment_method {
            BookingPaymentMethod::Invoice => None,
            BookingPaymentMethod::Online =>
                Some(self.payments.as_ref().ok_or(BookingError::OnlineUnavailable)?),
        };

        // The hold takes a shipment out of platform dispatch, so only its
        // owner (or a tenant-wide operator) may cause one.
        let shipments = self.shipments.as_ref().ok_or(BookingError::DirectoryUnavailable)?;
        let owner = shipments.owner(cmd.shipment_id).await.map_err(|e| {
            tracing::error!(shipment_id = %cmd.shipment_id, err = %format!("{e:#}"),
                "shipment ownership lookup failed; refusing the booking");
            BookingError::DirectoryUnavailable
        })?;
        let owner = owner
            .filter(|o| {
                o.tenant_id == tenant_id
                    && (shipments_tenant_wide || o.merchant_id == booked_by_user_id)
            })
            .ok_or(BookingError::ShipmentNotFound(cmd.shipment_id))?;
        if owner.awb.trim().is_empty() {
            tracing::error!(shipment_id = %cmd.shipment_id,
                "shipment lookup returned no tracking number; refusing the booking");
            return Err(BookingError::DirectoryUnavailable);
        }

        let mut booking = MarketplaceBooking::place(
            &listing,
            booked_by_user_id,
            cmd.shipment_id,
            owner.awb,
            cmd.consumer_name,
            cmd.consumer_phone,
            cmd.pickup_label,
            cmd.dropoff_label,
            cmd.cargo_weight_kg,
            cmd.cargo_volume_m3,
            cmd.distance_km,
            cmd.pickup_at,
        );
        // INSERT-only column: set before the row exists.
        booking.booked_by_email = booked_by_email;

        match dispatch.place_hold(tenant_id, booking.shipment_id, booking.id).await {
            Ok(()) => booking.hold_placed_at = Some(Utc::now()),
            Err(DispatchCallError::Refused(code)) => {
                // Keep the attempt on record as a cancelled booking; nothing was
                // held, so there is nothing to release and no payment to void.
                match booking.cancel_by_consumer() {
                    Ok(()) => {
                        if let Err(e) = self.repo.create_booking(&booking).await {
                            tracing::error!(booking_id = %booking.id, err = %e,
                                "could not save the cancelled audit row for a refused hold");
                        } else {
                            self.publish_cancelled(&booking, CancelReason::HoldRefused).await;
                        }
                    }
                    Err(e) => tracing::error!(err = %e, "could not cancel a refused booking"),
                }
                return Err(BookingError::HoldRefused(code));
            }
            Err(DispatchCallError::Unavailable(e)) => {
                tracing::error!(err = %e, "dispatch hold unavailable; refusing the booking");
                // The hold may have committed with only the answer lost.
                // Release is a conditional no-op when nothing is held.
                if let Err(re) = dispatch.release_hold(tenant_id, booking.shipment_id, booking.id).await {
                    tracing::error!(booking_id = %booking.id, err = %re,
                        "best-effort release after an unavailable hold failed");
                }
                return Err(BookingError::DispatchUnavailable);
            }
        }

        let result: Result<PlacedBooking, BookingError> = async {
        match payments {
            None => {
                self.repo.create_booking(&booking).await?;
                self.publish_requested(&booking).await;
                Ok(PlacedBooking { booking: booking.clone(), checkout_url: None })
            }
            Some(payments) => {
                let mut booking = booking.clone().with_online_payment();

                // Persisted BEFORE the gateway call, unlike the Invoice branch.
                // `authorize` stamps our booking id as the intent's
                // reference_id, and the webhook can arrive before this function
                // returns -- a consumer looking up a row that does not exist yet
                // would drop a real authorization on the floor.
                self.repo.create_booking(&booking).await?;

                let return_url = format!(
                    "{}?booking_id={}",
                    self.payment_return_url_base.trim_end_matches('/'),
                    booking.id,
                );
                let authorized = match payments
                    .authorize(tenant_id, booking.id, booking.quoted_price_cents, &self.currency, &return_url)
                    .await
                {
                    Ok(a) => a,
                    Err(e) => {
                        // The gateway never opened a checkout, so nobody will
                        // ever answer this booking: end it and free the shipment.
                        let _ = booking.payment_failed();
                        let cancelled = booking.expire().is_ok();
                        if let Err(se) = self.repo.save_booking(&booking).await {
                            tracing::error!(booking_id = %booking.id, err = %se, "could not cancel a booking whose authorize failed");
                        }
                        self.after_payment_failed(&mut booking, cancelled).await;
                        return Err(e.into());
                    }
                };

                booking.payment_intent_id = Some(authorized.intent_id);
                booking.payment_checkout_url = Some(authorized.checkout_url.clone());
                // A second write rather than one: the id and URL only exist
                // after the call the first write had to precede.
                self.repo
                    .save_booking_payment_reference(&booking)
                    .await?;

                Ok(PlacedBooking { booking, checkout_url: Some(authorized.checkout_url) })
            }
        }
        }.await;

        // A failed INSERT / reference save leaves a hold with no carrier row
        // for the sweeper to find, so release it here, once.
        if let Err(BookingError::Other(_)) = &result {
            if let Err(e) = dispatch.release_hold(tenant_id, booking.shipment_id, booking.id).await {
                tracing::error!(booking_id = %booking.id, err = %e,
                    "booking not persisted and hold release failed — hold stranded until manual release");
            }
        }
        result
    }

    /// A merchant's own bookings, newest first.
    pub async fn list_bookings_for_merchant(
        &self,
        tenant_id: Uuid,
        user_id:   Uuid,
        limit:     i64,
        offset:    i64,
    ) -> AppResult<Vec<MarketplaceBooking>> {
        self.repo
            .list_bookings_by_booker(tenant_id, user_id, limit.clamp(1, 100), offset.max(0))
            .await
            .map_err(AppError::internal)
    }

    /// Releases holds on pending bookings whose carrier never answered.
    ///
    /// Returns how many were expired. One bad row is logged and skipped rather
    /// than aborting the batch -- a sweep that stops at the first failure leaves
    /// every later merchant's money ring-fenced.
    pub async fn sweep_expired_bookings(&self) -> anyhow::Result<usize> {
        const BATCH: i64 = 200;
        let now = Utc::now();
        let mut expired = 0;

        for booking in self.repo.list_pending_bookings(BATCH).await? {
            if !booking.response_window_expired(now) {
                continue;
            }
            match self.expire_booking(booking).await {
                Ok(true) => expired += 1,
                Ok(false) => {}
                Err(e) => tracing::error!(err = %e, "booking expiry failed; will retry next tick"),
            }
        }
        Ok(expired)
    }

    /// Void first, then cancel. A failed void leaves the merchant's funds
    /// ring-fenced, which is the money-safety-critical direction, so the
    /// booking stays `Pending` and the next tick tries again rather than
    /// advancing past a hold that was never released.
    async fn expire_booking(&self, booking: MarketplaceBooking) -> anyhow::Result<bool> {
        match self.void_hold_and_cancel(booking, CancelReason::Expired).await {
            Ok(_) => Ok(true),
            // The carrier (or the merchant) answered first; nothing to expire.
            Err(e) if e.downcast_ref::<BookingTransitionConflict>().is_some() => {
                tracing::info!(err = %e, "booking expiry lost the race; leaving it to the winner");
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// The one money path for ending a pending booking, shared by the expiry
    /// sweep and the merchant's own cancel. Void first, then cancel: a failed
    /// void leaves the booking `Pending` and saves nothing. A booking whose
    /// payment is not `Authorized` holds nothing, so the void is skipped.
    ///
    /// Provider semantics (services/payments/src/application/services/
    /// payment_intent_service.rs): `void_intent` bails unless the intent is
    /// `Authorized` (:586), and `capture_intent` likewise (:488), each behind
    /// an atomic `claim_for_*` (:592, :505) -- so void-after-capture and
    /// capture-after-void both return Err, which `CarrierPaymentsClient`
    /// surfaces as Err (non-2xx). The provider therefore serialises the
    /// money; the compare-and-set below serialises our own status write, so a
    /// lost race can never leave the row Cancelled with funds captured.
    ///
    /// A payment still `Pending` (checkout open) is cancelled without a void;
    /// the compare-and-set pins that payment state, and a hold that lands
    /// afterwards is voided by `booking_payment_consumer::handle_authorized`.
    async fn void_hold_and_cancel(
        &self,
        mut booking: MarketplaceBooking,
        reason: CancelReason,
    ) -> anyhow::Result<MarketplaceBooking> {
        let expected_status  = booking.status.clone();
        let expected_payment = booking.payment_status;
        if booking.payment_status == BookingPaymentStatus::Authorized {
            let Some(intent_id) = booking.payment_intent_id else {
                anyhow::bail!("booking {} is authorized with no intent id", booking.id);
            };
            let payments = self
                .payments
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("booking {} holds funds but payments is not configured", booking.id))?;
            payments.void(intent_id).await?;
            booking.payment_voided().map_err(|e| anyhow::anyhow!("{e}"))?;
        }

        match reason {
            CancelReason::Expired => booking.expire()?,
            CancelReason::MerchantCancelled => booking.cancel_by_consumer()?,
            CancelReason::PaymentFailed | CancelReason::HoldRefused | CancelReason::Operator =>
                anyhow::bail!("{} is not a void-and-cancel reason", reason.as_str()),
        }
        if !self.repo.transition_booking(&booking, &expected_status, expected_payment).await? {
            return Err(BookingTransitionConflict(booking.id).into());
        }
        match reason {
            CancelReason::Expired => tracing::warn!(booking_id = %booking.id, carrier_id = %booking.carrier_id,
                "carrier did not answer inside the response window — booking cancelled"),
            CancelReason::MerchantCancelled => tracing::info!(booking_id = %booking.id, carrier_id = %booking.carrier_id,
                "merchant cancelled a booking the carrier had not accepted"),
            CancelReason::PaymentFailed | CancelReason::HoldRefused | CancelReason::Operator => {}
        }
        self.publish_cancelled(&booking, reason).await;
        self.release_hold_for(&mut booking).await;
        Ok(booking)
    }

    /// A merchant withdraws a booking the carrier has not accepted. A booking
    /// that is not the caller's is indistinguishable from a missing one.
    pub async fn cancel_booking_by_merchant(
        &self,
        booking_id: Uuid,
        tenant_id:  Uuid,
        user_id:    Uuid,
    ) -> AppResult<MarketplaceBooking> {
        let not_found = || AppError::NotFound { resource: "MarketplaceBooking", id: booking_id.to_string() };
        let booking = self
            .repo
            .find_booking_by_id(booking_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(not_found)?;

        if booking.tenant_id != tenant_id || booking.booked_by_user_id != Some(user_id) {
            return Err(not_found());
        }
        if booking.status != BookingStatus::Pending {
            return Err(AppError::BusinessRule(
                "Only a booking the carrier has not accepted yet can be cancelled.".into(),
            ));
        }

        match self.void_hold_and_cancel(booking, CancelReason::MerchantCancelled).await
        {
            Ok(b) => Ok(b),
            Err(e) if e.downcast_ref::<BookingTransitionConflict>().is_some() => {
                Err(AppError::BusinessRule(CONFLICT_MESSAGE.into()))
            }
            Err(e) => {
                // The provider void can fail because the carrier's capture won
                // the claim: that is a lost race (409), not a server fault.
                // Re-read; if the booking moved on, report the conflict.
                let moved_on = matches!(
                    self.repo.find_booking_by_id(booking_id).await,
                    Ok(Some(b)) if b.tenant_id == tenant_id && b.status != BookingStatus::Pending
                );
                if moved_on {
                    Err(AppError::BusinessRule(CONFLICT_MESSAGE.into()))
                } else {
                    Err(AppError::internal(e))
                }
            }
        }
    }

    /// The merchant who placed a booking reports that it was not delivered
    /// properly: while it is in transit, or within the dispute window after
    /// delivery. Once ever. A booking that is not the caller's answers 404 like
    /// a missing one.
    pub async fn dispute_booking(
        &self,
        booking_id: Uuid,
        tenant_id:  Uuid,
        user_id:    Uuid,
        input:      DisputeBookingInput,
    ) -> AppResult<MarketplaceBooking> {
        let reason = required_text("reason", input.reason, 1000)?;
        let not_found = || AppError::NotFound { resource: "MarketplaceBooking", id: booking_id.to_string() };
        let mut booking = self
            .repo
            .find_booking_by_id(booking_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(not_found)?;
        if booking.tenant_id != tenant_id || booking.booked_by_user_id != Some(user_id) {
            return Err(not_found());
        }

        let expected = booking.status.clone();
        booking
            .dispute(user_id, reason.clone(), Utc::now(), self.dispute_window_hours)
            .map_err(|e| AppError::Conflict(e.to_string()))?;
        // Status and dispute columns only: never a whole-row write.
        if !self.repo.transition_dispute(&booking, &expected).await.map_err(AppError::internal)? {
            return Err(AppError::Conflict(CONFLICT_MESSAGE.into()));
        }

        let payload = logisticos_events::payloads::MarketplaceBookingDisputed {
            booking:     booking_ref(&booking, self.carrier_email(booking.carrier_id).await),
            reason,
            disputed_at: booking.disputed_at.unwrap_or_else(Utc::now).to_rfc3339(),
        };
        self.emit(topics::MARKETPLACE_BOOKING_DISPUTED, "marketplace.booking.disputed", booking.tenant_id, payload).await;
        Ok(booking)
    }

    /// An operator settles a disputed booking as delivered or cancelled. No
    /// payment is moved here: a cancelled outcome carries `refund_due` on the
    /// event for operations to act on, and frees the shipment (hold release).
    /// A booking in another tenant answers 404 like a missing one.
    pub async fn resolve_dispute(
        &self,
        booking_id:    Uuid,
        tenant_id:     Uuid,
        admin_user_id: Uuid,
        input:         ResolveDisputeInput,
    ) -> AppResult<MarketplaceBooking> {
        let notes = required_text("resolution_notes", input.resolution_notes, 2000)?;
        let not_found = || AppError::NotFound { resource: "MarketplaceBooking", id: booking_id.to_string() };
        let mut booking = self
            .repo
            .find_booking_by_id(booking_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(not_found)?;
        if booking.tenant_id != tenant_id {
            return Err(not_found());
        }

        let expected = booking.status.clone();
        booking
            .resolve_dispute(admin_user_id, input.outcome, notes.clone(), Utc::now())
            .map_err(|e| AppError::Conflict(e.to_string()))?;
        if !self.repo.transition_dispute(&booking, &expected).await.map_err(AppError::internal)? {
            return Err(AppError::Conflict(CONFLICT_MESSAGE.into()));
        }

        let refund_due = input.outcome == DisputeOutcome::Cancelled;
        let payload = logisticos_events::payloads::MarketplaceBookingDisputeResolved {
            booking:          booking_ref(&booking, self.carrier_email(booking.carrier_id).await),
            outcome:          input.outcome.as_str().to_string(),
            refund_due,
            resolution_notes: notes,
            resolved_at:      booking.dispute_resolved_at.unwrap_or_else(Utc::now).to_rfc3339(),
        };
        self.emit(topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED, "marketplace.booking.dispute_resolved", booking.tenant_id, payload).await;

        match input.outcome {
            DisputeOutcome::Delivered => self.publish_delivered(&booking, CompletionSource::Portal, true).await,
            // A disputed booking was picked up, and an outside-driver job's
            // dispatch row is still `held`: releasing it would send a platform
            // driver to an empty origin. The shipment stays held for ops.
            DisputeOutcome::Cancelled => tracing::info!(booking_id = %booking.id, shipment_id = %booking.shipment_id,
                "dispute resolved as cancelled; the shipment stays held in dispatch for operations"),
        }
        Ok(booking)
    }

    /// An operator cancels an accepted booking before pickup. Captured money is
    /// flagged `refund_due` and nothing is moved; the shipment is freed. A
    /// booking in another tenant answers 404 like a missing one.
    pub async fn admin_cancel_booking(
        &self,
        booking_id:    Uuid,
        tenant_id:     Uuid,
        admin_user_id: Uuid,
        input:         AdminCancelBookingInput,
    ) -> AppResult<AdminCancellation> {
        let reason = required_text("reason", input.reason, 1000)?;
        let not_found = || AppError::NotFound { resource: "MarketplaceBooking", id: booking_id.to_string() };
        let mut booking = self
            .repo
            .find_booking_by_id(booking_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(not_found)?;
        if booking.tenant_id != tenant_id {
            return Err(not_found());
        }
        booking.check_admin_cancel().map_err(|e| AppError::Conflict(e.to_string()))?;

        // Never cancel blind: dispatch must say the shipment can be ended.
        let dispatch = self.dispatch.as_ref().ok_or_else(|| {
            AppError::ServiceUnavailable("dispatch is not configured; cannot cancel the booking".into())
        })?;
        match dispatch.can_end_booking(booking.tenant_id, booking.shipment_id, booking.id).await {
            Ok(()) => {}
            Err(DispatchCallError::Refused(code)) => return Err(AppError::Conflict(match code.as_str() {
                "DRIVER_ACTIVE" => "A driver is still on this job: cancel the driver's job first, then cancel the booking".into(),
                "ALREADY_COLLECTED" => "The cargo has already been collected, so this booking cannot be cancelled".into(),
                _ => code,
            })),
            Err(DispatchCallError::Unavailable(e)) => {
                tracing::error!(booking_id = %booking.id, err = %e, "admin cancel: dispatch unavailable");
                return Err(AppError::ServiceUnavailable(
                    "dispatch is unavailable, so nothing was changed; try again shortly".into(),
                ));
            }
        }

        // What the row holds now; a void below changes only the copy in hand.
        let expected_payment = booking.payment_status;
        if booking.payment_status == BookingPaymentStatus::Authorized {
            let unclear = || AppError::Conflict(
                "The payment hold could not be released, so nothing was changed; check the payment before retrying".into(),
            );
            let (Some(intent_id), Some(payments)) = (booking.payment_intent_id, self.payments.as_ref()) else {
                tracing::error!(booking_id = %booking.id, "admin cancel: authorized hold that cannot be voided here");
                return Err(unclear());
            };
            payments.void(intent_id).await.map_err(|e| {
                tracing::error!(booking_id = %booking.id, err = %e, "admin cancel: void failed");
                unclear()
            })?;
            booking.payment_voided().map_err(|e| AppError::internal(anyhow::anyhow!("{e}")))?;
        }

        booking
            .admin_cancel(admin_user_id, reason, Utc::now())
            .map_err(|e| AppError::Conflict(e.to_string()))?;
        if !self.repo.transition_admin_cancel(&booking, expected_payment).await.map_err(AppError::internal)? {
            return Err(AppError::Conflict(
                "This booking was just updated, or a driver is still being assigned to it. Wait a moment, refresh and try again.".into(),
            ));
        }
        tracing::info!(booking_id = %booking.id, admin_user_id = %admin_user_id, refund_due = booking.refund_due,
            "operator cancelled an accepted booking");
        self.publish_cancelled(&booking, CancelReason::Operator).await;

        let shipment_released = match dispatch
            .release_ended_booking(booking.tenant_id, booking.shipment_id, booking.id)
            .await
        {
            Ok(()) => {
                let at = Utc::now();
                match self.repo.mark_hold_released(booking.tenant_id, booking.id, at).await {
                    Ok(_) => booking.hold_released_at = Some(at),
                    Err(e) => tracing::error!(booking_id = %booking.id, err = %e, "shipment released but not recorded"),
                }
                true
            }
            Err(e) => {
                tracing::error!(booking_id = %booking.id, err = %e,
                    "cancelled booking's shipment not released; release it from the admin portal");
                false
            }
        };
        Ok(AdminCancellation { booking, shipment_released })
    }

    /// An operator frees the dispatch hold of a booking that ended without its
    /// shipment being delivered (cancelled -- e.g. a dispute resolved as
    /// cancelled -- or rejected), returning the shipment to normal dispatch.
    /// Only while the hold is still outstanding; anything else is a 409. A
    /// booking in another tenant answers 404 like a missing one. Writes only
    /// `hold_released_at`, after the dispatch call succeeds.
    pub async fn release_hold_admin(&self, booking_id: Uuid, tenant_id: Uuid) -> AppResult<MarketplaceBooking> {
        let not_found = || AppError::NotFound { resource: "MarketplaceBooking", id: booking_id.to_string() };
        let mut booking = self
            .repo
            .find_booking_by_id(booking_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(not_found)?;
        if booking.tenant_id != tenant_id {
            return Err(not_found());
        }
        let releasable = matches!(booking.status, BookingStatus::Cancelled | BookingStatus::Rejected)
            && booking.hold_placed_at.is_some()
            && booking.hold_released_at.is_none();
        if !releasable {
            return Err(AppError::Conflict(
                "Only a cancelled or rejected booking whose shipment is still held can be released".into(),
            ));
        }
        let dispatch = self.dispatch.as_ref().ok_or_else(|| {
            AppError::ServiceUnavailable("dispatch is not configured; cannot release the hold".into())
        })?;
        match dispatch.release_ended_booking(booking.tenant_id, booking.shipment_id, booking.id).await {
            Ok(()) => {}
            Err(DispatchCallError::Refused(code)) => return Err(AppError::Conflict(code)),
            Err(DispatchCallError::Unavailable(e)) => {
                tracing::error!(booking_id = %booking.id, err = %e, "admin hold release: dispatch unavailable");
                return Err(AppError::ServiceUnavailable("dispatch is unavailable; try again shortly".into()));
            }
        }
        let at = Utc::now();
        self.repo
            .mark_hold_released(booking.tenant_id, booking.id, at)
            .await
            .map_err(AppError::internal)?;
        booking.hold_released_at = Some(at);
        Ok(booking)
    }

    pub(crate) async fn publish_requested(&self, booking: &MarketplaceBooking) {
        let payload = logisticos_events::payloads::MarketplaceBookingRequested {
            booking:            booking_ref(booking, self.carrier_email(booking.carrier_id).await),
            quoted_price_cents: booking.quoted_price_cents,
            pickup_at:          booking.pickup_at.to_rfc3339(),
            requested_at:       Utc::now().to_rfc3339(),
        };
        self.emit(topics::MARKETPLACE_BOOKING_REQUESTED, "marketplace.booking.requested", booking.tenant_id, payload).await;
    }

    pub async fn list_bookings(
        &self,
        carrier_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> AppResult<Vec<MarketplaceBooking>> {
        let bookings = self
            .repo
            .list_bookings_by_carrier(carrier_id, limit.clamp(1, 100), offset.max(0))
            .await
            .map_err(AppError::internal)?;
        // An online booking whose hold has not landed is not an offer yet.
        // Showing it would have a carrier hold a truck for a job the merchant
        // has not funded and may never fund.
        Ok(bookings.into_iter().filter(MarketplaceBooking::is_offered_to_carrier).collect())
    }

    pub async fn accept_booking(
        &self,
        booking_id: Uuid,
        carrier_id: Uuid,
        input: AcceptBookingInput,
    ) -> AppResult<AcceptedBooking> {
        let mut booking = self.load_owned_booking(booking_id, carrier_id).await?;

        // A carrier must not be able to see, let alone accept, an online
        // booking whose hold never landed -- `list_bookings` filters those out,
        // and this is the same rule enforced where it decides something.
        if !booking.is_offered_to_carrier() {
            return Err(AppError::NotFound {
                resource: "MarketplaceBooking", id: booking_id.to_string(),
            });
        }

        let expected_status  = booking.status.clone();
        let expected_payment = booking.payment_status;
        booking.accept(input.driver_id).map_err(|e| AppError::BusinessRule(e.to_string()))?;

        // Validate BEFORE taking the merchant's money: a driver dispatch will
        // refuse must not cost a capture. If dispatch cannot answer we refuse
        // rather than accept blind.
        if let Some(driver_id) = input.driver_id {
            self.validate_driver_for(&booking, driver_id).await?;
        }

        // Capture BEFORE persisting the acceptance, mirroring the
        // credit-before-advance rule OmniDeliv's courier consumer uses: if the
        // capture fails the acceptance is not recorded either, so the carrier
        // sees the booking still pending and can accept again, rather than
        // being committed to a job whose money was never taken.
        if booking.payment_status == BookingPaymentStatus::Authorized {
            let intent_id = booking.payment_intent_id.ok_or_else(|| {
                AppError::internal(anyhow::anyhow!("booking {booking_id} is authorized with no intent id"))
            })?;
            let payments = self.payments.as_ref().ok_or_else(|| {
                AppError::internal(anyhow::anyhow!("booking {booking_id} holds funds but payments is not configured"))
            })?;
            payments.capture(intent_id).await.map_err(AppError::internal)?;
            booking.payment_captured().map_err(|e| AppError::internal(anyhow::anyhow!("{e}")))?;
        }

        if !self
            .repo
            .transition_booking(&booking, &expected_status, expected_payment)
            .await
            .map_err(AppError::internal)?
        {
            return Err(AppError::BusinessRule(CONFLICT_MESSAGE.into()));
        }

        let dispatch_pending = self.dispatch_booking(&mut booking).await;

        let payload = logisticos_events::payloads::MarketplaceBookingAccepted {
            booking:     booking_ref(&booking, self.carrier_email(booking.carrier_id).await),
            driver_id:   booking.driver_id,
            accepted_at: Utc::now().to_rfc3339(),
        };
        self.emit(topics::MARKETPLACE_BOOKING_ACCEPTED, "marketplace.booking.accepted", booking.tenant_id, payload).await;

        Ok(AcceptedBooking { booking, dispatch_pending })
    }

    /// Switch an accepted, not-yet-dispatched booking to another of the
    /// carrier's drivers, or to `None` (the carrier completes it by hand).
    pub async fn change_driver(
        &self,
        booking_id: Uuid,
        carrier_id: Uuid,
        driver_id: Option<Uuid>,
    ) -> AppResult<AcceptedBooking> {
        let mut booking = self.load_owned_booking(booking_id, carrier_id).await?;
        booking.change_driver(driver_id).map_err(|e| AppError::BusinessRule(e.to_string()))?;

        if let Some(driver_id) = driver_id {
            self.validate_driver_for(&booking, driver_id).await?;
        }

        // Narrow CAS: only an accepted booking dispatch has not taken yet.
        if !self
            .repo
            .set_booking_driver(booking.tenant_id, booking.id, driver_id)
            .await
            .map_err(AppError::internal)?
        {
            return Err(AppError::Conflict(CONFLICT_MESSAGE.into()));
        }

        let dispatch_pending = self.dispatch_booking(&mut booking).await;
        Ok(AcceptedBooking { booking, dispatch_pending })
    }

    /// Asks dispatch whether `driver_id` can take this booking's held shipment.
    /// A refusal is a 422 carrying dispatch's code; dispatch being unreachable
    /// (or unconfigured) is a 503 -- never "accept blind".
    async fn validate_driver_for(&self, booking: &MarketplaceBooking, driver_id: Uuid) -> AppResult<()> {
        let dispatch = self.dispatch.as_ref().ok_or_else(|| {
            AppError::ServiceUnavailable("dispatch is not configured; cannot assign a driver".into())
        })?;
        match dispatch
            .validate_driver(booking.tenant_id, booking.shipment_id, booking.id, booking.carrier_id, driver_id)
            .await
        {
            Ok(()) => Ok(()),
            Err(DispatchCallError::Refused(code)) => Err(AppError::Validation(code)),
            Err(DispatchCallError::Unavailable(e)) => {
                tracing::error!(booking_id = %booking.id, err = %e, "dispatch validate unavailable");
                Err(AppError::ServiceUnavailable("dispatch is unavailable; try again shortly".into()))
            }
        }
    }

    /// Hands the booking to dispatch under its current driver and records the
    /// answer, in `booking` and in the database. Returns `dispatch_pending`:
    /// true when dispatch could not be reached and the sweeper will retry.
    /// Never fails -- the booking is already accepted and money already taken.
    async fn dispatch_booking(&self, booking: &mut MarketplaceBooking) -> bool {
        let (Some(driver_id), Some(dispatch)) = (booking.driver_id, self.dispatch.as_ref()) else {
            return false;
        };
        match self.repo.claim_dispatch_attempt(booking.tenant_id, booking.id, driver_id).await {
            Ok(true) => {}
            // Cancelled, re-assigned or already dispatched meanwhile.
            Ok(false) => return false,
            Err(e) => {
                tracing::error!(booking_id = %booking.id, err = %e, "could not claim the dispatch attempt; the sweeper will retry");
                return true;
            }
        }
        let result = dispatch
            .assign_driver(booking.tenant_id, booking.shipment_id, booking.id, booking.carrier_id, driver_id)
            .await;
        match result {
            Ok(assigned) => {
                if assigned.driver_id != driver_id {
                    tracing::warn!(booking_id = %booking.id, asked = %driver_id, actual = %assigned.driver_id,
                        "dispatch had already assigned this booking to a different driver; recording that one");
                }
                let at = Utc::now();
                self.record_outcome(booking, driver_id, assigned.driver_id, Some(assigned.assignment_id), Some(at), None).await;
                false
            }
            Err(DispatchCallError::Refused(code)) => {
                tracing::warn!(booking_id = %booking.id, %code, "dispatch refused the assignment");
                self.record_outcome(booking, driver_id, driver_id, None, None, Some(code)).await;
                false
            }
            Err(DispatchCallError::Unavailable(e)) => {
                tracing::warn!(booking_id = %booking.id, err = %e, "dispatch assign unavailable; the sweeper will retry");
                true
            }
        }
    }

    /// Persists a dispatch outcome with the narrow write and mirrors it onto
    /// `booking` when it applied. A lost write (the driver changed or the
    /// booking was dispatched meanwhile) leaves `booking` untouched.
    async fn record_outcome(
        &self,
        booking: &mut MarketplaceBooking,
        expected_driver: Uuid,
        actual_driver: Uuid,
        assignment_id: Option<Uuid>,
        dispatched_at: Option<DateTime<Utc>>,
        dispatch_error: Option<String>,
    ) {
        match self
            .repo
            .record_dispatch_outcome(
                booking.tenant_id, booking.id, expected_driver, actual_driver,
                assignment_id, dispatched_at, dispatch_error.clone(),
            )
            .await
        {
            Ok(true) => {
                booking.driver_id = Some(actual_driver);
                if assignment_id.is_some() { booking.dispatch_assignment_id = assignment_id; }
                if dispatched_at.is_some() { booking.dispatched_at = dispatched_at; }
                booking.dispatch_error = dispatch_error;
            }
            Ok(false) => tracing::warn!(booking_id = %booking.id,
                "dispatch outcome not recorded: the booking changed driver or was already dispatched"),
            Err(e) => tracing::error!(booking_id = %booking.id, err = %e,
                "dispatch outcome not recorded; the sweeper will converge it"),
        }
    }

    /// Retries the dispatch of accepted bookings whose assign never landed.
    /// Unreachable dispatch keeps retrying (flagged `DISPATCH_UNAVAILABLE` once
    /// the booking has waited 30 minutes -- measured from `updated_at`, which
    /// the accept stamped and no failed retry touches); a refusal stores its
    /// code and stops. Returns how many bookings were dispatched this tick.
    pub async fn sweep_pending_dispatch(&self) -> anyhow::Result<usize> {
        let Some(dispatch) = self.dispatch.as_ref() else { return Ok(0) };
        let mut dispatched = 0;
        for mut booking in self.repo.list_bookings_awaiting_dispatch(DISPATCH_SWEEP_BATCH).await? {
            let Some(driver_id) = booking.driver_id else { continue };
            match self.repo.claim_dispatch_attempt(booking.tenant_id, booking.id, driver_id).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    tracing::error!(booking_id = %booking.id, err = %e, "could not claim the dispatch attempt");
                    continue;
                }
            }
            let result = dispatch
                .assign_driver(booking.tenant_id, booking.shipment_id, booking.id, booking.carrier_id, driver_id)
                .await;
            match result {
                Ok(assigned) => {
                    if assigned.driver_id != driver_id {
                        tracing::warn!(booking_id = %booking.id, asked = %driver_id, actual = %assigned.driver_id,
                            "dispatch had already assigned this booking to a different driver; recording that one");
                    }
                    self.record_outcome(
                        &mut booking, driver_id, assigned.driver_id,
                        Some(assigned.assignment_id), Some(Utc::now()), None,
                    ).await;
                    if booking.dispatched_at.is_some() { dispatched += 1; }
                }
                Err(DispatchCallError::Refused(code)) => {
                    tracing::warn!(booking_id = %booking.id, %code, "dispatch refused the assignment");
                    self.record_outcome(&mut booking, driver_id, driver_id, None, None, Some(code)).await;
                }
                Err(DispatchCallError::Unavailable(e)) => {
                    tracing::warn!(booking_id = %booking.id, err = %e, "dispatch assign still unavailable");
                    let waited = Utc::now() - booking.updated_at;
                    if booking.dispatch_error.is_none()
                        && waited >= chrono::Duration::minutes(DISPATCH_UNAVAILABLE_AFTER_MINS)
                    {
                        self.record_outcome(
                            &mut booking, driver_id, driver_id, None, None, Some("DISPATCH_UNAVAILABLE".into()),
                        ).await;
                    }
                }
            }
        }
        Ok(dispatched)
    }

    pub async fn reject_booking(
        &self,
        booking_id: Uuid,
        carrier_id: Uuid,
    ) -> AppResult<MarketplaceBooking> {
        let mut booking = self.load_owned_booking(booking_id, carrier_id).await?;

        if !booking.is_offered_to_carrier() {
            return Err(AppError::NotFound {
                resource: "MarketplaceBooking", id: booking_id.to_string(),
            });
        }

        let expected_status  = booking.status.clone();
        let expected_payment = booking.payment_status;
        booking.reject().map_err(|e| AppError::BusinessRule(e.to_string()))?;

        // Release the hold before recording the rejection, for the same reason
        // accept captures first: a failed void must leave the booking pending
        // and retryable rather than rejected with the merchant's funds still
        // ring-fenced and nothing left that would ever release them.
        if booking.payment_status == BookingPaymentStatus::Authorized {
            let intent_id = booking.payment_intent_id.ok_or_else(|| {
                AppError::internal(anyhow::anyhow!("booking {booking_id} is authorized with no intent id"))
            })?;
            let payments = self.payments.as_ref().ok_or_else(|| {
                AppError::internal(anyhow::anyhow!("booking {booking_id} holds funds but payments is not configured"))
            })?;
            payments.void(intent_id).await.map_err(AppError::internal)?;
            booking.payment_voided().map_err(|e| AppError::internal(anyhow::anyhow!("{e}")))?;
        }

        if !self
            .repo
            .transition_booking(&booking, &expected_status, expected_payment)
            .await
            .map_err(AppError::internal)?
        {
            return Err(AppError::BusinessRule(CONFLICT_MESSAGE.into()));
        }

        let payload = logisticos_events::payloads::MarketplaceBookingRejected {
            booking:     booking_ref(&booking, self.carrier_email(booking.carrier_id).await),
            rejected_at: Utc::now().to_rfc3339(),
        };
        self.emit(topics::MARKETPLACE_BOOKING_REJECTED, "marketplace.booking.rejected", booking.tenant_id, payload).await;
        self.release_hold_for(&mut booking).await;

        Ok(booking)
    }

    pub async fn record_pickup(
        &self,
        booking_id: Uuid,
        carrier_id: Uuid,
        input: RecordPickupInput,
    ) -> AppResult<MarketplaceBooking> {
        let mut booking = self.load_owned_booking(booking_id, carrier_id).await?;
        if booking.is_refused_for_portal() {
            return Err(AppError::Conflict("DRIVER_ASSIGNED".into()));
        }
        let expected = booking.status.clone();
        booking
            .record_pickup(CompletionSource::Portal, input.picked_up_by.clone(), input.pickup_notes.clone(), Utc::now(), None)
            .map_err(|e| AppError::BusinessRule(e.to_string()))?;
        // Lifecycle columns only: never a whole-row write.
        if !self.repo.transition_lifecycle(&booking, &expected).await.map_err(AppError::internal)? {
            return Err(AppError::Conflict(CONFLICT_MESSAGE.into()));
        }
        self.publish_pickup(&booking, CompletionSource::Portal).await;
        Ok(booking)
    }

    /// The carrier reports delivery of an outside-driver job from the portal.
    pub async fn deliver_by_portal(
        &self,
        booking_id: Uuid,
        carrier_id: Uuid,
        input: DeliverBookingInput,
    ) -> AppResult<MarketplaceBooking> {
        let received_by = bounded_text("received_by", input.received_by, 200)?;
        let notes       = bounded_text("notes", input.notes, 1000)?;
        let mut booking = self.load_owned_booking(booking_id, carrier_id).await?;
        if booking.is_refused_for_portal() {
            return Err(AppError::Conflict("DRIVER_ASSIGNED".into()));
        }
        let expected = booking.status.clone();
        booking
            .mark_delivered(CompletionSource::Portal, Utc::now(), None, received_by, notes)
            .map_err(|e| AppError::BusinessRule(e.to_string()))?;
        if !self.repo.transition_lifecycle(&booking, &expected).await.map_err(AppError::internal)? {
            return Err(AppError::Conflict(CONFLICT_MESSAGE.into()));
        }
        self.publish_delivered(&booking, CompletionSource::Portal, false).await;
        Ok(booking)
    }

    async fn publish_pickup(&self, booking: &MarketplaceBooking, source: CompletionSource) {
        let at = booking.picked_up_at.unwrap_or_else(Utc::now);
        let payload = logisticos_events::payloads::MarketplacePickupRecorded {
            booking:      booking_ref(booking, self.carrier_email(booking.carrier_id).await),
            source:       source.as_str().to_string(),
            picked_up_by: booking.picked_up_by.clone(),
            pickup_notes: booking.pickup_notes.clone(),
            picked_up_at: at.to_rfc3339(),
        };
        self.emit(topics::MARKETPLACE_PICKUP_RECORDED, "marketplace.pickup.recorded", booking.tenant_id, payload).await;
    }

    async fn publish_delivered(&self, booking: &MarketplaceBooking, source: CompletionSource, via_dispute_resolution: bool) {
        let at = booking.delivered_at.unwrap_or_else(Utc::now);
        let payload = logisticos_events::payloads::MarketplaceBookingDelivered {
            booking:      booking_ref(booking, self.carrier_email(booking.carrier_id).await),
            source:       source.as_str().to_string(),
            delivered_at: at.to_rfc3339(),
            pod_id:       booking.pod_id,
            via_dispute_resolution,
        };
        self.emit(topics::MARKETPLACE_BOOKING_DELIVERED, "marketplace.booking.delivered", booking.tenant_id, payload).await;
    }

    /// Applies a driver-ops pickup/delivery completion to the marketplace
    /// booking that owns the shipment, if any.
    ///
    /// Safe to run again: a redelivered event changes nothing. `Err` means the
    /// write did not land (database error, or a concurrent writer won the
    /// compare-and-set) and the caller should retry; a state that cannot take
    /// the event is `Evidence` / `Noop`, never `Err`.
    pub async fn apply_driver_event(
        &self,
        kind: DriverEventKind,
        ev: &logisticos_events::payloads::TaskCompleted,
    ) -> anyhow::Result<DriverEventOutcome> {
        let Some(mut booking) = self.repo.find_booking_for_driver_event(ev.shipment_id).await? else {
            return Ok(DriverEventOutcome::NotMarketplace);
        };
        if booking.tenant_id != ev.tenant_id {
            tracing::warn!(shipment_id = %ev.shipment_id, booking_id = %booking.id,
                "driver event tenant does not match the booking's tenant; ignored");
            return Ok(DriverEventOutcome::NotMarketplace);
        }

        // The booking's own driver only. After a dispute resolves as cancelled
        // and the hold is released, the shipment can go to a platform driver
        // whose proof must not land on this booking. Both ids are the driver's
        // user id: dispatch's assignment driver -> TaskAssigned.driver_id ->
        // driver-ops task.driver_id -> TaskCompleted.driver_id.
        if booking.driver_id != Some(ev.driver_id) {
            tracing::warn!(shipment_id = %ev.shipment_id, booking_id = %booking.id, event_driver_id = %ev.driver_id,
                "driver event is from a driver other than the booking's; ignored");
            return Ok(DriverEventOutcome::NotMarketplace);
        }

        let expected = booking.status.clone();
        let applied = match (kind, &expected) {
            (DriverEventKind::Pickup, BookingStatus::Accepted) => {
                booking
                    .record_pickup(CompletionSource::DriverApp, None, None, ev.completed_at, ev.pop_id)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                true
            }
            (DriverEventKind::Delivery, BookingStatus::Accepted | BookingStatus::InTransit) => {
                booking
                    .mark_delivered(CompletionSource::DriverApp, ev.completed_at, ev.pod_id, None, None)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                true
            }
            _ => false,
        };

        if applied {
            if !self.repo.transition_lifecycle(&booking, &expected).await? {
                anyhow::bail!("booking {} changed while its driver event was applied; retry", booking.id);
            }
            match kind {
                DriverEventKind::Pickup   => self.publish_pickup(&booking, CompletionSource::DriverApp).await,
                DriverEventKind::Delivery => self.publish_delivered(&booking, CompletionSource::DriverApp, false).await,
            }
            return Ok(DriverEventOutcome::Applied);
        }

        // The booking has moved on (in transit, delivered, disputed, cancelled):
        // keep the proof, never the status. Pickup evidence is the POP only --
        // it says nothing about when the cargo was delivered.
        if kind == DriverEventKind::Delivery && booking.status == BookingStatus::Cancelled {
            tracing::warn!(booking_id = %booking.id, shipment_id = %ev.shipment_id,
                "delivery proof arrived for a cancelled booking; kept as evidence only");
        }
        let (pop, pod, at) = match kind {
            DriverEventKind::Pickup   => (ev.pop_id, None, None),
            DriverEventKind::Delivery => (None, ev.pod_id, Some(ev.completed_at)),
        };
        if !booking.record_late_evidence(pop, pod, at) {
            return Ok(DriverEventOutcome::Noop);
        }
        if !self.repo.fill_late_evidence(booking.tenant_id, booking.id, pop, pod, at).await? {
            tracing::warn!(booking_id = %booking.id, "booking vanished while filling late evidence");
            return Ok(DriverEventOutcome::Noop);
        }
        Ok(DriverEventOutcome::Evidence)
    }

    /// Mask consumer PII for bookings that haven't been accepted yet.
    /// Pre-accept: consumer name shown as initials only; phone not revealed.
    pub fn apply_pii_mask(mut booking: MarketplaceBooking) -> MarketplaceBooking {
        if booking.status == BookingStatus::Pending || booking.status == BookingStatus::Rejected {
            // Reduce to first-initial + last-name initial e.g. "María Reyes" → "M. R."
            booking.consumer_name = initials(&booking.consumer_name);
            booking.consumer_phone = None;
        }
        booking
    }

    async fn load_owned_booking(
        &self,
        booking_id: Uuid,
        carrier_id: Uuid,
    ) -> AppResult<MarketplaceBooking> {
        let booking = self
            .repo
            .find_booking_by_id(booking_id)
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::NotFound { resource: "MarketplaceBooking", id: booking_id.to_string() })?;

        if booking.carrier_id != carrier_id {
            return Err(AppError::NotFound { resource: "MarketplaceBooking", id: booking_id.to_string() });
        }
        Ok(booking)
    }
}

fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|w| w.chars().next())
        .map(|c| format!("{c}."))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod booking_tests {
    use super::*;
    use chrono::Duration;
    use crate::domain::entities::{quote_price_cents, SizeClass};
    use std::sync::Mutex;

    // ── Fixtures ──────────────────────────────────────────────────────────

    fn listing(tenant_id: Uuid) -> VehicleListing {
        VehicleListing::new(
            tenant_id,
            Uuid::new_v4(),
            "ABC-1234".into(),
            SizeClass::L300,
            1_500.0,
            Some(12.0),
            50_00,   // base AED 50.00
            2_00,    // AED 2.00/km
            Some(10), // AED 0.10/kg
            "Metro Manila".into(),
            Utc::now() - Duration::hours(1),
            Utc::now() + Duration::hours(6),
            15,
        )
    }

    fn cmd(listing_id: Uuid, method: BookingPaymentMethod) -> CreateBookingCommand {
        CreateBookingCommand {
            listing_id,
            shipment_id: Uuid::new_v4(),
            awb: "CM-PH1-0000001X".into(),
            consumer_name: "Maria Reyes".into(),
            consumer_phone: Some("+639171234567".into()),
            pickup_label: "Warehouse 4, Pasig".into(),
            dropoff_label: "Ermita".into(),
            cargo_weight_kg: 800.0,
            cargo_volume_m3: Some(6.0),
            distance_km: 22.0,
            pickup_at: Utc::now() + Duration::hours(2),
            payment_method: method,
        }
    }

    // ── Fake repository ───────────────────────────────────────────────────

    #[derive(Default)]
    struct FakeRepo {
        listings: Mutex<Vec<VehicleListing>>,
        bookings: Mutex<Vec<MarketplaceBooking>>,
        /// The next N `transition_booking` calls lose the compare-and-set
        /// (write nothing, return false), as if another writer got in first.
        lose_transitions: std::sync::atomic::AtomicUsize,
        /// Every `find_booking_by_id` fails -- a database outage.
        fail_reads: std::sync::atomic::AtomicBool,
        /// Every `create_booking` fails -- an INSERT error.
        fail_create: std::sync::atomic::AtomicBool,
        /// Counts `save_booking` calls (the release path must not use it).
        saves: std::sync::atomic::AtomicUsize,
        /// `dispatch_attempted_at`, which no entity field carries.
        attempts: Mutex<std::collections::HashMap<Uuid, DateTime<Utc>>>,
    }

    impl FakeRepo {
        fn with_listing(l: VehicleListing) -> Arc<Self> {
            let r = Arc::new(Self::default());
            r.listings.lock().unwrap().push(l);
            r
        }
        fn age_dispatch_attempts(&self) {
            for at in self.attempts.lock().unwrap().values_mut() {
                *at -= Duration::seconds(crate::domain::entities::DISPATCH_ATTEMPT_WINDOW_SECS + 1);
            }
        }
        fn booking(&self, id: Uuid) -> MarketplaceBooking {
            self.bookings.lock().unwrap().iter().find(|b| b.id == id).cloned()
                .expect("booking should be persisted")
        }
    }

    #[async_trait::async_trait]
    impl MarketplaceRepository for FakeRepo {
        async fn create_listing(&self, l: &VehicleListing) -> anyhow::Result<()> {
            self.listings.lock().unwrap().push(l.clone());
            Ok(())
        }
        async fn find_listing_by_id(&self, id: Uuid) -> anyhow::Result<Option<VehicleListing>> {
            Ok(self.listings.lock().unwrap().iter().find(|l| l.id == id).cloned())
        }
        async fn list_listings_by_carrier(&self, _c: Uuid, _l: i64, _o: i64) -> anyhow::Result<Vec<VehicleListing>> {
            Ok(self.listings.lock().unwrap().clone())
        }
        async fn list_listings_by_tenant(&self, t: Uuid, _l: i64, _o: i64) -> anyhow::Result<Vec<VehicleListing>> {
            Ok(self.listings.lock().unwrap().iter().filter(|l| l.tenant_id == t).cloned().collect())
        }
        async fn list_bookings_by_tenant(&self, t: Uuid, _l: i64, _o: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
            Ok(self.bookings.lock().unwrap().iter().filter(|b| b.tenant_id == t).cloned().collect())
        }
        async fn count_listings_by_tenant(&self, t: Uuid) -> anyhow::Result<i64> {
            Ok(self.listings.lock().unwrap().iter().filter(|l| l.tenant_id == t).count() as i64)
        }
        async fn count_bookings_by_tenant(&self, t: Uuid) -> anyhow::Result<i64> {
            Ok(self.bookings.lock().unwrap().iter().filter(|b| b.tenant_id == t).count() as i64)
        }
        async fn update_listing(&self, _l: &VehicleListing) -> anyhow::Result<()> { Ok(()) }
        async fn delete_listing(&self, _id: Uuid) -> anyhow::Result<bool> { Ok(true) }
        async fn find_available_listings(
            &self, _t: Uuid, _w: f32, _s: Option<&str>, _at: DateTime<Utc>, limit: i64, only: Option<&[Uuid]>,
        ) -> anyhow::Result<Vec<VehicleListing>> {
            // As the SQL: the carriers asked for, cheapest first, then the limit.
            let mut all = self.listings.lock().unwrap().clone();
            all.retain(|l| only.is_none_or(|ids| ids.contains(&l.carrier_id)));
            all.sort_by_key(|l| (l.base_price_cents, l.per_km_cents));
            all.truncate(usize::try_from(limit).unwrap_or(0));
            Ok(all)
        }
        async fn create_booking(&self, b: &MarketplaceBooking) -> anyhow::Result<()> {
            if self.fail_create.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("insert failed");
            }
            self.bookings.lock().unwrap().push(b.clone());
            Ok(())
        }
        async fn save_booking_payment_reference(&self, b: &MarketplaceBooking) -> anyhow::Result<()> {
            let mut all = self.bookings.lock().unwrap();
            if let Some(e) = all.iter_mut().find(|x| x.id == b.id) {
                e.payment_intent_id = b.payment_intent_id;
                e.payment_checkout_url = b.payment_checkout_url.clone();
            }
            Ok(())
        }
        async fn find_booking_by_id(&self, id: Uuid) -> anyhow::Result<Option<MarketplaceBooking>> {
            if self.fail_reads.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("connection reset by peer");
            }
            Ok(self.bookings.lock().unwrap().iter().find(|b| b.id == id).cloned())
        }
        async fn list_bookings_by_carrier(&self, c: Uuid, _l: i64, _o: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
            Ok(self.bookings.lock().unwrap().iter().filter(|b| b.carrier_id == c).cloned().collect())
        }
        async fn list_bookings_by_booker(&self, _t: Uuid, u: Uuid, _l: i64, _o: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
            Ok(self.bookings.lock().unwrap().iter()
                .filter(|b| b.booked_by_user_id == Some(u)).cloned().collect())
        }
        async fn list_pending_bookings(&self, _l: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
            Ok(self.bookings.lock().unwrap().iter()
                .filter(|b| b.status == BookingStatus::Pending).cloned().collect())
        }
    async fn find_booking_for_driver_event(&self, shipment_id: Uuid) -> anyhow::Result<Option<MarketplaceBooking>> {
        Ok(self.bookings.lock().unwrap().iter()
            .filter(|b| b.shipment_id == shipment_id && b.driver_id.is_some() && matches!(
                b.status,
                BookingStatus::Accepted | BookingStatus::InTransit | BookingStatus::Disputed
                    | BookingStatus::Delivered | BookingStatus::Cancelled))
            .max_by_key(|b| b.created_at).cloned())
    }
    async fn list_bookings_awaiting_dispatch(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
        Ok(self.bookings.lock().unwrap().iter()
            .filter(|b| b.status == BookingStatus::Accepted && b.driver_id.is_some()
                && b.dispatched_at.is_none()
                && b.dispatch_error.as_deref().is_none_or(|e| e == "DISPATCH_UNAVAILABLE"))
            .take(usize::try_from(limit).unwrap_or(0)).cloned().collect())
    }
    async fn mark_hold_released(&self, t: Uuid, id: Uuid, at: DateTime<Utc>) -> anyhow::Result<bool> {
        let mut all = self.bookings.lock().unwrap();
        match all.iter_mut().find(|b| b.id == id && b.tenant_id == t && b.hold_released_at.is_none()) {
            Some(b) => { b.hold_released_at = Some(at); Ok(true) }
            None => Ok(false),
        }
    }
    async fn record_dispatch_outcome(
        &self, t: Uuid, id: Uuid, expected: Uuid, actual: Uuid,
        assignment: Option<Uuid>, at: Option<DateTime<Utc>>, err: Option<String>,
    ) -> anyhow::Result<bool> {
        let mut all = self.bookings.lock().unwrap();
        match all.iter_mut().find(|b| b.id == id && b.tenant_id == t
            && b.driver_id == Some(expected) && b.dispatched_at.is_none())
        {
            Some(b) => {
                b.driver_id = Some(actual);
                if assignment.is_some() { b.dispatch_assignment_id = assignment; }
                if at.is_some() { b.dispatched_at = at; }
                b.dispatch_error = err;
                b.updated_at = Utc::now();
                Ok(true)
            }
            None => Ok(false),
        }
    }
    async fn set_booking_driver(&self, t: Uuid, id: Uuid, driver: Option<Uuid>) -> anyhow::Result<bool> {
        let mut all = self.bookings.lock().unwrap();
        match all.iter_mut().find(|b| b.id == id && b.tenant_id == t
            && b.status == BookingStatus::Accepted && b.dispatched_at.is_none()
            // Outside driver only after dispatch stored a refusal (not mere unavailability).
            && (driver.is_some()
                || b.dispatch_error.as_deref().is_some_and(|e| e != "DISPATCH_UNAVAILABLE")))
        {
            Some(b) => { b.driver_id = driver; b.dispatch_error = None; b.updated_at = Utc::now(); Ok(true) }
            None => Ok(false),
        }
    }
    async fn transition_lifecycle(&self, b: &MarketplaceBooking, expected: &BookingStatus) -> anyhow::Result<bool> {
        let lose = self.lose_transitions.load(std::sync::atomic::Ordering::SeqCst);
        if lose > 0 {
            self.lose_transitions.store(lose - 1, std::sync::atomic::Ordering::SeqCst);
            return Ok(false);
        }
        let mut all = self.bookings.lock().unwrap();
        match all.iter_mut().find(|x| x.id == b.id && x.tenant_id == b.tenant_id && x.status == *expected) {
            Some(e) => {
                e.status = b.status.clone();
                if b.picked_up_at.is_some() { e.picked_up_at = b.picked_up_at; }
                if b.picked_up_by.is_some() { e.picked_up_by = b.picked_up_by.clone(); }
                if b.pickup_notes.is_some() { e.pickup_notes = b.pickup_notes.clone(); }
                if b.delivered_at.is_some() { e.delivered_at = b.delivered_at; }
                if b.delivered_by.is_some() { e.delivered_by = b.delivered_by.clone(); }
                if b.delivery_notes.is_some() { e.delivery_notes = b.delivery_notes.clone(); }
                if b.pop_id.is_some() { e.pop_id = b.pop_id; }
                if b.pod_id.is_some() { e.pod_id = b.pod_id; }
                e.updated_at = b.updated_at;
                Ok(true)
            }
            None => Ok(false),
        }
    }
    async fn transition_dispute(&self, b: &MarketplaceBooking, expected: &BookingStatus) -> anyhow::Result<bool> {
        let lose = self.lose_transitions.load(std::sync::atomic::Ordering::SeqCst);
        if lose > 0 {
            self.lose_transitions.store(lose - 1, std::sync::atomic::Ordering::SeqCst);
            return Ok(false);
        }
        let mut all = self.bookings.lock().unwrap();
        match all.iter_mut().find(|x| x.id == b.id && x.tenant_id == b.tenant_id && x.status == *expected) {
            Some(e) => {
                e.status = b.status.clone();
                e.dispute_reason = b.dispute_reason.clone();
                e.disputed_at = b.disputed_at;
                e.disputed_by = b.disputed_by;
                e.dispute_outcome = b.dispute_outcome;
                e.dispute_resolution_notes = b.dispute_resolution_notes.clone();
                e.dispute_resolved_at = b.dispute_resolved_at;
                e.dispute_resolved_by = b.dispute_resolved_by;
                if e.delivered_at.is_none() { e.delivered_at = b.delivered_at; }
                e.updated_at = b.updated_at;
                Ok(true)
            }
            None => Ok(false),
        }
    }
    async fn fill_late_evidence(
        &self, t: Uuid, id: Uuid, pop: Option<Uuid>, pod: Option<Uuid>, at: Option<chrono::DateTime<Utc>>,
    ) -> anyhow::Result<bool> {
        let mut all = self.bookings.lock().unwrap();
        match all.iter_mut().find(|b| b.id == id && b.tenant_id == t) {
            Some(b) => {
                if b.pop_id.is_none() { b.pop_id = pop; }
                if b.pod_id.is_none() { b.pod_id = pod; }
                if b.delivered_at.is_none() { b.delivered_at = at; }
                b.updated_at = Utc::now();
                Ok(true)
            }
            None => Ok(false),
        }
    }
    async fn list_bookings_awaiting_hold_release(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
        Ok(self.bookings.lock().unwrap().iter()
            .filter(|b| matches!(b.status, BookingStatus::Rejected | BookingStatus::Cancelled)
                && b.hold_placed_at.is_some() && b.hold_released_at.is_none()
                && b.dispute_outcome.is_none() && b.admin_cancelled_at.is_none())
            .take(usize::try_from(limit).unwrap_or(0)).cloned().collect())
    }
    async fn claim_dispatch_attempt(&self, t: Uuid, id: Uuid, driver: Uuid) -> anyhow::Result<bool> {
        let live = self.bookings.lock().unwrap().iter().any(|b| b.id == id && b.tenant_id == t
            && b.status == BookingStatus::Accepted && b.driver_id == Some(driver) && b.dispatched_at.is_none());
        if live {
            self.attempts.lock().unwrap().insert(id, Utc::now());
        }
        Ok(live)
    }
    async fn transition_admin_cancel(
        &self, b: &MarketplaceBooking, expected_payment: BookingPaymentStatus,
    ) -> anyhow::Result<bool> {
        let lose = self.lose_transitions.load(std::sync::atomic::Ordering::SeqCst);
        if lose > 0 {
            self.lose_transitions.store(lose - 1, std::sync::atomic::Ordering::SeqCst);
            return Ok(false);
        }
        let window = Duration::seconds(crate::domain::entities::DISPATCH_ATTEMPT_WINDOW_SECS);
        if self.attempts.lock().unwrap().get(&b.id).is_some_and(|at| *at > Utc::now() - window) {
            return Ok(false);
        }
        let mut all = self.bookings.lock().unwrap();
        match all.iter_mut().find(|x| x.id == b.id && x.tenant_id == b.tenant_id
            && x.status == BookingStatus::Accepted && x.picked_up_at.is_none()
            && x.payment_status == expected_payment)
        {
            Some(e) => {
                e.status = b.status.clone();
                e.payment_status = b.payment_status;
                e.admin_cancelled_at = b.admin_cancelled_at;
                e.admin_cancelled_by = b.admin_cancelled_by;
                e.admin_cancel_reason = b.admin_cancel_reason.clone();
                e.refund_due = b.refund_due;
                e.updated_at = b.updated_at;
                Ok(true)
            }
            None => Ok(false),
        }
    }
        async fn save_booking(&self, b: &MarketplaceBooking) -> anyhow::Result<()> {
            self.saves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut all = self.bookings.lock().unwrap();
            if let Some(e) = all.iter_mut().find(|x| x.id == b.id) { *e = b.clone(); }
            Ok(())
        }
        /// Models the SQL guard: write only if the stored row still has the
        /// expected status and payment status.
        async fn transition_booking(
            &self,
            b: &MarketplaceBooking,
            expected_status: &BookingStatus,
            expected_payment: BookingPaymentStatus,
        ) -> anyhow::Result<bool> {
            let lose = self.lose_transitions.load(std::sync::atomic::Ordering::SeqCst);
            if lose > 0 {
                self.lose_transitions.store(lose - 1, std::sync::atomic::Ordering::SeqCst);
                return Ok(false);
            }
            let mut all = self.bookings.lock().unwrap();
            match all.iter_mut().find(|x| {
                x.id == b.id && x.tenant_id == b.tenant_id
                    && x.status == *expected_status && x.payment_status == expected_payment
            }) {
                Some(e) => { *e = b.clone(); Ok(true) }
                None => Ok(false),
            }
        }
    }

    // ── Fake gateway ──────────────────────────────────────────────────────

    #[derive(Default)]
    struct FakePayments {
        captures:      Mutex<Vec<Uuid>>,
        voids:         Mutex<Vec<Uuid>>,
        capture_fails: bool,
        void_fails:    bool,
        /// Fail this many void calls, then succeed -- a flaky provider.
        void_fail_first: std::sync::atomic::AtomicUsize,
        /// Runs inside the provider call -- the window in which another
        /// request can move the booking. Models a racing writer.
        during_call:   Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    }

    impl FakePayments {
        fn race(&self) {
            if let Some(f) = self.during_call.lock().unwrap().as_ref() { f() }
        }
    }

    #[async_trait::async_trait]
    impl BookingPayments for FakePayments {
        async fn authorize(
            &self, _t: Uuid, booking_id: Uuid, _a: i64, _c: &str, _r: &str,
        ) -> anyhow::Result<AuthorizedIntent> {
            Ok(AuthorizedIntent {
                intent_id: Uuid::new_v4(),
                checkout_url: format!("https://ni.example/pay/{booking_id}"),
            })
        }
        async fn capture(&self, intent_id: Uuid) -> anyhow::Result<()> {
            self.captures.lock().unwrap().push(intent_id);
            self.race();
            if self.capture_fails { anyhow::bail!("gateway refused the capture") }
            Ok(())
        }
        async fn void(&self, intent_id: Uuid) -> anyhow::Result<()> {
            self.voids.lock().unwrap().push(intent_id);
            self.race();
            if self.void_fails { anyhow::bail!("gateway refused the void") }
            let left = self.void_fail_first.load(std::sync::atomic::Ordering::SeqCst);
            if left > 0 {
                self.void_fail_first.store(left - 1, std::sync::atomic::Ordering::SeqCst);
                anyhow::bail!("gateway timed out on the void")
            }
            Ok(())
        }
    }

    /// An in-process broker, so publishing costs nothing and does not need a
    /// cluster. `KafkaProducer` is a concrete type on `MarketplaceService`, so
    /// it cannot be substituted with a trait object.
    fn noop_kafka() -> Arc<KafkaProducer> {
        let cluster = rdkafka::mocking::MockCluster::new(1).expect("mock kafka cluster");
        let brokers = cluster.bootstrap_servers();
        Box::leak(Box::new(cluster));
        Arc::new(KafkaProducer::new(&brokers).expect("noop kafka producer"))
    }

    fn service(repo: Arc<FakeRepo>, payments: Option<Arc<FakePayments>>) -> MarketplaceService {
        service_d(repo, payments, Some(Arc::new(crate::test_support::FakeDispatch::default())))
    }

    fn service_d(
        repo: Arc<FakeRepo>,
        payments: Option<Arc<FakePayments>>,
        dispatch: Option<Arc<crate::test_support::FakeDispatch>>,
    ) -> MarketplaceService {
        let mut svc = MarketplaceService::new(repo, noop_kafka(), crate::test_support::open_gate())
            .with_shipments(Arc::new(crate::test_support::FakeDirectory::default()));
        if let Some(d) = dispatch { svc = svc.with_dispatch(d); }
        match payments {
            Some(p) => svc.with_payments(p, "AED".into(), "https://example.invalid/return".into()),
            None => svc,
        }
    }

    /// Places a booking on a shipment the booker owns, as a merchant.
    async fn book(
        svc: &MarketplaceService,
        tenant: Uuid,
        user: Uuid,
        email: Option<String>,
        cmd: CreateBookingCommand,
    ) -> Result<PlacedBooking, BookingError> {
        crate::test_support::BOOKER
            .scope((tenant, user), svc.create_booking(tenant, user, false, email, cmd))
            .await
    }

    // ── Shipment ownership ────────────────────────────────────────────────

    /// Books a shipment the directory answers `answer` for.
    async fn book_answering(
        answer: DirectoryAnswer,
        tenant: Uuid,
        user: Uuid,
        tenant_wide: bool,
    ) -> (Result<PlacedBooking, BookingError>, Arc<FakeRepo>, Arc<FakeDispatch>, MarketplaceService) {
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let d = Arc::new(FakeDispatch::default());
        let svc = service_d(repo.clone(), Some(Arc::new(FakePayments::default())), Some(d.clone()))
            .with_shipments(FakeDirectory::answering(answer));
        let r = svc
            .create_booking(tenant, user, tenant_wide, None, cmd(l.id, BookingPaymentMethod::Online))
            .await;
        (r, repo, d, svc)
    }

    fn assert_nothing_happened(repo: &FakeRepo, d: &FakeDispatch, svc: &MarketplaceService) {
        assert!(d.holds.lock().unwrap().is_empty(), "no hold");
        assert!(repo.bookings.lock().unwrap().is_empty(), "no booking row, so no payment");
        assert!(svc.published.lock().unwrap().is_empty(), "no event");
    }

    #[tokio::test]
    async fn a_shipment_the_caller_may_not_book_reads_as_missing_and_is_not_held() {
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());
        let owned = |tenant_id, merchant_id| {
            DirectoryAnswer::Owned(ShipmentOwner { tenant_id, merchant_id, awb: "CM-OWN".into() })
        };
        for (name, answer, tenant_wide) in [
            ("another merchant", owned(tenant, Uuid::new_v4()), false),
            ("another tenant", owned(Uuid::new_v4(), user), false),
            ("another tenant, operator", owned(Uuid::new_v4(), user), true),
            ("missing", DirectoryAnswer::Missing, false),
            ("missing, operator", DirectoryAnswer::Missing, true),
        ] {
            let (r, repo, d, svc) = book_answering(answer, tenant, user, tenant_wide).await;
            assert!(matches!(r, Err(BookingError::ShipmentNotFound(_))), "{name}: {r:?}");
            assert_nothing_happened(&repo, &d, &svc);
        }
    }

    #[tokio::test]
    async fn an_unreachable_or_unconfigured_directory_refuses_the_booking() {
        let tenant = Uuid::new_v4();
        let (r, repo, d, svc) = book_answering(DirectoryAnswer::Down, tenant, Uuid::new_v4(), true).await;
        assert!(matches!(r, Err(BookingError::DirectoryUnavailable)), "{r:?}");
        assert_nothing_happened(&repo, &d, &svc);

        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let d = Arc::new(FakeDispatch::default());
        let svc = MarketplaceService::new(repo.clone(), noop_kafka(), crate::test_support::open_gate()).with_dispatch(d.clone());
        let r = svc
            .create_booking(tenant, Uuid::new_v4(), true, None, cmd(l.id, BookingPaymentMethod::Invoice))
            .await;
        assert!(matches!(r, Err(BookingError::DirectoryUnavailable)), "{r:?}");
        assert_nothing_happened(&repo, &d, &svc);
    }

    #[tokio::test]
    async fn the_owner_and_a_tenant_wide_operator_may_book() {
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());
        for (merchant_id, tenant_wide) in [(user, false), (Uuid::new_v4(), true)] {
            let answer = DirectoryAnswer::Owned(ShipmentOwner {
                tenant_id: tenant, merchant_id, awb: "CM-OWN".into(),
            });
            let (r, _repo, d, _svc) = book_answering(answer, tenant, user, tenant_wide).await;
            r.expect("may book");
            assert_eq!(d.holds.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn the_booking_carries_the_shipments_awb_not_the_bodys() {
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());
        let answer = DirectoryAnswer::Owned(ShipmentOwner {
            tenant_id: tenant, merchant_id: user, awb: "CM-REAL".into(),
        });
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let svc = service(repo.clone(), None).with_shipments(FakeDirectory::answering(answer));
        let body = cmd(l.id, BookingPaymentMethod::Invoice);
        assert_ne!(body.awb, "CM-REAL");

        let placed = svc.create_booking(tenant, user, false, None, body).await.unwrap();

        assert_eq!(placed.booking.awb, "CM-REAL");
        assert_eq!(repo.booking(placed.booking.id).awb, "CM-REAL");
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_REQUESTED)[0]["awb"], "CM-REAL");
    }

    #[tokio::test]
    async fn a_shipment_without_a_usable_awb_is_a_directory_failure() {
        let (tenant, user) = (Uuid::new_v4(), Uuid::new_v4());
        let answer = DirectoryAnswer::Owned(ShipmentOwner {
            tenant_id: tenant, merchant_id: user, awb: "  ".into(),
        });
        let (r, repo, d, svc) = book_answering(answer, tenant, user, false).await;
        assert!(matches!(r, Err(BookingError::DirectoryUnavailable)), "{r:?}");
        assert_nothing_happened(&repo, &d, &svc);
    }

    // ── Only open partners bring listings ─────────────────────────────────

    use crate::test_support::PartnerServices;

    /// A gate over `listings`' partners, all open for freight.
    fn freight_gate(
        listings: &[VehicleListing], enforce: bool,
    ) -> (Arc<PartnerServices>, Arc<ServiceGate>) {
        let services = Arc::new(PartnerServices::default());
        for l in listings {
            services.add_partner(l.tenant_id, l.carrier_id, &[Service::Freight]);
        }
        (services.clone(), Arc::new(ServiceGate::new(services, enforce)))
    }

    #[tokio::test]
    async fn a_hidden_listing_does_not_use_up_the_limit() {
        let tenant = Uuid::new_v4();
        let cheap = listing(tenant);
        let mut dear = listing(tenant);
        dear.base_price_cents += 100;
        let repo = FakeRepo::with_listing(cheap.clone());
        repo.listings.lock().unwrap().push(dear.clone());

        for (enforce, first) in [(true, dear.id), (false, cheap.id)] {
            let (services, gate) = freight_gate(&[cheap.clone(), dear.clone()], enforce);
            services.stop(cheap.carrier_id, Service::Freight);
            let svc = service(repo.clone(), None).with_gate(gate);
            let found = svc.find_available_listings(tenant, 0.0, None, 1).await.unwrap();
            assert_eq!(found.iter().map(|l| l.id).collect::<Vec<_>>(), vec![first], "enforce {enforce}");
            // One question for all partners, however many listings.
            assert_eq!(services.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn a_listing_of_a_closed_partner_cannot_be_booked() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        for enforce in [true, false] {
            let (services, gate) = freight_gate(std::slice::from_ref(&l), enforce);
            services.stop(l.carrier_id, Service::Freight);
            let repo = FakeRepo::with_listing(l.clone());
            let d = Arc::new(FakeDispatch::default());
            let svc = service_d(repo.clone(), Some(Arc::new(FakePayments::default())), Some(d.clone()))
                .with_gate(gate);
            let r = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online)).await;
            if enforce {
                assert!(matches!(r, Err(BookingError::Unavailable(id)) if id == l.id), "{r:?}");
                assert_nothing_happened(&repo, &d, &svc);
            } else {
                r.expect("report mode refuses nothing");
                assert_eq!(d.holds.lock().unwrap().len(), 1);
            }
        }
    }

    #[tokio::test]
    async fn a_booking_made_earlier_can_still_be_accepted_and_delivered() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let (services, gate) = freight_gate(std::slice::from_ref(&l), true);
        let svc = service(FakeRepo::with_listing(l.clone()), Some(Arc::new(FakePayments::default())))
            .with_gate(gate);
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice))
            .await
            .unwrap();

        services.stop(l.carrier_id, Service::Freight);
        services.reads_fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let id = placed.booking.id;
        svc.accept_booking(id, l.carrier_id, AcceptBookingInput::default()).await.expect("accept");
        let input = RecordPickupInput { picked_up_by: None, pickup_notes: None };
        svc.record_pickup(id, l.carrier_id, input).await.expect("pickup");
        let done = svc.deliver_by_portal(id, l.carrier_id, DeliverBookingInput::default()).await.expect("deliver");
        assert_eq!(done.status, BookingStatus::Delivered);
    }

    #[tokio::test]
    async fn a_check_that_cannot_be_made_stops_new_work_only_when_enforcing() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        for enforce in [true, false] {
            let (services, gate) = freight_gate(std::slice::from_ref(&l), enforce);
            services.reads_fail.store(true, std::sync::atomic::Ordering::SeqCst);
            let repo = FakeRepo::with_listing(l.clone());
            let d = Arc::new(FakeDispatch::default());
            let svc = service_d(repo.clone(), None, Some(d.clone())).with_gate(gate);
            let found = svc.find_available_listings(tenant, 0.0, None, 10).await;
            let booked = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice)).await;
            if enforce {
                assert!(matches!(found, Err(AppError::Internal(_))), "{found:?}");
                assert!(matches!(booked, Err(BookingError::Other(_))), "{booked:?}");
                assert_nothing_happened(&repo, &d, &svc);
            } else {
                assert_eq!(found.unwrap().len(), 1);
                booked.expect("booked");
            }
        }
    }

    // ── Dispatch hold ─────────────────────────────────────────────────────

    use crate::test_support::{DirectoryAnswer, FakeDirectory, FakeDispatch};

    fn published(svc: &MarketplaceService, topic: &str) -> Vec<serde_json::Value> {
        svc.published.lock().unwrap().iter().filter(|(t, _)| t == topic).map(|(_, v)| v.clone()).collect()
    }

    #[tokio::test]
    async fn booking_places_a_hold_before_it_is_visible() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let d = Arc::new(FakeDispatch::default());
        let svc = service_d(repo.clone(), None, Some(d.clone()));
        let c = cmd(l.id, BookingPaymentMethod::Invoice);
        let shipment = c.shipment_id;

        let placed = book(&svc, tenant, Uuid::new_v4(), Some("m@x.test".into()), c).await.unwrap();

        assert_eq!(d.holds.lock().unwrap().as_slice(), &[(tenant, shipment, placed.booking.id)]);
        let stored = repo.booking(placed.booking.id);
        assert!(stored.hold_placed_at.is_some());
        assert_eq!(stored.booked_by_email.as_deref(), Some("m@x.test"));
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_REQUESTED).len(), 1);
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_REQUESTED)[0]["merchant_email"], "m@x.test");
    }

    #[tokio::test]
    async fn refused_hold_cancels_the_booking_and_returns_409() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let d = Arc::new(FakeDispatch::default());
        *d.refuse_hold.lock().unwrap() = Some("ALREADY_DISPATCHED".into());
        let svc = service_d(repo.clone(), Some(Arc::new(FakePayments::default())), Some(d.clone()));

        let err = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap_err();
        let app: AppError = err.into();

        match &app {
            AppError::Conflict(code) => assert_eq!(code, "ALREADY_DISPATCHED"),
            other => panic!("expected Conflict, got {other:?}"),
        }
        assert!(app.to_string().contains("ALREADY_DISPATCHED"));
        let all = repo.bookings.lock().unwrap().clone();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].status, BookingStatus::Cancelled);
        assert!(all[0].payment_intent_id.is_none(), "no payment authorize call");
        assert!(d.releases.lock().unwrap().is_empty(), "nothing was held");
        let cancelled = published(&svc, topics::MARKETPLACE_BOOKING_CANCELLED);
        assert_eq!(cancelled[0]["reason"], "hold_refused");
    }

    #[tokio::test]
    async fn dispatch_unavailable_fails_closed_with_503() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let d = Arc::new(FakeDispatch::default());
        d.hold_down.store(true, std::sync::atomic::Ordering::SeqCst);
        let svc = service_d(repo.clone(), None, Some(d));

        let err = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice))
            .await
            .unwrap_err();
        assert!(matches!(AppError::from(err), AppError::ServiceUnavailable(_)));
        assert!(repo.bookings.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dispatch_not_configured_fails_closed_with_503() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let svc = service_d(repo.clone(), None, None);

        let err = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice))
            .await
            .unwrap_err();
        assert!(matches!(AppError::from(err), AppError::ServiceUnavailable(_)));
        assert!(repo.bookings.lock().unwrap().is_empty());
    }

    async fn placed_invoice(d: Arc<FakeDispatch>) -> (Arc<FakeRepo>, MarketplaceService, MarketplaceBooking, VehicleListing) {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let svc = service_d(repo.clone(), None, Some(d));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice))
            .await
            .unwrap();
        (repo, svc, placed.booking, l)
    }

    #[tokio::test]
    async fn reject_cancel_expire_and_payment_failure_release_the_hold() {
        // reject
        let d = Arc::new(FakeDispatch::default());
        let (repo, svc, b, l) = placed_invoice(d.clone()).await;
        svc.reject_booking(b.id, l.carrier_id).await.unwrap();
        assert!(repo.booking(b.id).hold_released_at.is_some());
        assert_eq!(d.releases.lock().unwrap().len(), 1);

        // merchant cancel
        let d = Arc::new(FakeDispatch::default());
        let (repo, svc, b, _) = placed_invoice(d.clone()).await;
        svc.cancel_booking_by_merchant(b.id, b.tenant_id, b.booked_by_user_id.unwrap()).await.unwrap();
        assert!(repo.booking(b.id).hold_released_at.is_some());
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_CANCELLED)[0]["reason"], "merchant");

        // expiry
        let d = Arc::new(FakeDispatch::default());
        let (repo, svc, b, _) = placed_invoice(d.clone()).await;
        let mut aged = repo.booking(b.id);
        aged.created_at = Utc::now() - Duration::minutes(30);
        aged.payment_authorized_at = Some(Utc::now() - Duration::minutes(30));
        repo.save_booking(&aged).await.unwrap();
        assert_eq!(svc.sweep_expired_bookings().await.unwrap(), 1);
        assert!(repo.booking(b.id).hold_released_at.is_some());
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_CANCELLED)[0]["reason"], "expired");

        // payment failure
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let d = Arc::new(FakeDispatch::default());
        let svc = Arc::new(service_d(repo.clone(), Some(Arc::new(FakePayments::default())), Some(d.clone())));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();
        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        crate::infrastructure::booking_payment_consumer::handle_failed(
            placed.booking.id, "declined", &dyn_repo, Some(&svc),
        ).await.unwrap();
        assert!(repo.booking(placed.booking.id).hold_released_at.is_some());
        assert_eq!(d.releases.lock().unwrap().len(), 1);
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_CANCELLED)[0]["reason"], "payment_failed");
    }

    #[tokio::test]
    async fn failed_release_is_retried_by_the_sweeper() {
        let d = Arc::new(FakeDispatch::default());
        let (repo, svc, b, l) = placed_invoice(d.clone()).await;
        d.release_fail_first.store(1, std::sync::atomic::Ordering::SeqCst);

        svc.reject_booking(b.id, l.carrier_id).await.unwrap();
        assert!(repo.booking(b.id).hold_released_at.is_none(), "failed release leaves it NULL");

        assert_eq!(svc.sweep_hold_releases().await.unwrap(), 1);
        assert!(repo.booking(b.id).hold_released_at.is_some());
        assert_eq!(svc.sweep_hold_releases().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn cancelled_event_is_published_with_reason() {
        let d = Arc::new(FakeDispatch::default());
        let (_repo, svc, b, _) = placed_invoice(d).await;
        svc.cancel_booking_by_merchant(b.id, b.tenant_id, b.booked_by_user_id.unwrap()).await.unwrap();
        let ev = published(&svc, topics::MARKETPLACE_BOOKING_CANCELLED);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["reason"], "merchant");
        assert_eq!(ev[0]["booking_id"], serde_json::json!(b.id));
    }

    #[tokio::test]
    async fn requested_is_published_for_online_bookings_on_authorization() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let svc = Arc::new(service(repo.clone(), Some(Arc::new(FakePayments::default()))));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();
        assert!(published(&svc, topics::MARKETPLACE_BOOKING_REQUESTED).is_empty(),
            "an unfunded online booking is not announced");

        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        crate::infrastructure::booking_payment_consumer::handle_authorized(
            placed.booking.id, Uuid::new_v4(), &dyn_repo, None, Some(&svc), &[],
        ).await.unwrap();

        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_REQUESTED).len(), 1);
    }

    #[tokio::test]
    async fn a_failed_insert_after_the_hold_releases_it() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        repo.fail_create.store(true, std::sync::atomic::Ordering::SeqCst);
        let d = Arc::new(FakeDispatch::default());
        let svc = service_d(repo.clone(), None, Some(d.clone()));
        let r = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice)).await;
        assert!(r.is_err());
        assert_eq!(d.holds.lock().unwrap().len(), 1);
        assert_eq!(d.releases.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_unavailable_hold_is_released_best_effort_and_returns_503() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let d = Arc::new(FakeDispatch::default());
        d.hold_down.store(true, std::sync::atomic::Ordering::SeqCst);
        let svc = service_d(repo.clone(), None, Some(d.clone()));
        let err = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice)).await.unwrap_err();
        assert!(matches!(AppError::from(err), AppError::ServiceUnavailable(_)));
        assert_eq!(d.releases.lock().unwrap().len(), 1);
        assert!(repo.bookings.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn refused_hold_still_409s_when_the_audit_row_cannot_be_saved() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        repo.fail_create.store(true, std::sync::atomic::Ordering::SeqCst);
        let d = Arc::new(FakeDispatch::default());
        *d.refuse_hold.lock().unwrap() = Some("ALREADY_BOOKED".into());
        let svc = service_d(repo, None, Some(d));
        let err = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice)).await.unwrap_err();
        assert!(matches!(AppError::from(err), AppError::Conflict(c) if c == "ALREADY_BOOKED"));
    }

    #[tokio::test]
    async fn releasing_a_hold_never_rewrites_the_whole_row() {
        let d = Arc::new(FakeDispatch::default());
        let (repo, svc, b, l) = placed_invoice(d).await;
        let before = repo.saves.load(std::sync::atomic::Ordering::SeqCst);
        svc.reject_booking(b.id, l.carrier_id).await.unwrap();
        assert!(repo.booking(b.id).hold_released_at.is_some());
        assert_eq!(repo.saves.load(std::sync::atomic::Ordering::SeqCst), before, "no save_booking on release");
    }

    #[tokio::test]
    async fn a_late_payment_failure_on_a_cancelled_booking_publishes_no_second_cancel() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let user = Uuid::new_v4();
        let svc = Arc::new(service(repo.clone(), Some(Arc::new(FakePayments::default()))));
        let placed = book(&svc, tenant, user, None, cmd(l.id, BookingPaymentMethod::Online)).await.unwrap();
        svc.cancel_booking_by_merchant(placed.booking.id, tenant, user).await.unwrap();
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_CANCELLED).len(), 1);

        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        crate::infrastructure::booking_payment_consumer::handle_failed(
            placed.booking.id, "declined", &dyn_repo, Some(&svc),
        ).await.unwrap();
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_CANCELLED).len(), 1, "no duplicate");
    }

    // ── The quote ─────────────────────────────────────────────────────────

    /// The price comes from the listing's own rate card. `CreateBookingCommand`
    /// deliberately has no price field -- a client-supplied price is a
    /// client-supplied discount.
    #[test]
    fn the_quote_is_the_rate_card_applied_to_the_job() {
        let l = listing(Uuid::new_v4());
        // 50.00 base + 22km x 2.00 + 800kg x 0.10 = 50.00 + 44.00 + 80.00
        assert_eq!(quote_price_cents(&l, 22.0, 800.0), 50_00 + 44_00 + 80_00);
    }

    /// A listing with no per-kg rate prices on distance alone rather than
    /// treating the missing rate as an error or as zero-weight.
    #[test]
    fn a_listing_without_a_per_kg_rate_prices_on_distance_only() {
        let mut l = listing(Uuid::new_v4());
        l.per_kg_cents = None;
        assert_eq!(quote_price_cents(&l, 10.0, 900.0), 50_00 + 20_00);
    }

    /// Negative quantities floor at zero rather than subtracting from the base
    /// price -- otherwise `distance_km: -1000` is a discount.
    #[test]
    fn negative_quantities_cannot_reduce_the_price() {
        let l = listing(Uuid::new_v4());
        assert_eq!(quote_price_cents(&l, -1000.0, -1000.0), l.base_price_cents);
    }

    // ── Placing a booking ─────────────────────────────────────────────────

    #[tokio::test]
    async fn an_invoice_booking_is_visible_to_the_carrier_immediately() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let svc = service(repo.clone(), None);

        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice))
            .await
            .expect("invoice booking should succeed with no gateway configured");

        assert!(placed.checkout_url.is_none(), "invoice needs no card page");
        assert!(placed.booking.is_offered_to_carrier());
        assert_eq!(placed.booking.quoted_price_cents, 50_00 + 44_00 + 80_00);
    }

    /// The rule the deferred design exists for: a carrier must not be shown a
    /// booking the merchant has not funded, or they would hold a truck for a
    /// job that may never be paid for.
    #[tokio::test]
    async fn an_online_booking_is_hidden_from_the_carrier_until_the_hold_lands() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let svc = service(repo.clone(), Some(Arc::new(FakePayments::default())));

        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();

        assert!(placed.checkout_url.is_some(), "online must return a card page");
        assert!(!placed.booking.is_offered_to_carrier());

        let visible = svc.list_bookings(l.carrier_id, 50, 0).await.unwrap();
        assert!(visible.is_empty(), "an unfunded booking must not appear in the carrier's inbox");

        // ...and once the hold lands, it does.
        let mut b = repo.booking(placed.booking.id);
        b.payment_authorized(Uuid::new_v4()).unwrap();
        repo.save_booking(&b).await.unwrap();
        assert_eq!(svc.list_bookings(l.carrier_id, 50, 0).await.unwrap().len(), 1);
    }

    /// The row must exist before the gateway call: `authorize` stamps the
    /// booking id as the intent's reference, and the webhook can arrive before
    /// `create_booking` has even returned.
    #[tokio::test]
    async fn an_online_booking_is_persisted_before_the_gateway_is_called() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let svc = service(repo.clone(), Some(Arc::new(FakePayments::default())));

        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();

        let stored = repo.booking(placed.booking.id);
        assert!(stored.payment_intent_id.is_some(), "the intent id must be written back");
        assert_eq!(stored.resumable_checkout_url(), placed.checkout_url.as_deref());
    }

    #[tokio::test]
    async fn online_is_refused_when_no_gateway_is_configured() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let svc = service(FakeRepo::with_listing(l.clone()), None);
        let err = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .expect_err("online must be refused rather than silently downgraded to invoice");
        assert!(matches!(err, BookingError::OnlineUnavailable), "got {err:?}");
    }

    #[tokio::test]
    async fn a_load_the_vehicle_cannot_carry_is_refused() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let svc = service(FakeRepo::with_listing(l.clone()), None);
        let mut c = cmd(l.id, BookingPaymentMethod::Invoice);
        c.cargo_weight_kg = 9_000.0;
        assert!(matches!(
            book(&svc, tenant, Uuid::new_v4(), None, c).await,
            Err(BookingError::TooHeavy { .. })
        ));
    }

    /// Cross-tenant listings read as absent, not forbidden, so ids cannot be
    /// enumerated across tenants.
    #[tokio::test]
    async fn another_tenants_listing_is_not_bookable_and_reads_as_missing() {
        let l = listing(Uuid::new_v4());
        let svc = service(FakeRepo::with_listing(l.clone()), None);
        let err = book(&svc, Uuid::new_v4(), Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice))
            .await
            .unwrap_err();
        assert!(matches!(err, BookingError::Unavailable(_)), "got {err:?}");
    }

    // ── Accept captures, reject voids ─────────────────────────────────────

    async fn funded_booking(
        payments: Arc<FakePayments>,
    ) -> (Arc<FakeRepo>, MarketplaceService, MarketplaceBooking) {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let svc = service(repo.clone(), Some(payments));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();
        let mut b = repo.booking(placed.booking.id);
        b.payment_authorized(b.payment_intent_id.unwrap()).unwrap();
        repo.save_booking(&b).await.unwrap();
        (repo, svc, b)
    }

    // ── Accept with a driver / change driver / dispatch sweeper ───────────

    /// A funded online booking (so capture is observable) with a scriptable dispatch.
    async fn funded_with_dispatch() -> (Arc<FakeRepo>, MarketplaceService, Arc<FakePayments>, Arc<FakeDispatch>, MarketplaceBooking) {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let pay = Arc::new(FakePayments::default());
        let d = Arc::new(FakeDispatch::default());
        let svc = service_d(repo.clone(), Some(pay.clone()), Some(d.clone()));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();
        let mut b = repo.booking(placed.booking.id);
        b.payment_authorized(b.payment_intent_id.unwrap()).unwrap();
        repo.save_booking(&b).await.unwrap();
        (repo, svc, pay, d, b)
    }

    fn with_driver(d: Uuid) -> AcceptBookingInput { AcceptBookingInput { driver_id: Some(d) } }

    #[tokio::test]
    async fn accept_with_driver_validates_before_capturing() {
        let (repo, svc, pay, d, b) = funded_with_dispatch().await;
        *d.refuse_validate.lock().unwrap() = Some("DRIVER_NOT_CARRIERS".into());

        let err = svc.accept_booking(b.id, b.carrier_id, with_driver(Uuid::new_v4())).await.unwrap_err();

        match &err {
            AppError::Validation(code) => assert_eq!(code, "DRIVER_NOT_CARRIERS"),
            other => panic!("expected Validation, got {other:?}"),
        }
        assert!(pay.captures.lock().unwrap().is_empty(), "no money taken for a refused driver");
        assert!(d.assigns.lock().unwrap().is_empty());
        assert_eq!(repo.booking(b.id).status, BookingStatus::Pending);
    }

    #[tokio::test]
    async fn accept_with_driver_refuses_503_when_validate_is_unavailable() {
        let (repo, svc, pay, d, b) = funded_with_dispatch().await;
        d.validate_down.store(true, std::sync::atomic::Ordering::SeqCst);

        let err = svc.accept_booking(b.id, b.carrier_id, with_driver(Uuid::new_v4())).await.unwrap_err();

        assert!(matches!(err, AppError::ServiceUnavailable(_)), "{err:?}");
        assert!(pay.captures.lock().unwrap().is_empty());
        assert_eq!(repo.booking(b.id).status, BookingStatus::Pending);
    }

    #[tokio::test]
    async fn accept_with_driver_assigns_and_records_it() {
        let (repo, svc, pay, d, b) = funded_with_dispatch().await;
        let driver = Uuid::new_v4();

        let out = svc.accept_booking(b.id, b.carrier_id, with_driver(driver)).await.unwrap();

        assert!(!out.dispatch_pending);
        assert_eq!(pay.captures.lock().unwrap().len(), 1);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Accepted);
        assert_eq!(saved.driver_id, Some(driver));
        assert!(saved.dispatch_assignment_id.is_some());
        assert!(saved.dispatched_at.is_some());
        assert!(saved.dispatch_error.is_none());
        assert_eq!(out.booking.dispatch_assignment_id, saved.dispatch_assignment_id);
        assert_eq!(
            d.assigns.lock().unwrap().as_slice(),
            &[(b.tenant_id, b.shipment_id, b.id, b.carrier_id, driver)]
        );
        let accepted = published(&svc, topics::MARKETPLACE_BOOKING_ACCEPTED);
        assert_eq!(accepted[0]["driver_id"], serde_json::json!(driver.to_string()));
    }

    #[tokio::test]
    async fn accept_succeeds_when_assign_is_unavailable() {
        let (repo, svc, _pay, d, b) = funded_with_dispatch().await;
        d.assign_down.store(true, std::sync::atomic::Ordering::SeqCst);
        let driver = Uuid::new_v4();

        let out = svc.accept_booking(b.id, b.carrier_id, with_driver(driver)).await.unwrap();

        assert!(out.dispatch_pending);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Accepted);
        assert_eq!(saved.driver_id, Some(driver));
        assert!(saved.dispatched_at.is_none());
        assert!(saved.dispatch_error.is_none(), "still retrying, nothing stored");
    }

    #[tokio::test]
    async fn accept_stores_a_refused_assign_and_stops() {
        let (repo, svc, _pay, d, b) = funded_with_dispatch().await;
        *d.refuse_assign.lock().unwrap() = Some("DRIVER_BUSY".into());

        let out = svc.accept_booking(b.id, b.carrier_id, with_driver(Uuid::new_v4())).await.unwrap();

        assert!(!out.dispatch_pending);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Accepted);
        assert_eq!(saved.dispatch_error.as_deref(), Some("DRIVER_BUSY"));
        assert!(saved.dispatched_at.is_none());
    }

    #[tokio::test]
    async fn accept_without_driver_calls_no_dispatch() {
        let (repo, svc, _pay, d, b) = funded_with_dispatch().await;

        let out = svc.accept_booking(b.id, b.carrier_id, AcceptBookingInput::default()).await.unwrap();

        assert!(!out.dispatch_pending);
        assert!(d.validates.lock().unwrap().is_empty());
        assert!(d.assigns.lock().unwrap().is_empty());
        assert_eq!(repo.booking(b.id).driver_id, None);
        let accepted = published(&svc, topics::MARKETPLACE_BOOKING_ACCEPTED);
        assert!(accepted[0]["driver_id"].is_null());
    }

    #[tokio::test]
    async fn accept_twice_does_not_assign_twice() {
        let (_repo, svc, pay, d, b) = funded_with_dispatch().await;
        let driver = Uuid::new_v4();
        svc.accept_booking(b.id, b.carrier_id, with_driver(driver)).await.unwrap();

        let err = svc.accept_booking(b.id, b.carrier_id, with_driver(driver)).await.unwrap_err();

        assert!(matches!(err, AppError::BusinessRule(_)), "{err:?}");
        assert_eq!(d.assigns.lock().unwrap().len(), 1);
        assert_eq!(pay.captures.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn assign_reporting_a_different_driver_records_the_actual_driver() {
        let (repo, svc, _pay, d, b) = funded_with_dispatch().await;
        let asked = Uuid::new_v4();
        let actual = Uuid::new_v4();
        *d.assign_reports_driver.lock().unwrap() = Some(actual);

        let out = svc.accept_booking(b.id, b.carrier_id, with_driver(asked)).await.unwrap();

        assert!(!out.dispatch_pending);
        let saved = repo.booking(b.id);
        assert_eq!(saved.driver_id, Some(actual), "carrier follows dispatch's truth");
        assert!(saved.dispatched_at.is_some());
        assert_eq!(out.booking.driver_id, Some(actual));
        let accepted = published(&svc, topics::MARKETPLACE_BOOKING_ACCEPTED);
        assert_eq!(accepted[0]["driver_id"], serde_json::json!(actual.to_string()));
    }

    #[tokio::test]
    async fn recording_a_dispatch_outcome_never_overwrites_a_concurrent_change() {
        let (repo, svc, _pay, d, b) = funded_with_dispatch().await;
        d.assign_down.store(true, std::sync::atomic::Ordering::SeqCst);
        let first = Uuid::new_v4();
        svc.accept_booking(b.id, b.carrier_id, with_driver(first)).await.unwrap();
        // The carrier moves the job to another driver; a stale outcome for the old one must lose.
        let second = Uuid::new_v4();
        assert!(repo.set_booking_driver(b.tenant_id, b.id, Some(second)).await.unwrap());
        let applied = repo
            .record_dispatch_outcome(b.tenant_id, b.id, first, first, Some(Uuid::new_v4()), Some(Utc::now()), None)
            .await.unwrap();
        assert!(!applied);
        let saved = repo.booking(b.id);
        assert_eq!(saved.driver_id, Some(second));
        assert!(saved.dispatched_at.is_none());
    }

    /// An accepted booking with a driver that dispatch has not taken.
    async fn pending_dispatch() -> (Arc<FakeRepo>, MarketplaceService, Arc<FakeDispatch>, MarketplaceBooking, Uuid) {
        let (repo, svc, _pay, d, b) = funded_with_dispatch().await;
        d.assign_down.store(true, std::sync::atomic::Ordering::SeqCst);
        let driver = Uuid::new_v4();
        svc.accept_booking(b.id, b.carrier_id, with_driver(driver)).await.unwrap();
        (repo, svc, d, b, driver)
    }

    #[tokio::test]
    async fn sweeper_retries_assign_and_stores_refusal() {
        let (repo, svc, d, b, driver) = pending_dispatch().await;
        let before = d.assigns.lock().unwrap().len();

        // Still down: retried, nothing stored.
        assert_eq!(svc.sweep_pending_dispatch().await.unwrap(), 0);
        assert_eq!(d.assigns.lock().unwrap().len(), before + 1);
        assert!(repo.booking(b.id).dispatch_error.is_none());

        // Dispatch now refuses: the code is stored, and the next tick leaves it alone.
        d.assign_down.store(false, std::sync::atomic::Ordering::SeqCst);
        *d.refuse_assign.lock().unwrap() = Some("DRIVER_INACTIVE".into());
        svc.sweep_pending_dispatch().await.unwrap();
        assert_eq!(repo.booking(b.id).dispatch_error.as_deref(), Some("DRIVER_INACTIVE"));
        let calls = d.assigns.lock().unwrap().len();
        svc.sweep_pending_dispatch().await.unwrap();
        assert_eq!(d.assigns.lock().unwrap().len(), calls, "a refusal is not retried");
        assert_eq!(repo.booking(b.id).driver_id, Some(driver));
    }

    #[tokio::test]
    async fn sweeper_assigns_once_dispatch_recovers() {
        let (repo, svc, d, b, _driver) = pending_dispatch().await;
        d.assign_down.store(false, std::sync::atomic::Ordering::SeqCst);

        assert_eq!(svc.sweep_pending_dispatch().await.unwrap(), 1);

        let saved = repo.booking(b.id);
        assert!(saved.dispatched_at.is_some());
        assert!(saved.dispatch_assignment_id.is_some());
        assert_eq!(svc.sweep_pending_dispatch().await.unwrap(), 0, "dispatched rows are not picked up");
    }

    #[tokio::test]
    async fn sweeper_marks_dispatch_unavailable_after_30_minutes() {
        let (repo, svc, d, b, _driver) = pending_dispatch().await;
        // Accepted 31 minutes ago.
        {
            let mut all = repo.bookings.lock().unwrap();
            let r = all.iter_mut().find(|x| x.id == b.id).unwrap();
            r.updated_at = Utc::now() - Duration::minutes(31);
        }

        svc.sweep_pending_dispatch().await.unwrap();
        assert_eq!(repo.booking(b.id).dispatch_error.as_deref(), Some("DISPATCH_UNAVAILABLE"));

        // Ruling 1: still retried, and a recovery clears the marker.
        d.assign_down.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(svc.sweep_pending_dispatch().await.unwrap(), 1);
        let saved = repo.booking(b.id);
        assert!(saved.dispatched_at.is_some());
        assert!(saved.dispatch_error.is_none());
    }

    #[tokio::test]
    async fn change_driver_revalidates_and_assigns() {
        let (repo, svc, d, b, _first) = pending_dispatch().await;
        d.assign_down.store(false, std::sync::atomic::Ordering::SeqCst);
        let second = Uuid::new_v4();

        let out = svc.change_driver(b.id, b.carrier_id, Some(second)).await.unwrap();

        assert!(!out.dispatch_pending);
        assert_eq!(d.validates.lock().unwrap().last().map(|v| v.4), Some(second));
        let saved = repo.booking(b.id);
        assert_eq!(saved.driver_id, Some(second));
        assert!(saved.dispatched_at.is_some());
    }

    #[tokio::test]
    async fn change_driver_with_a_refused_validate_changes_nothing() {
        let (repo, svc, d, b, first) = pending_dispatch().await;
        *d.refuse_validate.lock().unwrap() = Some("DRIVER_BUSY".into());

        let err = svc.change_driver(b.id, b.carrier_id, Some(Uuid::new_v4())).await.unwrap_err();

        assert!(matches!(err, AppError::Validation(ref c) if c == "DRIVER_BUSY"), "{err:?}");
        assert_eq!(repo.booking(b.id).driver_id, Some(first));
    }

    #[tokio::test]
    async fn change_driver_to_none_switches_to_outside_driver() {
        let (repo, svc, d, b, _first) = pending_dispatch().await;
        // Dispatch refused the driver: a stored refusal is what unlocks the switch.
        d.assign_down.store(false, std::sync::atomic::Ordering::SeqCst);
        *d.refuse_assign.lock().unwrap() = Some("DRIVER_INACTIVE".into());
        svc.sweep_pending_dispatch().await.unwrap();
        assert_eq!(repo.booking(b.id).dispatch_error.as_deref(), Some("DRIVER_INACTIVE"));
        let calls = d.assigns.lock().unwrap().len();

        let out = svc.change_driver(b.id, b.carrier_id, None).await.unwrap();

        assert!(!out.dispatch_pending);
        let saved = repo.booking(b.id);
        assert_eq!(saved.driver_id, None);
        assert!(saved.dispatch_error.is_none());
        assert_eq!(d.assigns.lock().unwrap().len(), calls, "nothing to assign");
        assert_eq!(svc.sweep_pending_dispatch().await.unwrap(), 0, "no driver, nothing to sweep");
    }

    #[tokio::test]
    async fn switching_to_outside_driver_requires_a_stored_refusal() {
        let (repo, svc, _d, b, first) = pending_dispatch().await;
        // No stored refusal (dispatch merely unreachable): refused with 409.
        let err = svc.change_driver(b.id, b.carrier_id, None).await.unwrap_err();
        assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
        assert_eq!(repo.booking(b.id).driver_id, Some(first));

        // 'DISPATCH_UNAVAILABLE' is not a refusal either.
        {
            let mut all = repo.bookings.lock().unwrap();
            all.iter_mut().find(|x| x.id == b.id).unwrap().dispatch_error = Some("DISPATCH_UNAVAILABLE".into());
        }
        let err = svc.change_driver(b.id, b.carrier_id, None).await.unwrap_err();
        assert!(matches!(err, AppError::Conflict(_)), "{err:?}");
        assert_eq!(repo.booking(b.id).driver_id, Some(first));
    }

    #[tokio::test]
    async fn change_driver_after_dispatch_is_refused() {
        let (repo, svc, _pay, _d, b) = funded_with_dispatch().await;
        svc.accept_booking(b.id, b.carrier_id, with_driver(Uuid::new_v4())).await.unwrap();
        assert!(repo.booking(b.id).dispatched_at.is_some());

        let err = svc.change_driver(b.id, b.carrier_id, Some(Uuid::new_v4())).await.unwrap_err();

        assert!(matches!(err, AppError::BusinessRule(_)), "{err:?}");
    }

    #[tokio::test]
    async fn change_driver_that_loses_the_race_is_a_conflict() {
        let (repo, svc, _d, b, first) = pending_dispatch().await;
        // The sweeper (or another request) dispatched it between our read and our write.
        {
            let mut all = repo.bookings.lock().unwrap();
            let r = all.iter_mut().find(|x| x.id == b.id).unwrap();
            r.status = BookingStatus::Cancelled;
        }
        let err = svc.change_driver(b.id, b.carrier_id, Some(Uuid::new_v4())).await.unwrap_err();
        assert!(matches!(err, AppError::BusinessRule(_)), "{err:?}");
        assert_eq!(repo.booking(b.id).driver_id, Some(first));
    }

    #[tokio::test]
    async fn accepting_captures_the_hold() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        svc.accept_booking(b.id, b.carrier_id, AcceptBookingInput::default()).await.unwrap();

        assert_eq!(pay.captures.lock().unwrap().as_slice(), &[b.payment_intent_id.unwrap()]);
        assert!(pay.voids.lock().unwrap().is_empty());
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Accepted);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Captured);
    }

    /// Capture before persisting the acceptance. A failed capture must leave
    /// the booking pending and retryable, not commit a carrier to a job whose
    /// money was never taken.
    #[tokio::test]
    async fn a_failed_capture_leaves_the_booking_unaccepted() {
        let pay = Arc::new(FakePayments { capture_fails: true, ..Default::default() });
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        svc.accept_booking(b.id, b.carrier_id, AcceptBookingInput::default()).await.expect_err("capture failed");

        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Pending, "must stay acceptable");
        assert_eq!(saved.payment_status, BookingPaymentStatus::Authorized, "hold is still open");
    }

    #[tokio::test]
    async fn rejecting_releases_the_hold() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        svc.reject_booking(b.id, b.carrier_id).await.unwrap();

        assert_eq!(pay.voids.lock().unwrap().as_slice(), &[b.payment_intent_id.unwrap()]);
        assert!(pay.captures.lock().unwrap().is_empty(), "a rejected booking must never be charged");
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Rejected);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Voided);
    }

    /// The money-safety-critical direction: a failed void must not record the
    /// rejection, because a rejected booking is one nothing would ever come
    /// back to release.
    #[tokio::test]
    async fn a_failed_void_leaves_the_booking_pending_so_it_is_retried() {
        let pay = Arc::new(FakePayments { void_fails: true, ..Default::default() });
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        svc.reject_booking(b.id, b.carrier_id).await.expect_err("void failed");

        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Pending);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Authorized);
    }

    /// The same gate `list_bookings` applies, enforced where it decides
    /// something: a carrier who learns an id must not be able to accept a
    /// booking the merchant never funded.
    #[tokio::test]
    async fn a_carrier_cannot_accept_an_unfunded_online_booking() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let svc = service(repo.clone(), Some(Arc::new(FakePayments::default())));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();

        let err = svc.accept_booking(placed.booking.id, l.carrier_id, AcceptBookingInput::default()).await.unwrap_err();
        assert!(matches!(err, AppError::NotFound { .. }), "got {err:?}");
        assert_eq!(repo.booking(placed.booking.id).status, BookingStatus::Pending);
    }

    // ── The response window ───────────────────────────────────────────────

    #[tokio::test]
    async fn a_booking_nobody_answered_in_time_is_voided_and_cancelled() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        // Wind the authorization back past the listing's 15-minute window.
        let mut aged = repo.booking(b.id);
        aged.payment_authorized_at = Some(Utc::now() - Duration::minutes(16));
        repo.save_booking(&aged).await.unwrap();

        assert_eq!(svc.sweep_expired_bookings().await.unwrap(), 1);

        assert_eq!(pay.voids.lock().unwrap().as_slice(), &[b.payment_intent_id.unwrap()]);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Cancelled);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Voided);
    }

    /// Still inside the window: nothing is touched. A sweep that voids early is
    /// a sweep that cancels bookings a carrier was about to accept.
    #[tokio::test]
    async fn a_booking_still_inside_its_window_is_left_alone() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        assert_eq!(svc.sweep_expired_bookings().await.unwrap(), 0);
        assert!(pay.voids.lock().unwrap().is_empty());
        assert_eq!(repo.booking(b.id).status, BookingStatus::Pending);
    }

    /// The window runs from the authorization, not from when the merchant hit
    /// Book: an online booking is not shown to the carrier at all until the
    /// hold lands, so counting from `created_at` would spend the carrier's
    /// whole window while they could not see it.
    #[test]
    fn the_window_counts_from_the_authorization_not_from_placement() {
        let l = listing(Uuid::new_v4());
        let mut b = MarketplaceBooking::place(
            &l, Uuid::new_v4(), Uuid::new_v4(), "AWB".into(), "N".into(), None,
            "p".into(), "d".into(), 100.0, None, 5.0, Utc::now(),
        ).with_online_payment();

        b.created_at = Utc::now() - Duration::minutes(60);
        assert!(b.response_window_expired(Utc::now()), "no authorization — falls back to created_at");

        b.payment_authorized_at = Some(Utc::now() - Duration::minutes(1));
        assert!(!b.response_window_expired(Utc::now()), "the clock restarts at the authorization");
    }

    /// A booking that already has an answer never expires, whatever the clock
    /// says -- otherwise the sweep would cancel accepted jobs.
    #[test]
    fn an_answered_booking_never_expires() {
        let l = listing(Uuid::new_v4());
        let mut b = MarketplaceBooking::place(
            &l, Uuid::new_v4(), Uuid::new_v4(), "AWB".into(), "N".into(), None,
            "p".into(), "d".into(), 100.0, None, 5.0, Utc::now(),
        );
        b.created_at = Utc::now() - Duration::days(3);
        b.accept(None).unwrap();
        assert!(!b.response_window_expired(Utc::now()));
    }

    // ── Merchant cancel ───────────────────────────────────────────────────

    #[test]
    fn cancel_by_consumer_works_from_pending_and_fails_once_accepted() {
        let l = listing(Uuid::new_v4());
        let mut b = MarketplaceBooking::place(
            &l, Uuid::new_v4(), Uuid::new_v4(), "AWB".into(), "N".into(), None,
            "p".into(), "d".into(), 100.0, None, 5.0, Utc::now(),
        );
        let mut accepted = b.clone();
        b.cancel_by_consumer().unwrap();
        assert_eq!(b.status, BookingStatus::Cancelled);

        accepted.accept(None).unwrap();
        accepted.cancel_by_consumer().expect_err("accepted cannot be cancelled");
        assert_eq!(accepted.status, BookingStatus::Accepted);
    }

    #[tokio::test]
    async fn merchant_cancel_voids_an_authorized_hold_then_cancels() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        let out = svc
            .cancel_booking_by_merchant(b.id, b.tenant_id, b.booked_by_user_id.unwrap())
            .await
            .unwrap();

        assert_eq!(out.status, BookingStatus::Cancelled);
        assert_eq!(pay.voids.lock().unwrap().as_slice(), &[b.payment_intent_id.unwrap()]);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Cancelled);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Voided);
    }

    #[tokio::test]
    async fn a_failed_void_keeps_the_booking_pending_on_merchant_cancel() {
        let pay = Arc::new(FakePayments { void_fails: true, ..Default::default() });
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        svc.cancel_booking_by_merchant(b.id, b.tenant_id, b.booked_by_user_id.unwrap())
            .await
            .expect_err("void failed");

        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Pending);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Authorized);
    }

    /// Nothing is held for an unpaid booking, so the void is skipped.
    #[tokio::test]
    async fn merchant_cancel_skips_the_void_when_nothing_is_authorized() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let pay = Arc::new(FakePayments::default());
        let svc = service(repo.clone(), Some(pay.clone()));
        let user = Uuid::new_v4();
        let placed = book(&svc, tenant, user, None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();
        assert_ne!(repo.booking(placed.booking.id).payment_status, BookingPaymentStatus::Authorized);

        svc.cancel_booking_by_merchant(placed.booking.id, tenant, user).await.unwrap();

        assert!(pay.voids.lock().unwrap().is_empty());
        assert_eq!(repo.booking(placed.booking.id).status, BookingStatus::Cancelled);
    }

    #[tokio::test]
    async fn merchant_cancel_of_someone_elses_booking_is_not_found() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        let other_user = svc
            .cancel_booking_by_merchant(b.id, b.tenant_id, Uuid::new_v4()).await.unwrap_err();
        let other_tenant = svc
            .cancel_booking_by_merchant(b.id, Uuid::new_v4(), b.booked_by_user_id.unwrap()).await.unwrap_err();
        let missing = svc
            .cancel_booking_by_merchant(Uuid::new_v4(), b.tenant_id, b.booked_by_user_id.unwrap()).await.unwrap_err();

        for e in [&other_user, &other_tenant, &missing] {
            assert!(matches!(e, AppError::NotFound { resource: "MarketplaceBooking", .. }), "got {e:?}");
        }
        assert!(pay.voids.lock().unwrap().is_empty());
        assert_eq!(repo.booking(b.id).status, BookingStatus::Pending);
    }

    #[tokio::test]
    async fn merchant_cannot_cancel_an_accepted_booking() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;
        svc.accept_booking(b.id, b.carrier_id, AcceptBookingInput::default()).await.unwrap();

        let err = svc
            .cancel_booking_by_merchant(b.id, b.tenant_id, b.booked_by_user_id.unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::BusinessRule(_)), "got {err:?}");
        assert_eq!(repo.booking(b.id).status, BookingStatus::Accepted);
    }

    // ── Compare-and-set: a lost race is a conflict, not a 500 ─────────────

    /// The carrier's accept lands inside the merchant's void-then-cancel.
    /// Without the status guard the cancel overwrote it (last writer wins).
    #[tokio::test]
    async fn a_cancel_that_loses_the_race_to_an_accept_is_a_conflict_and_changes_nothing() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;
        let r = repo.clone();
        *pay.during_call.lock().unwrap() = Some(Box::new(move || {
            let mut won = r.booking(b.id);
            won.accept(None).unwrap();
            won.payment_captured().unwrap();
            r.bookings.lock().unwrap().iter_mut().find(|x| x.id == b.id).into_iter().for_each(|x| *x = won.clone());
        }));

        let err = svc
            .cancel_booking_by_merchant(b.id, b.tenant_id, b.booked_by_user_id.unwrap())
            .await
            .unwrap_err();

        assert!(matches!(err, AppError::BusinessRule(_)), "got {err:?}");
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Accepted);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Captured);
    }

    /// The carrier's capture wins the provider claim, so the merchant's void is
    /// refused. That is a lost race (409), not a 500.
    #[tokio::test]
    async fn a_merchant_void_refused_because_the_capture_won_is_a_conflict() {
        let pay = Arc::new(FakePayments { void_fails: true, ..Default::default() });
        let (repo, svc, b) = funded_booking(pay.clone()).await;
        let r = repo.clone();
        *pay.during_call.lock().unwrap() = Some(Box::new(move || {
            let mut won = r.booking(b.id);
            won.accept(None).unwrap();
            won.payment_captured().unwrap();
            r.bookings.lock().unwrap().iter_mut().find(|x| x.id == b.id).into_iter().for_each(|x| *x = won.clone());
        }));

        let err = svc
            .cancel_booking_by_merchant(b.id, b.tenant_id, b.booked_by_user_id.unwrap())
            .await
            .unwrap_err();

        assert!(matches!(&err, AppError::BusinessRule(m) if m == CONFLICT_MESSAGE), "got {err:?}");
        assert_eq!(repo.booking(b.id).status, BookingStatus::Accepted);
    }

    /// A void that fails with the booking still pending is a real fault.
    #[tokio::test]
    async fn a_merchant_void_that_fails_on_a_still_pending_booking_stays_an_error() {
        let pay = Arc::new(FakePayments { void_fails: true, ..Default::default() });
        let (repo, svc, b) = funded_booking(pay.clone()).await;

        let err = svc
            .cancel_booking_by_merchant(b.id, b.tenant_id, b.booked_by_user_id.unwrap())
            .await
            .unwrap_err();

        assert!(!matches!(err, AppError::BusinessRule(_)), "got {err:?}");
        assert_eq!(repo.booking(b.id).status, BookingStatus::Pending);
    }

    #[tokio::test]
    async fn an_accept_that_loses_the_race_to_a_cancel_is_a_conflict_and_changes_nothing() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;
        let r = repo.clone();
        *pay.during_call.lock().unwrap() = Some(Box::new(move || {
            let mut won = r.booking(b.id);
            won.payment_voided().unwrap();
            won.cancel_by_consumer().unwrap();
            r.bookings.lock().unwrap().iter_mut().find(|x| x.id == b.id).into_iter().for_each(|x| *x = won.clone());
        }));

        let err = svc.accept_booking(b.id, b.carrier_id, AcceptBookingInput::default()).await.unwrap_err();

        assert!(matches!(err, AppError::BusinessRule(_)), "got {err:?}");
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Cancelled);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Voided);
    }

    #[tokio::test]
    async fn the_expiry_sweep_leaves_a_booking_it_lost_the_race_on() {
        let pay = Arc::new(FakePayments::default());
        let (repo, svc, b) = funded_booking(pay.clone()).await;
        let mut aged = repo.booking(b.id);
        aged.payment_authorized_at = Some(Utc::now() - Duration::minutes(16));
        repo.save_booking(&aged).await.unwrap();
        let r = repo.clone();
        *pay.during_call.lock().unwrap() = Some(Box::new(move || {
            let mut won = r.booking(b.id);
            won.accept(None).unwrap();
            won.payment_captured().unwrap();
            r.bookings.lock().unwrap().iter_mut().find(|x| x.id == b.id).into_iter().for_each(|x| *x = won.clone());
        }));

        assert_eq!(svc.sweep_expired_bookings().await.unwrap(), 0);
        assert_eq!(repo.booking(b.id).status, BookingStatus::Accepted);
    }

    // ── A hold that lands after the merchant cancelled ─────────────────────

    async fn cancelled_with_open_checkout() -> (Arc<FakeRepo>, Arc<FakePayments>, Uuid, Uuid) {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let pay = Arc::new(FakePayments::default());
        let svc = service(repo.clone(), Some(pay.clone()));
        let user = Uuid::new_v4();
        let placed = book(&svc, tenant, user, None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();
        svc.cancel_booking_by_merchant(placed.booking.id, tenant, user).await.unwrap();
        assert!(pay.voids.lock().unwrap().is_empty(), "nothing was held yet");
        (repo, pay, placed.booking.id, tenant)
    }

    #[tokio::test]
    async fn a_hold_landing_on_a_cancelled_booking_is_voided_not_authorized() {
        use crate::infrastructure::booking_payment_consumer::handle_authorized;
        let (repo, pay, booking_id, _) = cancelled_with_open_checkout().await;
        let intent = Uuid::new_v4();
        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        let dyn_pay: Arc<dyn BookingPayments> = pay.clone();

        handle_authorized(booking_id, intent, &dyn_repo, Some(&dyn_pay), None, &NO_WAIT).await.unwrap();

        assert_eq!(pay.voids.lock().unwrap().as_slice(), &[intent]);
        let saved = repo.booking(booking_id);
        assert_eq!(saved.status, BookingStatus::Cancelled);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Voided);

        // A redelivery is a no-op: no second void.
        handle_authorized(booking_id, intent, &dyn_repo, Some(&dyn_pay), None, &NO_WAIT).await.unwrap();
        assert_eq!(pay.voids.lock().unwrap().len(), 1);
    }

    /// Zero-length pauses, same attempt count as production (2 pauses = 3 tries).
    const NO_WAIT: [std::time::Duration; 2] = [std::time::Duration::ZERO; 2];

    #[tokio::test]
    async fn a_late_hold_void_that_fails_once_is_retried_and_recorded() {
        use crate::infrastructure::booking_payment_consumer::handle_authorized;
        let (repo, _, booking_id, _) = cancelled_with_open_checkout().await;
        let flaky = Arc::new(FakePayments::default());
        flaky.void_fail_first.store(1, std::sync::atomic::Ordering::SeqCst);
        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        let dyn_pay: Arc<dyn BookingPayments> = flaky.clone();
        let intent = Uuid::new_v4();

        handle_authorized(booking_id, intent, &dyn_repo, Some(&dyn_pay), None, &NO_WAIT).await.unwrap();

        assert_eq!(flaky.voids.lock().unwrap().as_slice(), &[intent, intent]);
        assert_eq!(repo.booking(booking_id).payment_status, BookingPaymentStatus::Voided);
    }

    /// A lost compare-and-set after the void must not void again: the provider
    /// would reject it and we would raise a false manual-release alarm.
    #[tokio::test]
    async fn a_cas_conflict_after_a_successful_late_hold_void_does_not_void_again() {
        use crate::infrastructure::booking_payment_consumer::handle_authorized;
        let (repo, pay, booking_id, _) = cancelled_with_open_checkout().await;
        repo.lose_transitions.store(1, std::sync::atomic::Ordering::SeqCst);
        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        let dyn_pay: Arc<dyn BookingPayments> = pay.clone();
        let intent = Uuid::new_v4();

        handle_authorized(booking_id, intent, &dyn_repo, Some(&dyn_pay), None, &NO_WAIT).await.unwrap();

        assert_eq!(pay.voids.lock().unwrap().as_slice(), &[intent], "exactly one provider void");
        assert_eq!(repo.booking(booking_id).payment_status, BookingPaymentStatus::Voided);
    }

    /// Money released, record never written: the error says reconcile, not
    /// manual release, and the provider was still only asked once.
    /// (The matching `error!` log is "... RECONCILE BOOKING"; the fakes cannot
    /// capture tracing output, so the distinct error text stands in for it.)
    #[tokio::test]
    async fn a_late_hold_voided_but_never_recorded_errors_as_reconcile_after_one_void() {
        use crate::infrastructure::booking_payment_consumer::handle_authorized;
        let (repo, pay, booking_id, _) = cancelled_with_open_checkout().await;
        repo.lose_transitions.store(99, std::sync::atomic::Ordering::SeqCst);
        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        let dyn_pay: Arc<dyn BookingPayments> = pay.clone();

        let err = handle_authorized(booking_id, Uuid::new_v4(), &dyn_repo, Some(&dyn_pay), None, &NO_WAIT)
            .await
            .unwrap_err()
            .to_string();

        assert_eq!(pay.voids.lock().unwrap().len(), 1, "exactly one provider void");
        assert!(err.contains("reconcile"), "got {err}");
        assert!(!err.contains("gateway"), "must not be the void-failed error: {err}");
        assert_eq!(repo.booking(booking_id).payment_status, BookingPaymentStatus::Pending);
    }

    /// One run of the handler gives the hold three attempts, and records
    /// nothing if they all fail.
    #[tokio::test]
    async fn a_late_hold_void_that_fails_all_three_attempts_errors_and_records_nothing() {
        use crate::infrastructure::booking_payment_consumer::handle_authorized;
        let (repo, _, booking_id, _) = cancelled_with_open_checkout().await;
        let failing = Arc::new(FakePayments { void_fails: true, ..Default::default() });
        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        let dyn_pay: Arc<dyn BookingPayments> = failing.clone();

        handle_authorized(booking_id, Uuid::new_v4(), &dyn_repo, Some(&dyn_pay), None, &NO_WAIT)
            .await
            .expect_err("void failed");

        assert_eq!(failing.voids.lock().unwrap().len(), 3);
        assert_eq!(repo.booking(booking_id).payment_status, BookingPaymentStatus::Pending);
    }

    /// The error text must carry both ids, since the consumer's only trace of a
    /// possibly-stranded hold is the log line built from it.
    #[tokio::test]
    async fn an_authorized_arm_error_carries_both_ids_for_a_cas_give_up() {
        use crate::infrastructure::booking_payment_consumer::handle_authorized;
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let pay = Arc::new(FakePayments::default());
        let svc = service(repo.clone(), Some(pay.clone()));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();
        repo.lose_transitions.store(99, std::sync::atomic::Ordering::SeqCst);
        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        let intent = Uuid::new_v4();

        let err = handle_authorized(placed.booking.id, intent, &dyn_repo, None, None, &NO_WAIT)
            .await
            .unwrap_err()
            .to_string();

        assert!(err.contains(&placed.booking.id.to_string()), "got {err}");
        assert!(err.contains(&intent.to_string()), "got {err}");
        assert!(err.contains("hold may be stranded"), "got {err}");
        assert!(err.contains("MANUAL RELEASE / RECONCILE"), "got {err}");
    }

    #[tokio::test]
    async fn an_authorized_arm_error_carries_both_ids_for_a_repo_error() {
        use crate::infrastructure::booking_payment_consumer::handle_authorized;
        let repo = Arc::new(FakeRepo::default());
        repo.fail_reads.store(true, std::sync::atomic::Ordering::SeqCst);
        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        let (booking_id, intent) = (Uuid::new_v4(), Uuid::new_v4());

        let err = handle_authorized(booking_id, intent, &dyn_repo, None, None, &NO_WAIT)
            .await
            .unwrap_err()
            .to_string();

        assert!(err.contains(&booking_id.to_string()), "got {err}");
        assert!(err.contains(&intent.to_string()), "got {err}");
        assert!(err.contains("hold may be stranded"), "got {err}");
        assert!(err.contains("connection reset"), "got {err}");
    }

    #[tokio::test]
    async fn a_hold_landing_on_a_pending_booking_is_still_authorized_without_a_void() {
        use crate::infrastructure::booking_payment_consumer::handle_authorized;
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let pay = Arc::new(FakePayments::default());
        let svc = service(repo.clone(), Some(pay.clone()));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Online))
            .await
            .unwrap();
        let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
        let dyn_pay: Arc<dyn BookingPayments> = pay.clone();

        handle_authorized(placed.booking.id, Uuid::new_v4(), &dyn_repo, Some(&dyn_pay), None, &NO_WAIT).await.unwrap();

        let saved = repo.booking(placed.booking.id);
        assert_eq!(saved.status, BookingStatus::Pending);
        assert_eq!(saved.payment_status, BookingPaymentStatus::Authorized);
        assert!(pay.voids.lock().unwrap().is_empty());
    }

    // ── Resuming an unfinished payment ────────────────────────────────────

    #[test]
    fn a_spent_checkout_page_is_never_offered_again() {
        let l = listing(Uuid::new_v4());
        let base = MarketplaceBooking::place(
            &l, Uuid::new_v4(), Uuid::new_v4(), "AWB".into(), "N".into(), None,
            "p".into(), "d".into(), 100.0, None, 5.0, Utc::now(),
        ).with_online_payment();

        for status in [
            BookingPaymentStatus::Authorized,
            BookingPaymentStatus::Captured,
            BookingPaymentStatus::Voided,
            BookingPaymentStatus::Failed,
        ] {
            let mut b = base.clone();
            b.payment_checkout_url = Some("https://ni.example/pay/x".into());
            b.payment_status = status;
            assert_eq!(
                b.resumable_checkout_url(), None,
                "{status:?} must not hand back a second chance to authorize",
            );
        }
    }

    #[test]
    fn an_invoice_booking_never_offers_a_checkout_page() {
        let l = listing(Uuid::new_v4());
        let mut b = MarketplaceBooking::place(
            &l, Uuid::new_v4(), Uuid::new_v4(), "AWB".into(), "N".into(), None,
            "p".into(), "d".into(), 100.0, None, 5.0, Utc::now(),
        );
        b.payment_checkout_url = Some("https://ni.example/pay/x".into());
        assert_eq!(b.resumable_checkout_url(), None);
    }

    // ── Driver-app completion events and portal deliver ───────────────────

    use logisticos_events::payloads::TaskCompleted;

    /// An accepted booking dispatched to a carrier driver.
    async fn dispatched_booking() -> (Arc<FakeRepo>, MarketplaceService, MarketplaceBooking, Uuid) {
        let (repo, svc, _pay, _d, b) = funded_with_dispatch().await;
        let driver = Uuid::new_v4();
        svc.accept_booking(b.id, b.carrier_id, with_driver(driver)).await.unwrap();
        let b = repo.booking(b.id);
        (repo, svc, b, driver)
    }

    fn task_event(b: &MarketplaceBooking, driver: Uuid, pop: Option<Uuid>, pod: Option<Uuid>) -> TaskCompleted {
        TaskCompleted {
            task_id: Uuid::new_v4(),
            driver_id: driver,
            shipment_id: b.shipment_id,
            tenant_id: b.tenant_id,
            pod_id: pod,
            pop_id: pop,
            completed_at: Utc::now() - Duration::minutes(5),
        }
    }

    #[tokio::test]
    async fn pickup_event_moves_accepted_to_in_transit() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        let pop = Uuid::new_v4();
        let ev = task_event(&b, driver, Some(pop), None);

        let out = svc.apply_driver_event(DriverEventKind::Pickup, &ev).await.unwrap();

        assert_eq!(out, DriverEventOutcome::Applied);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::InTransit);
        assert_eq!(saved.pop_id, Some(pop));
        assert_eq!(saved.picked_up_at, Some(ev.completed_at));
        let evs = published(&svc, topics::MARKETPLACE_PICKUP_RECORDED);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0]["source"], "driver_app");
    }

    #[tokio::test]
    async fn delivery_event_moves_in_transit_to_delivered() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        svc.apply_driver_event(DriverEventKind::Pickup, &task_event(&b, driver, Some(Uuid::new_v4()), None)).await.unwrap();
        let pod = Uuid::new_v4();
        let ev = task_event(&b, driver, None, Some(pod));

        let out = svc.apply_driver_event(DriverEventKind::Delivery, &ev).await.unwrap();

        assert_eq!(out, DriverEventOutcome::Applied);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Delivered);
        assert_eq!(saved.pod_id, Some(pod));
        assert_eq!(saved.delivered_at, Some(ev.completed_at));
        let evs = published(&svc, topics::MARKETPLACE_BOOKING_DELIVERED);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0]["source"], "driver_app");
        assert_eq!(evs[0]["pod_id"], serde_json::json!(pod.to_string()));
    }

    #[tokio::test]
    async fn delivery_before_pickup_event_still_delivers() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        let pod = Uuid::new_v4();
        let out = svc.apply_driver_event(DriverEventKind::Delivery, &task_event(&b, driver, None, Some(pod))).await.unwrap();
        assert_eq!(out, DriverEventOutcome::Applied);
        assert_eq!(repo.booking(b.id).status, BookingStatus::Delivered);

        // The pickup event arrives late: evidence only, status unchanged.
        let pop = Uuid::new_v4();
        let late = svc.apply_driver_event(DriverEventKind::Pickup, &task_event(&b, driver, Some(pop), None)).await.unwrap();
        assert_eq!(late, DriverEventOutcome::Evidence);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Delivered);
        assert_eq!(saved.pop_id, Some(pop));
        assert!(published(&svc, topics::MARKETPLACE_PICKUP_RECORDED).is_empty());
    }

    #[tokio::test]
    async fn unrelated_shipment_event_is_ignored() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        let mut ev = task_event(&b, driver, Some(Uuid::new_v4()), None);
        ev.shipment_id = Uuid::new_v4();
        let before = repo.booking(b.id);

        assert_eq!(svc.apply_driver_event(DriverEventKind::Pickup, &ev).await.unwrap(), DriverEventOutcome::NotMarketplace);
        assert_eq!(svc.apply_driver_event(DriverEventKind::Delivery, &ev).await.unwrap(), DriverEventOutcome::NotMarketplace);

        let after = repo.booking(b.id);
        assert_eq!(after.status, before.status);
        assert_eq!(after.updated_at, before.updated_at);
        assert!(published(&svc, topics::MARKETPLACE_PICKUP_RECORDED).is_empty());
        assert!(published(&svc, topics::MARKETPLACE_BOOKING_DELIVERED).is_empty());
    }

    #[tokio::test]
    async fn event_from_another_tenant_is_ignored() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        let mut ev = task_event(&b, driver, Some(Uuid::new_v4()), None);
        ev.tenant_id = Uuid::new_v4();

        assert_eq!(svc.apply_driver_event(DriverEventKind::Pickup, &ev).await.unwrap(), DriverEventOutcome::NotMarketplace);

        let after = repo.booking(b.id);
        assert_eq!(after.status, BookingStatus::Accepted);
        assert!(after.pop_id.is_none());
        assert!(published(&svc, topics::MARKETPLACE_PICKUP_RECORDED).is_empty());
    }

    #[tokio::test]
    async fn redelivered_delivery_is_a_noop() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        let ev = task_event(&b, driver, None, Some(Uuid::new_v4()));
        svc.apply_driver_event(DriverEventKind::Pickup, &task_event(&b, driver, Some(Uuid::new_v4()), None)).await.unwrap();
        svc.apply_driver_event(DriverEventKind::Delivery, &ev).await.unwrap();
        let before = repo.booking(b.id);

        let again = svc.apply_driver_event(DriverEventKind::Delivery, &ev).await.unwrap();

        assert_eq!(again, DriverEventOutcome::Noop);
        let after = repo.booking(b.id);
        assert_eq!(after.updated_at, before.updated_at);
        assert_eq!(after.delivered_at, before.delivered_at);
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_DELIVERED).len(), 1);
    }

    #[tokio::test]
    async fn delivery_while_disputed_is_kept_as_evidence() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        svc.apply_driver_event(DriverEventKind::Pickup, &task_event(&b, driver, Some(Uuid::new_v4()), None)).await.unwrap();
        let mut disputed = repo.booking(b.id);
        disputed.dispute(Uuid::new_v4(), "never arrived".into(), Utc::now(), 48).unwrap();
        repo.save_booking(&disputed).await.unwrap();
        let pod = Uuid::new_v4();
        let ev = task_event(&b, driver, None, Some(pod));

        let out = svc.apply_driver_event(DriverEventKind::Delivery, &ev).await.unwrap();

        assert_eq!(out, DriverEventOutcome::Evidence);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Disputed);
        assert_eq!(saved.pod_id, Some(pod));
        assert_eq!(saved.delivered_at, Some(ev.completed_at));
        assert!(published(&svc, topics::MARKETPLACE_BOOKING_DELIVERED).is_empty());
    }

    #[tokio::test]
    async fn delivery_after_cancelled_is_kept_as_evidence() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        let mut cancelled = repo.booking(b.id);
        cancelled.status = BookingStatus::Cancelled;
        repo.save_booking(&cancelled).await.unwrap();
        let pod = Uuid::new_v4();

        let out = svc.apply_driver_event(DriverEventKind::Delivery, &task_event(&b, driver, None, Some(pod))).await.unwrap();

        assert_eq!(out, DriverEventOutcome::Evidence);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Cancelled);
        assert_eq!(saved.pod_id, Some(pod));
    }

    #[tokio::test]
    async fn late_pickup_evidence_never_stamps_delivered_at() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        let mut cancelled = repo.booking(b.id);
        cancelled.status = BookingStatus::Cancelled;
        repo.save_booking(&cancelled).await.unwrap();
        let pop = Uuid::new_v4();

        let out = svc.apply_driver_event(DriverEventKind::Pickup, &task_event(&b, driver, Some(pop), None)).await.unwrap();

        assert_eq!(out, DriverEventOutcome::Evidence);
        let saved = repo.booking(b.id);
        assert_eq!(saved.pop_id, Some(pop));
        assert!(saved.delivered_at.is_none());
    }

    #[tokio::test]
    async fn a_lost_lifecycle_cas_is_an_error_so_the_event_is_retried() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        repo.lose_transitions.store(1, std::sync::atomic::Ordering::SeqCst);

        let r = svc.apply_driver_event(DriverEventKind::Pickup, &task_event(&b, driver, Some(Uuid::new_v4()), None)).await;

        assert!(r.is_err());
        assert_eq!(repo.booking(b.id).status, BookingStatus::Accepted);
        assert!(published(&svc, topics::MARKETPLACE_PICKUP_RECORDED).is_empty());
    }

    #[tokio::test]
    async fn a_lifecycle_transition_never_rewrites_dispatch_columns() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        let saves_before = repo.saves.load(std::sync::atomic::Ordering::SeqCst);
        svc.apply_driver_event(DriverEventKind::Pickup, &task_event(&b, driver, Some(Uuid::new_v4()), None)).await.unwrap();
        assert_eq!(repo.saves.load(std::sync::atomic::Ordering::SeqCst), saves_before, "no whole-row save");
        let saved = repo.booking(b.id);
        assert_eq!(saved.dispatch_assignment_id, b.dispatch_assignment_id);
        assert_eq!(saved.driver_id, Some(driver));
    }

    #[tokio::test]
    async fn portal_pickup_is_refused_with_a_driver() {
        let (repo, svc, b, _driver) = dispatched_booking().await;
        let err = svc
            .record_pickup(b.id, b.carrier_id, RecordPickupInput { picked_up_by: None, pickup_notes: None })
            .await
            .unwrap_err();
        assert!(matches!(&err, AppError::Conflict(m) if m == "DRIVER_ASSIGNED"), "{err:?}");
        assert_eq!(repo.booking(b.id).status, BookingStatus::Accepted);
    }

    #[tokio::test]
    async fn portal_pickup_without_a_driver_still_works_and_publishes_portal() {
        let (repo, svc, _pay, _d, b) = funded_with_dispatch().await;
        svc.accept_booking(b.id, b.carrier_id, AcceptBookingInput::default()).await.unwrap();
        let out = svc
            .record_pickup(b.id, b.carrier_id, RecordPickupInput { picked_up_by: Some("Ana".into()), pickup_notes: None })
            .await
            .unwrap();
        assert_eq!(out.status, BookingStatus::InTransit);
        assert_eq!(repo.booking(b.id).picked_up_by.as_deref(), Some("Ana"));
        assert_eq!(published(&svc, topics::MARKETPLACE_PICKUP_RECORDED)[0]["source"], "portal");
    }

    #[tokio::test]
    async fn portal_deliver_requires_in_transit_and_no_driver() {
        // Outside driver, not yet picked up: refused.
        let (repo, svc, _pay, _d, b) = funded_with_dispatch().await;
        svc.accept_booking(b.id, b.carrier_id, AcceptBookingInput::default()).await.unwrap();
        let input = || DeliverBookingInput { received_by: Some("  Maria ".into()), notes: Some("left at gate".into()) };
        let err = svc.deliver_by_portal(b.id, b.carrier_id, input()).await.unwrap_err();
        assert!(matches!(err, AppError::BusinessRule(_)), "{err:?}");

        // In transit, outside driver: delivered, source portal.
        svc.record_pickup(b.id, b.carrier_id, RecordPickupInput { picked_up_by: None, pickup_notes: None }).await.unwrap();
        let out = svc.deliver_by_portal(b.id, b.carrier_id, input()).await.unwrap();
        assert_eq!(out.status, BookingStatus::Delivered);
        let saved = repo.booking(b.id);
        assert_eq!(saved.delivered_by.as_deref(), Some("Maria"));
        assert_eq!(saved.delivery_notes.as_deref(), Some("left at gate"));
        assert!(saved.delivered_at.is_some());
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_DELIVERED)[0]["source"], "portal");

        // A driver's booking is refused even while in transit.
        let (repo2, svc2, b2, driver) = dispatched_booking().await;
        svc2.apply_driver_event(DriverEventKind::Pickup, &task_event(&b2, driver, None, None)).await.unwrap();
        let err = svc2.deliver_by_portal(b2.id, b2.carrier_id, input()).await.unwrap_err();
        assert!(matches!(&err, AppError::Conflict(m) if m == "DRIVER_ASSIGNED"), "{err:?}");
        assert_eq!(repo2.booking(b2.id).status, BookingStatus::InTransit);
    }

    #[tokio::test]
    async fn portal_deliver_bounds_text() {
        let (repo, svc, _pay, _d, b) = funded_with_dispatch().await;
        svc.accept_booking(b.id, b.carrier_id, AcceptBookingInput::default()).await.unwrap();
        svc.record_pickup(b.id, b.carrier_id, RecordPickupInput { picked_up_by: None, pickup_notes: None }).await.unwrap();

        let long_name = DeliverBookingInput { received_by: Some("x".repeat(201)), notes: None };
        let err = svc.deliver_by_portal(b.id, b.carrier_id, long_name).await.unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "{err:?}");
        let long_notes = DeliverBookingInput { received_by: None, notes: Some("x".repeat(1001)) };
        let err = svc.deliver_by_portal(b.id, b.carrier_id, long_notes).await.unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "{err:?}");
        assert_eq!(repo.booking(b.id).status, BookingStatus::InTransit);

        // Exactly at the bound is fine; blank counts as absent.
        let ok = DeliverBookingInput { received_by: Some("x".repeat(200)), notes: Some("   ".into()) };
        let out = svc.deliver_by_portal(b.id, b.carrier_id, ok).await.unwrap();
        assert_eq!(out.status, BookingStatus::Delivered);
        assert!(repo.booking(b.id).delivery_notes.is_none());
    }

    #[tokio::test]
    async fn portal_deliver_of_someone_elses_booking_is_not_found() {
        let (_repo, svc, _pay, _d, b) = funded_with_dispatch().await;
        let err = svc
            .deliver_by_portal(b.id, Uuid::new_v4(), DeliverBookingInput { received_by: None, notes: None })
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::NotFound { .. }), "{err:?}");
    }

    #[test]
    fn a_misspelled_driver_key_on_accept_is_a_validation_error_not_an_outside_driver() {
        let body = format!(r#"{{"driverId": "{}"}}"#, Uuid::new_v4());
        let err = parse_accept_body(body.as_bytes()).unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "{err:?}");
        // The right key, an empty body and an explicit null still work.
        let ok = parse_accept_body(format!(r#"{{"driver_id": "{}"}}"#, Uuid::new_v4()).as_bytes()).unwrap();
        assert!(ok.driver_id.is_some());
        assert!(parse_accept_body(b"").unwrap().driver_id.is_none());
        assert!(parse_accept_body(br#"{"driver_id": null}"#).unwrap().driver_id.is_none());
    }

    #[test]
    fn deliver_body_rejects_unknown_keys() {
        assert!(serde_json::from_str::<DeliverBookingInput>(r#"{"receivedBy": "x"}"#).is_err());
        assert!(serde_json::from_str::<DeliverBookingInput>(r#"{"received_by": "x"}"#).is_ok());
    }
    // ── Disputes and admin resolution ─────────────────────────────────────

    /// A delivered booking (driver app), ready to be disputed, with the
    /// carrier's email resolvable for event refs.
    async fn delivered_booking() -> (Arc<FakeRepo>, MarketplaceService, MarketplaceBooking, Arc<FakeDispatch>, Uuid) {
        let (repo, svc, _pay, d, b) = funded_with_dispatch().await;
        let driver = Uuid::new_v4();
        svc.accept_booking(b.id, b.carrier_id, with_driver(driver)).await.unwrap();
        let b = repo.booking(b.id);
        svc.apply_driver_event(DriverEventKind::Pickup, &task_event(&b, driver, Some(Uuid::new_v4()), None)).await.unwrap();
        svc.apply_driver_event(DriverEventKind::Delivery, &task_event(&b, driver, None, Some(Uuid::new_v4()))).await.unwrap();

        let carriers = Arc::new(crate::test_support::Carriers::default());
        let mut c = crate::domain::entities::Carrier::new(
            logisticos_types::TenantId::from_uuid(b.tenant_id), "Acme".into(), "ACME".into(), "ops@carrier.test".into(),
            crate::domain::entities::SlaCommitment { on_time_target_pct: 90.0, max_delivery_days: 2, penalty_per_breach: 100 },
        );
        c.id = crate::domain::entities::CarrierId::from_uuid(b.carrier_id);
        carriers.0.lock().unwrap().push(c);
        let svc = svc.with_carriers(carriers);
        (repo.clone(), svc, repo.booking(b.id), d, driver)
    }

    fn dispute_input(reason: &str) -> DisputeBookingInput { DisputeBookingInput { reason: reason.into() } }
    fn resolve_input(outcome: DisputeOutcome, notes: &str) -> ResolveDisputeInput {
        ResolveDisputeInput { outcome, resolution_notes: notes.into() }
    }

    async fn disputed_booking() -> (Arc<FakeRepo>, MarketplaceService, MarketplaceBooking, Arc<FakeDispatch>, Uuid) {
        let (repo, svc, b, d, driver) = delivered_booking().await;
        svc.dispute_booking(b.id, b.tenant_id, b.booked_by_user_id.unwrap(), dispute_input("box was empty")).await.unwrap();
        (repo.clone(), svc, repo.booking(b.id), d, driver)
    }

    #[tokio::test]
    async fn merchant_disputes_a_delivered_booking() {
        let (repo, svc, b, _d, _driver) = delivered_booking().await;
        let user = b.booked_by_user_id.unwrap();

        let out = svc.dispute_booking(b.id, b.tenant_id, user, dispute_input("  box was empty  ")).await.unwrap();

        assert_eq!(out.status, BookingStatus::Disputed);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Disputed);
        assert_eq!(saved.dispute_reason.as_deref(), Some("box was empty"));
        assert_eq!(saved.disputed_by, Some(user));
        assert!(saved.disputed_at.is_some());
        let evs = published(&svc, topics::MARKETPLACE_BOOKING_DISPUTED);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0]["reason"], "box was empty");
        assert_eq!(evs[0]["carrier_email"], "ops@carrier.test");
    }

    #[tokio::test]
    async fn dispute_by_another_user_is_not_found() {
        let (repo, svc, b, _d, _driver) = delivered_booking().await;
        let user = b.booked_by_user_id.unwrap();

        let other_user = svc.dispute_booking(b.id, b.tenant_id, Uuid::new_v4(), dispute_input("x")).await.unwrap_err();
        let other_tenant = svc.dispute_booking(b.id, Uuid::new_v4(), user, dispute_input("x")).await.unwrap_err();
        let missing = svc.dispute_booking(Uuid::new_v4(), b.tenant_id, user, dispute_input("x")).await.unwrap_err();

        for e in [other_user, other_tenant, missing] {
            assert!(matches!(e, AppError::NotFound { .. }), "{e:?}");
        }
        assert_eq!(repo.booking(b.id).status, BookingStatus::Delivered);
        assert!(published(&svc, topics::MARKETPLACE_BOOKING_DISPUTED).is_empty());
    }

    #[tokio::test]
    async fn dispute_reason_is_bounded() {
        let (repo, svc, b, _d, _driver) = delivered_booking().await;
        let user = b.booked_by_user_id.unwrap();
        for bad in ["".to_string(), "   \n ".to_string(), "x".repeat(1001)] {
            let e = svc.dispute_booking(b.id, b.tenant_id, user, DisputeBookingInput { reason: bad }).await.unwrap_err();
            assert!(matches!(e, AppError::Validation(_)), "{e:?}");
        }
        assert_eq!(repo.booking(b.id).status, BookingStatus::Delivered);
        // The bound is on the trimmed text, inclusive.
        let padded = format!("  {}  ", "x".repeat(1000));
        svc.dispute_booking(b.id, b.tenant_id, user, DisputeBookingInput { reason: padded }).await.unwrap();
    }

    #[tokio::test]
    async fn dispute_after_the_window_closes_is_refused() {
        let (repo, svc, b, _d, _driver) = delivered_booking().await;
        let svc = svc.with_dispute_window(1);
        let mut old = repo.booking(b.id);
        old.delivered_at = Some(Utc::now() - Duration::hours(2));
        repo.save_booking(&old).await.unwrap();

        let e = svc.dispute_booking(b.id, b.tenant_id, b.booked_by_user_id.unwrap(), dispute_input("late")).await.unwrap_err();

        assert!(matches!(e, AppError::Conflict(_)), "{e:?}");
        assert_eq!(repo.booking(b.id).status, BookingStatus::Delivered);
    }

    #[test]
    fn an_out_of_range_window_falls_back_to_the_default() {
        let repo = Arc::new(FakeRepo::default());
        for bad in [0, -5, 721, i64::MAX] {
            assert_eq!(service(repo.clone(), None).with_dispute_window(bad).dispute_window_hours, 48, "{bad}");
        }
        assert_eq!(service(repo.clone(), None).with_dispute_window(72).dispute_window_hours, 72);
    }

    #[tokio::test]
    async fn a_lost_dispute_cas_is_a_conflict_and_publishes_nothing() {
        let (repo, svc, b, _d, _driver) = delivered_booking().await;
        repo.lose_transitions.store(1, std::sync::atomic::Ordering::SeqCst);

        let e = svc.dispute_booking(b.id, b.tenant_id, b.booked_by_user_id.unwrap(), dispute_input("x")).await.unwrap_err();

        assert!(matches!(e, AppError::Conflict(_)), "{e:?}");
        assert_eq!(repo.booking(b.id).status, BookingStatus::Delivered);
        assert!(published(&svc, topics::MARKETPLACE_BOOKING_DISPUTED).is_empty());
    }

    #[tokio::test]
    async fn dispute_and_resolution_never_rewrite_the_whole_row() {
        let (repo, svc, b, _d, _driver) = delivered_booking().await;
        let saves = repo.saves.load(std::sync::atomic::Ordering::SeqCst);
        svc.dispute_booking(b.id, b.tenant_id, b.booked_by_user_id.unwrap(), dispute_input("x")).await.unwrap();
        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Delivered, "ok")).await.unwrap();
        assert_eq!(repo.saves.load(std::sync::atomic::Ordering::SeqCst), saves, "save_booking / transition_booking were used");
        let after = repo.booking(b.id);
        assert_eq!(after.driver_id, b.driver_id);
        assert_eq!(after.dispatch_assignment_id, b.dispatch_assignment_id);
        assert_eq!(after.payment_status, b.payment_status);
    }

    #[tokio::test]
    async fn admin_resolves_as_delivered() {
        let (repo, svc, b, d, _driver) = disputed_booking().await;
        let admin = Uuid::new_v4();
        let releases_before = d.releases.lock().unwrap().len();

        let out = svc.resolve_dispute(b.id, b.tenant_id, admin, resolve_input(DisputeOutcome::Delivered, "  POD checks out  ")).await.unwrap();

        assert_eq!(out.status, BookingStatus::Delivered);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Delivered);
        assert_eq!(saved.dispute_outcome, Some(DisputeOutcome::Delivered));
        assert_eq!(saved.dispute_resolution_notes.as_deref(), Some("POD checks out"));
        assert_eq!(saved.dispute_resolved_by, Some(admin));
        assert!(saved.dispute_resolved_at.is_some());
        let resolved = published(&svc, topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0]["outcome"], "delivered");
        assert_eq!(resolved[0]["refund_due"], false);
        assert_eq!(resolved[0]["carrier_email"], "ops@carrier.test");
        // The delivery itself now stands: delivered is published again, flagged.
        let delivered = published(&svc, topics::MARKETPLACE_BOOKING_DELIVERED);
        assert_eq!(delivered.len(), 2);
        assert_eq!(delivered[0]["via_dispute_resolution"], false);
        assert_eq!(delivered[1]["via_dispute_resolution"], true);
        assert_eq!(d.releases.lock().unwrap().len(), releases_before, "a delivered outcome does not release the hold");
    }

    #[tokio::test]
    async fn admin_resolves_as_cancelled_with_refund_due() {
        let (repo, svc, b, _d, _driver) = disputed_booking().await;

        let out = svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Cancelled, "never arrived")).await.unwrap();

        assert_eq!(out.status, BookingStatus::Cancelled);
        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Cancelled);
        assert_eq!(saved.dispute_outcome, Some(DisputeOutcome::Cancelled));
        let resolved = published(&svc, topics::MARKETPLACE_BOOKING_DISPUTE_RESOLVED);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0]["outcome"], "cancelled");
        assert_eq!(resolved[0]["refund_due"], true);
        assert_eq!(published(&svc, topics::MARKETPLACE_BOOKING_DELIVERED).len(), 1, "only the original delivery");
    }

    #[tokio::test]
    async fn resolving_as_cancelled_keeps_the_hold() {
        let (repo, svc, b, d, _driver) = disputed_booking().await;
        assert!(repo.booking(b.id).hold_placed_at.is_some());
        let before = d.releases.lock().unwrap().len();

        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Cancelled, "never arrived")).await.unwrap();

        assert_eq!(d.releases.lock().unwrap().len(), before, "no release call");
        assert!(repo.booking(b.id).hold_released_at.is_none());
    }

    #[tokio::test]
    async fn admin_releases_a_dispute_cancelled_bookings_hold() {
        let (repo, svc, b, d, _driver) = disputed_booking().await;
        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Cancelled, "never arrived")).await.unwrap();
        let before = d.releases.lock().unwrap().len();

        let out = svc.release_hold_admin(b.id, b.tenant_id).await.unwrap();

        assert!(out.hold_released_at.is_some());
        assert!(repo.booking(b.id).hold_released_at.is_some());
        assert_eq!(d.ended_releases.lock().unwrap().len(), 1);
        assert_eq!(d.releases.lock().unwrap().len(), before, "the plain release leaves a dispatched row stuck");
        // A second press is a conflict, not a second dispatch call.
        let again = svc.release_hold_admin(b.id, b.tenant_id).await.unwrap_err();
        assert!(matches!(again, AppError::Conflict(_)), "{again:?}");
        assert_eq!(d.ended_releases.lock().unwrap().len(), 1);
        assert_eq!(d.releases.lock().unwrap().len(), before);
    }

    #[tokio::test]
    async fn admin_release_refuses_a_booking_that_is_not_terminal() {
        let (repo, svc, b, d, _driver) = disputed_booking().await;
        let before = d.releases.lock().unwrap().len();
        // Still disputed.
        let e = svc.release_hold_admin(b.id, b.tenant_id).await.unwrap_err();
        assert!(matches!(e, AppError::Conflict(_)), "{e:?}");
        // Delivered-by-resolution is not cancelled either.
        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Delivered, "ok")).await.unwrap();
        let e = svc.release_hold_admin(b.id, b.tenant_id).await.unwrap_err();
        assert!(matches!(e, AppError::Conflict(_)), "{e:?}");
        assert_eq!(d.releases.lock().unwrap().len(), before);
        assert!(d.ended_releases.lock().unwrap().is_empty());
        assert!(repo.booking(b.id).hold_released_at.is_none());
    }

    #[tokio::test]
    async fn admin_release_for_another_tenant_is_not_found() {
        let (repo, svc, b, _d, _driver) = disputed_booking().await;
        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Cancelled, "x1")).await.unwrap();
        let e = svc.release_hold_admin(b.id, Uuid::new_v4()).await.unwrap_err();
        assert!(matches!(e, AppError::NotFound { .. }), "{e:?}");
        let e = svc.release_hold_admin(Uuid::new_v4(), b.tenant_id).await.unwrap_err();
        assert!(matches!(e, AppError::NotFound { .. }), "{e:?}");
        assert!(repo.booking(b.id).hold_released_at.is_none());
    }

    #[tokio::test]
    async fn admin_release_with_dispatch_down_is_unavailable_and_records_nothing() {
        let (repo, svc, b, d, _driver) = disputed_booking().await;
        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Cancelled, "x1")).await.unwrap();
        d.release_fail_first.store(1, std::sync::atomic::Ordering::SeqCst);
        let e = svc.release_hold_admin(b.id, b.tenant_id).await.unwrap_err();
        assert!(matches!(e, AppError::ServiceUnavailable(_)), "{e:?}");
        assert!(repo.booking(b.id).hold_released_at.is_none());
    }

    #[tokio::test]
    async fn admin_release_with_an_active_driver_is_a_conflict_and_records_nothing() {
        let (repo, svc, b, d, _driver) = disputed_booking().await;
        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Cancelled, "x1")).await.unwrap();
        *d.refuse_ended.lock().unwrap() = Some("DRIVER_ACTIVE".into());
        let e = svc.release_hold_admin(b.id, b.tenant_id).await.unwrap_err();
        assert!(matches!(e, AppError::Conflict(_)), "{e:?}");
        assert!(e.to_string().contains("DRIVER_ACTIVE"), "{e}");
        assert!(repo.booking(b.id).hold_released_at.is_none());
    }

    #[tokio::test]
    async fn the_release_sweeper_skips_dispute_cancelled_bookings() {
        let (repo, svc, b, d, _driver) = disputed_booking().await;
        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Cancelled, "never arrived")).await.unwrap();
        let before = d.releases.lock().unwrap().len();

        let released = svc.sweep_hold_releases().await.unwrap();

        assert_eq!(released, 0);
        assert_eq!(d.releases.lock().unwrap().len(), before);
        assert!(repo.booking(b.id).hold_released_at.is_none());
    }

    #[tokio::test]
    async fn dispute_from_in_transit_then_resolve_delivered_fills_delivered_at() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        svc.apply_driver_event(DriverEventKind::Pickup, &task_event(&b, driver, Some(Uuid::new_v4()), None)).await.unwrap();
        let in_transit = repo.booking(b.id);
        assert_eq!(in_transit.status, BookingStatus::InTransit);
        assert!(in_transit.delivered_at.is_none());

        svc.dispute_booking(b.id, b.tenant_id, b.booked_by_user_id.unwrap(), dispute_input("driver unreachable")).await.unwrap();
        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Delivered, "confirmed by call")).await.unwrap();

        let saved = repo.booking(b.id);
        assert_eq!(saved.status, BookingStatus::Delivered);
        assert!(saved.delivered_at.is_some());
    }

    #[tokio::test]
    async fn resolve_for_another_tenant_is_not_found() {
        let (repo, svc, b, _d, _driver) = disputed_booking().await;
        let e = svc.resolve_dispute(b.id, Uuid::new_v4(), Uuid::new_v4(), resolve_input(DisputeOutcome::Delivered, "x")).await.unwrap_err();
        assert!(matches!(e, AppError::NotFound { .. }), "{e:?}");
        let e = svc.resolve_dispute(Uuid::new_v4(), b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Delivered, "x")).await.unwrap_err();
        assert!(matches!(e, AppError::NotFound { .. }), "{e:?}");
        assert_eq!(repo.booking(b.id).status, BookingStatus::Disputed);
    }

    #[tokio::test]
    async fn resolution_notes_are_bounded_and_only_a_disputed_booking_resolves() {
        let (repo, svc, b, _d, _driver) = disputed_booking().await;
        for bad in ["".to_string(), "  ".to_string(), "x".repeat(2001)] {
            let e = svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), ResolveDisputeInput { outcome: DisputeOutcome::Delivered, resolution_notes: bad }).await.unwrap_err();
            assert!(matches!(e, AppError::Validation(_)), "{e:?}");
        }
        assert_eq!(repo.booking(b.id).status, BookingStatus::Disputed);

        svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Delivered, "ok")).await.unwrap();
        let again = svc.resolve_dispute(b.id, b.tenant_id, Uuid::new_v4(), resolve_input(DisputeOutcome::Cancelled, "changed my mind")).await.unwrap_err();
        assert!(matches!(again, AppError::Conflict(_)), "{again:?}");
        let redispute = svc.dispute_booking(b.id, b.tenant_id, b.booked_by_user_id.unwrap(), dispute_input("again")).await.unwrap_err();
        assert!(matches!(redispute, AppError::Conflict(_)), "{redispute:?}");
    }

    #[test]
    fn dispute_bodies_reject_unknown_keys_and_unknown_outcomes() {
        assert!(serde_json::from_str::<DisputeBookingInput>(r#"{"reason":"x","extra":1}"#).is_err());
        assert!(serde_json::from_str::<DisputeBookingInput>(r#"{"reason":"x"}"#).is_ok());
        assert!(serde_json::from_str::<ResolveDisputeInput>(r#"{"outcome":"delivered","resolution_notes":"x","extra":1}"#).is_err());
        assert!(serde_json::from_str::<ResolveDisputeInput>(r#"{"outcome":"refunded","resolution_notes":"x"}"#).is_err());
        let ok: ResolveDisputeInput = serde_json::from_str(r#"{"outcome":"cancelled","resolution_notes":"x"}"#).unwrap();
        assert_eq!(ok.outcome, DisputeOutcome::Cancelled);
    }

    #[tokio::test]
    async fn event_from_another_driver_is_ignored() {
        let (repo, svc, b, driver) = dispatched_booking().await;
        let stranger = Uuid::new_v4();
        let before = repo.booking(b.id);

        // Applied path.
        let pickup = task_event(&b, stranger, Some(Uuid::new_v4()), None);
        assert_eq!(svc.apply_driver_event(DriverEventKind::Pickup, &pickup).await.unwrap(), DriverEventOutcome::NotMarketplace);
        let delivery = task_event(&b, stranger, None, Some(Uuid::new_v4()));
        assert_eq!(svc.apply_driver_event(DriverEventKind::Delivery, &delivery).await.unwrap(), DriverEventOutcome::NotMarketplace);
        let after = repo.booking(b.id);
        assert_eq!(after.status, BookingStatus::Accepted);
        assert_eq!(after.updated_at, before.updated_at);
        assert!(after.pop_id.is_none() && after.pod_id.is_none());

        // Evidence path: a cancelled booking whose shipment went to someone else.
        let mut cancelled = repo.booking(b.id);
        cancelled.status = BookingStatus::Cancelled;
        repo.save_booking(&cancelled).await.unwrap();
        assert_eq!(svc.apply_driver_event(DriverEventKind::Delivery, &delivery).await.unwrap(), DriverEventOutcome::NotMarketplace);
        let after = repo.booking(b.id);
        assert!(after.pod_id.is_none() && after.delivered_at.is_none());

        // The booking's own driver still lands.
        let own = task_event(&b, driver, None, Some(Uuid::new_v4()));
        assert_eq!(svc.apply_driver_event(DriverEventKind::Delivery, &own).await.unwrap(), DriverEventOutcome::Evidence);
        assert!(published(&svc, topics::MARKETPLACE_PICKUP_RECORDED).is_empty());
        assert!(published(&svc, topics::MARKETPLACE_BOOKING_DELIVERED).is_empty());
    }

    // ── Operator cancel of an accepted booking ────────────────────────────

    struct Accepted {
        repo:    Arc<FakeRepo>,
        d:       Arc<FakeDispatch>,
        pay:     Arc<FakePayments>,
        svc:     MarketplaceService,
        booking: MarketplaceBooking,
    }

    /// An accepted outside-driver booking with its shipment held.
    async fn accepted(method: BookingPaymentMethod) -> Accepted {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let d = Arc::new(FakeDispatch::default());
        let pay = Arc::new(FakePayments::default());
        let svc = service_d(repo.clone(), Some(pay.clone()), Some(d.clone()));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, method)).await.unwrap();
        if method == BookingPaymentMethod::Online {
            let dyn_repo: Arc<dyn MarketplaceRepository> = repo.clone();
            crate::infrastructure::booking_payment_consumer::handle_authorized(
                placed.booking.id, Uuid::new_v4(), &dyn_repo, None, None, &[],
            ).await.unwrap();
        }
        svc.accept_booking(placed.booking.id, l.carrier_id, AcceptBookingInput::default()).await.unwrap();
        let booking = repo.booking(placed.booking.id);
        Accepted { repo, d, pay, svc, booking }
    }

    impl Accepted {
        async fn cancel(&self) -> AppResult<(MarketplaceBooking, bool)> {
            self.svc
                .admin_cancel_booking(
                    self.booking.id, self.booking.tenant_id, Uuid::new_v4(),
                    AdminCancelBookingInput { reason: "  truck broke down  ".into() },
                )
                .await
                .map(|c| (c.booking, c.shipment_released))
        }

        fn assert_untouched(&self) {
            let now = self.repo.booking(self.booking.id);
            assert_eq!(now.status, self.booking.status);
            assert_eq!(now.payment_status, self.booking.payment_status);
            assert!(now.admin_cancelled_at.is_none() && !now.refund_due);
            assert!(published(&self.svc, topics::MARKETPLACE_BOOKING_CANCELLED).is_empty(), "no event");
            assert!(self.d.ended_releases.lock().unwrap().is_empty(), "no release");
            assert!(self.d.releases.lock().unwrap().is_empty(), "no release");
        }
    }

    #[tokio::test]
    async fn an_operator_cancel_of_a_captured_booking_flags_a_refund_and_frees_the_shipment() {
        let a = accepted(BookingPaymentMethod::Online).await;
        assert_eq!(a.booking.payment_status, BookingPaymentStatus::Captured);

        let (b, released) = a.cancel().await.unwrap();

        assert!(released);
        assert_eq!(b.status, BookingStatus::Cancelled);
        let stored = a.repo.booking(b.id);
        assert_eq!(stored.status, BookingStatus::Cancelled);
        assert_eq!(stored.payment_status, BookingPaymentStatus::Captured, "no money moves");
        assert!(stored.refund_due);
        assert_eq!(stored.admin_cancel_reason.as_deref(), Some("truck broke down"));
        assert!(stored.admin_cancelled_at.is_some() && stored.admin_cancelled_by.is_some());
        assert!(stored.hold_released_at.is_some());
        assert!(a.pay.voids.lock().unwrap().is_empty());
        assert_eq!(a.d.can_ends.lock().unwrap().len(), 1);
        assert_eq!(
            a.d.ended_releases.lock().unwrap().as_slice(),
            &[(b.tenant_id, b.shipment_id, b.id)]
        );
        let ev = published(&a.svc, topics::MARKETPLACE_BOOKING_CANCELLED);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["reason"], "operator");
        assert_eq!(ev[0]["refund_due"], true);
        assert_eq!(ev[0]["reason_text"], "truck broke down");
        let json = serde_json::to_value(&stored).unwrap();
        assert!(json.get("admin_cancelled_by").is_none(), "the operator's id is not shown to carriers or merchants");
        assert_eq!(json["refund_due"], true);
    }

    #[tokio::test]
    async fn an_operator_cancel_of_an_invoice_booking_owes_no_refund() {
        let a = accepted(BookingPaymentMethod::Invoice).await;
        let (b, released) = a.cancel().await.unwrap();
        assert!(released);
        assert!(!b.refund_due && !a.repo.booking(b.id).refund_due);
        assert_eq!(published(&a.svc, topics::MARKETPLACE_BOOKING_CANCELLED)[0]["refund_due"], false);
    }

    #[tokio::test]
    async fn an_operator_can_only_cancel_an_accepted_booking() {
        for (status, hint) in [
            (BookingStatus::Pending, "decline"),
            (BookingStatus::InTransit, "dispute"),
            (BookingStatus::Delivered, "dispute"),
            (BookingStatus::Disputed, "resolve"),
            (BookingStatus::Cancelled, "cancelled"),
            (BookingStatus::Rejected, "rejected"),
        ] {
            let mut a = accepted(BookingPaymentMethod::Invoice).await;
            a.booking.status = status.clone();
            a.repo.save_booking(&a.booking).await.unwrap();
            match a.cancel().await {
                Err(AppError::Conflict(m)) => assert!(m.contains(hint), "{status:?}: {m}"),
                other => panic!("{status:?}: {other:?}"),
            }
            a.assert_untouched();
            assert!(a.d.can_ends.lock().unwrap().is_empty(), "dispatch is not asked");
        }
    }

    #[tokio::test]
    async fn an_operator_cancel_in_another_tenant_reads_as_missing() {
        let a = accepted(BookingPaymentMethod::Invoice).await;
        let r = a.svc.admin_cancel_booking(
            a.booking.id, Uuid::new_v4(), Uuid::new_v4(), AdminCancelBookingInput { reason: "x".into() },
        ).await;
        assert!(matches!(r, Err(AppError::NotFound { .. })), "{r:?}");
        a.assert_untouched();
    }

    #[tokio::test]
    async fn an_operator_cancel_needs_a_reason() {
        let a = accepted(BookingPaymentMethod::Invoice).await;
        for reason in ["   ".to_string(), "x".repeat(1001)] {
            let r = a.svc.admin_cancel_booking(
                a.booking.id, a.booking.tenant_id, Uuid::new_v4(), AdminCancelBookingInput { reason },
            ).await;
            assert!(matches!(r, Err(AppError::Validation(_))), "{r:?}");
        }
        a.assert_untouched();
    }

    #[tokio::test]
    async fn dispatch_refusals_stop_the_cancel_before_anything_is_written() {
        for (code, hint) in [("DRIVER_ACTIVE", "driver's job first"), ("ALREADY_COLLECTED", "collected")] {
            let a = accepted(BookingPaymentMethod::Online).await;
            *a.d.refuse_can_end.lock().unwrap() = Some(code.into());
            match a.cancel().await {
                Err(AppError::Conflict(m)) => assert!(m.contains(hint), "{code}: {m}"),
                other => panic!("{code}: {other:?}"),
            }
            a.assert_untouched();
        }
    }

    #[tokio::test]
    async fn an_operator_never_cancels_blind() {
        let a = accepted(BookingPaymentMethod::Online).await;
        a.d.can_end_down.store(true, std::sync::atomic::Ordering::SeqCst);
        let r = a.cancel().await;
        assert!(matches!(r, Err(AppError::ServiceUnavailable(_))), "{r:?}");
        a.assert_untouched();

        let svc = service_d(a.repo.clone(), None, None);
        let r = svc.admin_cancel_booking(
            a.booking.id, a.booking.tenant_id, Uuid::new_v4(), AdminCancelBookingInput { reason: "x".into() },
        ).await;
        assert!(matches!(r, Err(AppError::ServiceUnavailable(_))), "{r:?}");
        a.assert_untouched();
    }

    #[tokio::test]
    async fn a_lost_operator_cancel_publishes_and_releases_nothing() {
        let a = accepted(BookingPaymentMethod::Online).await;
        a.repo.lose_transitions.store(1, std::sync::atomic::Ordering::SeqCst);
        assert!(matches!(a.cancel().await, Err(AppError::Conflict(_))));
        a.assert_untouched();
    }

    #[tokio::test]
    async fn a_failed_release_leaves_the_booking_cancelled_for_the_button_not_the_sweeper() {
        let a = accepted(BookingPaymentMethod::Online).await;
        a.d.release_fail_first.store(1, std::sync::atomic::Ordering::SeqCst);

        let (b, released) = a.cancel().await.unwrap();

        assert!(!released);
        assert_eq!(a.repo.booking(b.id).status, BookingStatus::Cancelled);
        assert!(a.repo.booking(b.id).hold_released_at.is_none());
        // The sweeper's plain release is a no-op on a dispatched row and would
        // record a release that never happened.
        assert_eq!(a.svc.sweep_hold_releases().await.unwrap(), 0);
        assert!(a.d.releases.lock().unwrap().is_empty());

        a.svc.release_hold_admin(b.id, b.tenant_id).await.unwrap();
        assert!(a.repo.booking(b.id).hold_released_at.is_some());
    }

    #[tokio::test]
    async fn an_authorized_hold_is_voided_and_owes_no_refund() {
        let mut a = accepted(BookingPaymentMethod::Online).await;
        a.booking.payment_status = BookingPaymentStatus::Authorized;
        a.repo.save_booking(&a.booking).await.unwrap();
        let (b, _) = a.cancel().await.unwrap();
        assert_eq!(a.pay.voids.lock().unwrap().len(), 1);
        let stored = a.repo.booking(b.id);
        assert_eq!(stored.payment_status, BookingPaymentStatus::Voided);
        assert!(!stored.refund_due);
    }

    #[tokio::test]
    async fn a_hold_that_cannot_be_voided_or_a_payment_in_flight_refuses_the_cancel() {
        for payment in [BookingPaymentStatus::Authorized, BookingPaymentStatus::Pending] {
            let tenant_fixture = accepted(BookingPaymentMethod::Online).await;
            let mut a = tenant_fixture;
            a.booking.payment_status = payment;
            a.repo.save_booking(&a.booking).await.unwrap();
            let failing = Arc::new(FakePayments { void_fails: true, ..Default::default() });
            a.svc = service_d(a.repo.clone(), Some(failing), Some(a.d.clone()));
            let r = a.cancel().await;
            assert!(matches!(r, Err(AppError::Conflict(_))), "{payment:?}: {r:?}");
            a.assert_untouched();
        }
    }

    #[tokio::test]
    async fn a_later_payment_event_does_not_change_a_cancelled_booking() {
        let a = accepted(BookingPaymentMethod::Online).await;
        let (b, _) = a.cancel().await.unwrap();
        let dyn_repo: Arc<dyn MarketplaceRepository> = a.repo.clone();
        let pay: Arc<dyn BookingPayments> = a.pay.clone();
        crate::infrastructure::booking_payment_consumer::handle_authorized(
            b.id, Uuid::new_v4(), &dyn_repo, Some(&pay), None, &[],
        ).await.unwrap();
        crate::infrastructure::booking_payment_consumer::handle_failed(b.id, "late", &dyn_repo, None)
            .await.unwrap();
        let stored = a.repo.booking(b.id);
        assert_eq!(stored.payment_status, BookingPaymentStatus::Captured);
        assert_eq!(stored.status, BookingStatus::Cancelled);
        assert!(stored.refund_due);
        assert!(a.pay.voids.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_cancel_waits_out_an_assign_that_may_still_be_running() {
        let tenant = Uuid::new_v4();
        let l = listing(tenant);
        let repo = FakeRepo::with_listing(l.clone());
        let d = Arc::new(FakeDispatch::default());
        d.assign_down.store(true, std::sync::atomic::Ordering::SeqCst);
        let svc = service_d(repo.clone(), None, Some(d.clone()));
        let placed = book(&svc, tenant, Uuid::new_v4(), None, cmd(l.id, BookingPaymentMethod::Invoice))
            .await.unwrap();
        let accept = AcceptBookingInput { driver_id: Some(Uuid::new_v4()) };
        svc.accept_booking(placed.booking.id, l.carrier_id, accept).await.unwrap();
        let cancel = || svc.admin_cancel_booking(
            placed.booking.id, tenant, Uuid::new_v4(), AdminCancelBookingInput { reason: "x".into() },
        );

        assert!(matches!(cancel().await, Err(AppError::Conflict(_))), "the lost answer may still land");
        assert_eq!(repo.booking(placed.booking.id).status, BookingStatus::Accepted);

        repo.age_dispatch_attempts();
        cancel().await.expect("the attempt can no longer be running");
    }

    #[tokio::test]
    async fn neither_the_sweeper_nor_a_stale_dispatch_assigns_a_cancelled_booking() {
        let mut a = accepted(BookingPaymentMethod::Invoice).await;
        a.booking.driver_id = Some(Uuid::new_v4());
        a.repo.save_booking(&a.booking).await.unwrap();
        let mut stale = a.booking.clone();

        a.cancel().await.unwrap();
        assert_eq!(a.svc.sweep_pending_dispatch().await.unwrap(), 0);
        // The copy an in-flight accept or sweeper tick read before the cancel.
        assert!(!a.svc.dispatch_booking(&mut stale).await);
        assert!(a.d.assigns.lock().unwrap().is_empty());
        assert!(stale.dispatched_at.is_none());
    }

    #[tokio::test]
    async fn the_sweeper_claims_before_it_assigns() {
        let mut a = accepted(BookingPaymentMethod::Invoice).await;
        a.booking.driver_id = Some(Uuid::new_v4());
        a.repo.save_booking(&a.booking).await.unwrap();
        a.d.assign_down.store(true, std::sync::atomic::Ordering::SeqCst);
        a.svc.sweep_pending_dispatch().await.unwrap();
        assert_eq!(a.d.assigns.lock().unwrap().len(), 1);
        assert!(matches!(a.cancel().await, Err(AppError::Conflict(_))));
    }
}
