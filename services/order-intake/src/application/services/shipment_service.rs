//! ShipmentService — orchestrates order intake business logic.

use std::sync::Arc;
use chrono::Utc;
use logisticos_events::{Event, payloads::{AwbIssued, ShipmentCreated}, topics};
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{
    awb::ServiceCode,
    local_day::day_start,
    ShipmentId, MerchantId, CustomerId, Money, Currency, ShipmentStatus, TenantId,
};
use crate::domain::value_objects::cancel_authority::{may_act_on, ActingAs};
use crate::infrastructure::http::CloseOutcome;
use crate::domain::value_objects::cancellation_policy::{quote_cancellation, quote_collected, CancelTier, CancellationPolicy};

/// Refuse a by-id action the caller has no authority over.
///
/// A refusal is a 404, not a 403, so a caller cannot probe which shipment ids
/// exist in another tenant. `Unset` is a programming error, not a caller error.
pub(crate) fn authorize_shipment(acting_as: &ActingAs, shipment: &Shipment) -> AppResult<()> {
    let permitted = match acting_as {
        ActingAs::Unset => {
            return Err(AppError::Internal(anyhow::anyhow!(
                "by-id action on shipment {} reached the service with no actor",
                shipment.id.inner()
            )))
        }
        ActingAs::System => true,
        ActingAs::User(actor) => {
            may_act_on(actor, shipment.tenant_id.inner(), shipment.merchant_id.inner())
        }
    };
    if permitted {
        Ok(())
    } else {
        Err(AppError::NotFound { resource: "Shipment", id: shipment.id.inner().to_string() })
    }
}

use crate::{
    application::commands::{
        BoxOrderJob, CreateShipmentCommand, CancelShipmentCommand, RescheduleShipmentCommand,
        BulkCreateShipmentCommand, BulkCreateResult, BulkRowError,
    },
    domain::{
        entities::{
            shipment::{PaymentRequirement, Shipment},
            piece::Piece,
        },
        value_objects::{
            ServiceType, ShipmentWeight, ShipmentDimensions,
            AwbGenerator, generate_child_awbs,
            customer_price::{
                booking_kind, freight_mode_of, gross_rows, is_box, is_box_to_ph, price_changed, BookingKind,
                DiscountRequest, Discounter, KindSigns, NoDiscount, Price, PriceInput, PriceRow,
                FreightMode, PIECES_NOT_ALLOWED,
            },
            box_order::{check_visit_day, coded, with_credit, ALREADY_PAID, CARD_NOT_AVAILABLE},
            box_offer::{
                boxes_of, chosen_offer, BookedPartner, BoxOfferQuery, BoxPricer, BoxSpec, NoBoxPricer, OfferFrom,
                OfferTo,
            },
        },
    },
};

/// This many shipments failing to send in a row means the broker, not one
/// shipment: the sweep stops, as each publish can wait seconds.
const BROKER_DOWN_AFTER: usize = 3;

pub struct ShipmentListFilter {
    pub tenant_id:   uuid::Uuid,
    pub merchant_id: Option<uuid::Uuid>,
    pub status:      Option<String>,
    /// Inclusive lower bound on `updated_at` — used by billing queries to
    /// window shipments delivered within a billing period.
    pub updated_from: Option<chrono::DateTime<chrono::Utc>>,
    /// Exclusive upper bound on `updated_at`.
    pub updated_to:   Option<chrono::DateTime<chrono::Utc>>,
    /// Restrict to shipments linked to this partner (carrier). `None` for every
    /// caller that is not a partner-scoped token. It narrows on top of the other
    /// fields, so a caller can never widen the result by also naming a merchant.
    pub partner_id:  Option<uuid::Uuid>,
    /// One tracking number, exactly as stored.
    pub awb:         Option<String>,
    pub limit:       i64,
    pub offset:      i64,
}

/// An immutable timeline entry to append to `order_intake.shipment_events`.
/// Created at lifecycle milestones (created, confirmed, …) so the admin and
/// customer tracking timelines can show the date/time/location of each step.
pub struct NewShipmentEvent {
    pub shipment_id: ShipmentId,
    pub tenant_id:   uuid::Uuid,
    pub event_type:  String,
    pub from_status: Option<String>,
    pub to_status:   String,
    pub actor_type:  String,
    /// City-level location label stamped into the event metadata.
    pub location:    Option<String>,
}

/// What the timeline records about a status change, beside the two statuses.
pub struct StatusChange {
    pub event_type:  &'static str,
    pub actor_type:  &'static str,
    pub actor_id:    Option<uuid::Uuid>,
    /// Read by customers and merchants. Never what a customer typed.
    pub reason:      Option<String>,
    pub is_override: bool,
    /// The status the caller's rule was checked against. The change is refused
    /// when the shipment has left it since.
    pub only_from:   Option<ShipmentStatus>,
    /// `shipment.cancelled`, to be sent with this change by a repository that
    /// stores it (`outboxes_cancellations`).
    pub cancel_event: Option<serde_json::Value>,
}

/// The statuses a shipment has only once the driver has collected it. A step
/// can be missing from the timeline, so any of them counts.
pub const COLLECTED: [&str; 9] = [
    "picked_up", "in_transit", "at_hub", "out_for_delivery", "delivery_attempted",
    "delivered", "partial_delivery", "piece_exception", "customs_hold",
];

fn was_collected(status: ShipmentStatus) -> bool {
    !matches!(
        status,
        ShipmentStatus::Pending
            | ShipmentStatus::Confirmed
            | ShipmentStatus::PickupAssigned
            | ShipmentStatus::Failed
            | ShipmentStatus::Cancelled
            | ShipmentStatus::Returned
    )
}

impl StatusChange {
    /// A change made through this service, by whoever is acting.
    fn by(event_type: &'static str, acting_as: &ActingAs) -> Self {
        let (actor_type, actor_id) = match acting_as {
            ActingAs::User(actor) => ("user", Some(actor.user_id)),
            ActingAs::System | ActingAs::Unset => ("system", None),
        };
        Self { event_type, actor_type, actor_id, reason: None, is_override: false, only_from: None, cancel_event: None }
    }
}

/// The tenant an event about this shipment belongs to.
fn cmd_tenant_of(s: &Shipment) -> uuid::Uuid {
    s.tenant_id.inner()
}

fn just_changed() -> AppError {
    AppError::Conflict("The shipment's status has just changed. Check it and try again.".into())
}

fn cancelled_event(shipment: &Shipment, data: serde_json::Value) -> Event<serde_json::Value> {
    Event::new("logisticos/order-intake", "shipment.cancelled", cmd_tenant_of(shipment), data)
}

/// A survey addendum just paid: what it did to the move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettledAddendum {
    pub tenant_id: uuid::Uuid,
    pub shipment_id: uuid::Uuid,
    pub addendum_id: uuid::Uuid,
    pub total_cents: i64,
    pub trucks_before: i32,
    pub trucks_after: i32,
}

/// What a booking fixes beside the shipment row. No later save touches it.
pub struct BookingExtras {
    pub fragile: bool,
    /// `None` for a merchant booking.
    pub kind: Option<BookingKind>,
    /// A customer's price; `None` for merchant bookings and moves.
    pub price: Option<Price>,
    /// The partner whose rate the price is.
    pub partner: Option<BookedPartner>,
    /// How a partner's box travels; decides whether it can be re-priced.
    pub freight_mode: Option<FreightMode>,
    /// The day the driver is to come.
    pub visit_on: Option<chrono::NaiveDate>,
    /// The bank page of a booking to be paid by card.
    pub checkout_url: Option<String>,
}

pub trait ShipmentRepository: Send + Sync {
    /// Whether a neighborhood store has the parcel.
    fn store_holds<'a>(
        &'a self,
        _tenant_id: uuid::Uuid,
        _shipment_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    /// Whether the timeline shows the shipment ever had one of these statuses.
    fn reached<'a>(
        &'a self,
        _shipment_id: uuid::Uuid,
        _statuses: &'a [&'a str],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    /// `save` of a new booking together with its extras and pieces: all of it
    /// is stored, or nothing.
    fn save_booking<'a>(
        &'a self,
        shipment: &'a Shipment,
        _extras: &'a BookingExtras,
        _pieces: &'a [Piece],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        self.save(shipment)
    }

    /// The price fixed at booking: cents and currency.
    #[allow(clippy::type_complexity)]
    fn booking_fee<'a>(
        &'a self,
        _shipment_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<(i64, String)>>> + Send + 'a>> {
        Box::pin(async { Ok(None) })
    }

    /// "parcel" | "box" | "move", for a customer's own booking.
    fn booking_kind<'a>(
        &'a self,
        _shipment_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<String>>> + Send + 'a>> {
        Box::pin(async { Ok(None) })
    }

    /// The partner whose saved rate the shipment was booked at.
    fn partner_carrier_id<'a>(
        &'a self,
        _shipment_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<uuid::Uuid>>> + Send + 'a>> {
        Box::pin(async { Ok(None) })
    }

    /// What the stored price took off in points; none without a stored price.
    fn points_off_cents<'a>(
        &'a self,
        _shipment_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<i64>> + Send + 'a>> {
        Box::pin(async { Ok(0) })
    }

    /// `booking_fee` of many shipments; only those with one are in the answer.
    #[allow(clippy::type_complexity)]
    fn booking_fees<'a>(
        &'a self,
        shipment_ids: &'a [uuid::Uuid],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<std::collections::HashMap<uuid::Uuid, (i64, String)>>> + Send + 'a>> {
        Box::pin(async move {
            let mut fees = std::collections::HashMap::new();
            for &id in shipment_ids {
                if let Some(fee) = self.booking_fee(id).await? {
                    fees.insert(id, fee);
                }
            }
            Ok(fees)
        })
    }

    fn find_by_id<'a>(
        &'a self,
        id: &'a ShipmentId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<Shipment>>> + Send + 'a>>;

    /// Stores a shipment. It never changes the status of one already stored:
    /// that is `save_status`.
    fn save<'a>(
        &'a self,
        shipment: &'a Shipment,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>>;

    /// Stores the shipment's new status with its timeline row, and nothing
    /// else of it. `false`: it has left `only_from`, and nothing was written.
    /// The default is for test doubles, which keep no timeline.
    fn save_status<'a>(
        &'a self,
        shipment: &'a Shipment,
        _change: StatusChange,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async move { self.save(shipment).await.map(|()| true) })
    }

    /// Idempotent re-submission lookup, scoped per tenant.
    fn find_by_idempotency_key<'a>(
        &'a self,
        tenant_id: uuid::Uuid,
        idempotency_key: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<Shipment>>> + Send + 'a>>;

    /// Shipments still `awaiting_payment` past the given cutoff — the sweep target.
    fn find_awaiting_payment_older_than<'a>(
        &'a self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<Shipment>>> + Send + 'a>>;

    /// Cancel a shipment *only if* it is still awaiting payment, in one
    /// statement. Returns whether it was cancelled.
    ///
    /// The expiry sweep cannot use the read-modify-write `cancel()` path: a
    /// payment capture landing between that read and its write would be
    /// overwritten by the sweep's stale copy, leaving a shipment cancelled
    /// with the customer's payment erased from this service's record. The
    /// condition therefore has to be evaluated by the database, at write time.
    fn cancel_if_awaiting_payment<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>>;

    /// Marks a shipment waiting for this payment as paid, unless it was
    /// cancelled, and returns the events it held. The defaults here and
    /// below are for test doubles.
    fn take_paid<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
        intent_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<serde_json::Value>>> + Send + 'a>> {
        Box::pin(async move {
            let Some(mut s) = self.find_by_id(&ShipmentId::from_uuid(shipment_id)).await? else { return Ok(None) };
            if s.payment_status != PaymentRequirement::AwaitingPayment
                || s.payment_intent_id != Some(intent_id)
                || s.status == ShipmentStatus::Cancelled
            {
                return Ok(None);
            }
            s.payment_status = PaymentRequirement::Paid;
            self.save(&s).await?;
            Ok(s.pending_dispatch_events)
        })
    }

    /// Marks an order cancelled while waiting for this payment as paid, and
    /// releases nothing.
    fn mark_cancelled_paid<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
        intent_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let Some(mut s) = self.find_by_id(&ShipmentId::from_uuid(shipment_id)).await? else { return Ok(()) };
            if s.payment_status == PaymentRequirement::AwaitingPayment
                && s.payment_intent_id == Some(intent_id)
                && s.status == ShipmentStatus::Cancelled
            {
                s.payment_status = PaymentRequirement::Paid;
                s.pending_dispatch_events = None;
                self.save(&s).await?;
            }
            Ok(())
        })
    }

    /// Turns an unpaid card order into a cash one. `false`: it was no longer
    /// waiting for this payment, or was cancelled.
    fn to_cash<'a>(
        &'a self,
        _tenant_id: uuid::Uuid,
        _shipment_id: uuid::Uuid,
        _intent_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    /// Shipments free to be dispatched since before `older_than` that still hold
    /// their events.
    fn held<'a>(
        &'a self,
        _older_than: chrono::DateTime<chrono::Utc>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<uuid::Uuid>>> + Send + 'a>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// The held events have gone out, or must never.
    fn clear_held<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(mut s) = self.find_by_id(&ShipmentId::from_uuid(shipment_id)).await? {
                s.pending_dispatch_events = None;
                self.save(&s).await?;
            }
            Ok(())
        })
    }

    /// These held events have gone out, the others have not: they are not sent
    /// again with them.
    fn forget_held<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
        sent: &'a [&'a str],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(mut s) = self.find_by_id(&ShipmentId::from_uuid(shipment_id)).await? {
                if let Some(held) = s.pending_dispatch_events.as_mut().and_then(|e| e.as_object_mut()) {
                    held.retain(|key, _| !sent.contains(&key.as_str()));
                }
                self.save(&s).await?;
            }
            Ok(())
        })
    }

    /// The bank page stored at booking.
    fn checkout_url<'a>(
        &'a self,
        _shipment_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<String>>> + Send + 'a>> {
        Box::pin(async { Ok(None) })
    }

    /// Whether a cancellation's event is stored with the change and sent later.
    /// `false` (test doubles): the service publishes it itself.
    fn outboxes_cancellations(&self) -> bool {
        false
    }

    /// `cancel_if_awaiting_payment` that stores the cancellation's event.
    fn cancel_unpaid<'a>(
        &'a self,
        shipment_id: uuid::Uuid,
        _event: serde_json::Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        self.cancel_if_awaiting_payment(shipment_id)
    }

    /// Dispatch events held for over a day: how many, and some of their ids.
    #[allow(clippy::type_complexity)]
    fn stale_held<'a>(
        &'a self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<(i64, Vec<uuid::Uuid>)>> + Send + 'a>> {
        Box::pin(async { Ok((0, Vec::new())) })
    }

    /// Is this shipment linked to this partner? The partner-scoped read gate:
    /// a partner token may read a shipment only if some link names its carrier.
    ///
    /// Defaults to `false`, so an implementor that has no link data (a test
    /// double) refuses rather than admits.
    fn is_linked<'a>(
        &'a self,
        _tenant_id: uuid::Uuid,
        _shipment_id: uuid::Uuid,
        _carrier_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<bool>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }

    // Hand-written boxed future for an object-safe async trait method — the
    // shape is the point; a type alias would only hide it.
    #[allow(clippy::type_complexity)]
    fn list<'a>(
        &'a self,
        filter: &'a ShipmentListFilter,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<(Vec<Shipment>, i64)>> + Send + 'a>>;

    /// A survey addendum's payment was captured (or failed). Captured: it is
    /// paid and the move takes the additions — inventory, crew, trucks and
    /// total. Failed: it goes back to pending for the customer to try again.
    /// Idempotent. Default no-op for test doubles.
    fn settle_home_addendum<'a>(
        &'a self,
        _tenant_id: uuid::Uuid,
        _addendum_id: uuid::Uuid,
        _captured: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<SettledAddendum>>> + Send + 'a>> {
        Box::pin(async { Ok(None) })
    }

    /// A whole-home move's survey (time, deposit, whether it was done).
    /// Default none, so test doubles need not implement it.
    fn home_survey<'a>(
        &'a self,
        _shipment_id: uuid::Uuid,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Option<crate::domain::value_objects::home_move::HomeSurvey>>> + Send + 'a>> {
        Box::pin(async { Ok(None) })
    }

    /// Record how a booking was described (the prompt box's parse). Default
    /// no-op so test doubles need not implement it.
    fn record_intake<'a>(
        &'a self,
        _tenant_id: uuid::Uuid,
        _shipment_id: uuid::Uuid,
        _intake: (String, Option<String>, Option<f64>, serde_json::Value),
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    /// Append an immutable timeline event. Default no-op so non-DB test doubles
    /// don't need to implement it; the Postgres repo overrides this.
    fn record_event<'a>(
        &'a self,
        _event: NewShipmentEvent,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

pub trait EventPublisher: Send + Sync {
    fn publish<'a>(
        &'a self,
        topic: &'a str,
        key: &'a str,
        payload: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>>;
}

pub trait AddressNormalizer: Send + Sync {
    fn normalize<'a>(
        &'a self,
        input: &'a crate::application::commands::AddressInput,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<logisticos_types::Address>> + Send + 'a>>;

    /// `normalize`, plus how precisely the address was geocoded. The default
    /// wraps `normalize` and records `Unknown`, so a normalizer that knows
    /// nothing about quality (a test double, the passthrough) needs no change.
    fn normalize_detailed<'a>(
        &'a self,
        input: &'a crate::application::commands::AddressInput,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<crate::domain::value_objects::GeocodedAddress>> + Send + 'a>> {
        Box::pin(async move {
            let address = self.normalize(input).await?;
            Ok(crate::domain::value_objects::GeocodedAddress {
                address,
                geocoding: crate::domain::value_objects::GeocodingRecord::unknown(),
            })
        })
    }
}

/// The customer's pin on an address, when they gave one.
///
/// `Ok(None)` means no pin. A pin that is half given, out of range, not a
/// number or at (0, 0) is an error: it is the caller's explicit input, and
/// dropping it quietly would hide a client bug. (0, 0) is what a client sends
/// when it has no location yet.
pub(crate) fn customer_pin(
    input: &crate::application::commands::AddressInput,
) -> Result<Option<logisticos_types::Coordinates>, String> {
    match (input.pin_lat, input.pin_lng) {
        (None, None) => Ok(None),
        (Some(lat), Some(lng)) => {
            if !lat.is_finite() || !lng.is_finite() {
                return Err("pin_lat and pin_lng must be finite numbers".into());
            }
            if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lng) {
                return Err("pin_lat must be within -90..90 and pin_lng within -180..180".into());
            }
            if lat == 0.0 && lng == 0.0 {
                return Err("pin at (0, 0) is not a location".into());
            }
            Ok(Some(logisticos_types::Coordinates { lat, lng }))
        }
        _ => Err("pin_lat and pin_lng must be given together".into()),
    }
}

/// Longest building, unit or area, in characters.
const ADDRESS_PART_MAX_CHARS: usize = 100;

/// Refuse an over-long building, unit or area. The `#[validate]` attributes on
/// `AddressInput` are not run on the booking path, so the cap is enforced here.
/// Characters, not bytes: Arabic text is multi-byte.
pub(crate) fn check_address_parts(
    input: &crate::application::commands::AddressInput,
) -> Result<(), String> {
    for (name, value) in [("building", &input.building), ("unit", &input.unit), ("area", &input.area)] {
        if value.as_deref().is_some_and(|v| v.chars().count() > ADDRESS_PART_MAX_CHARS) {
            return Err(format!("{name} must be at most {ADDRESS_PART_MAX_CHARS} characters"));
        }
    }
    Ok(())
}

/// An address as it will be stored. Without a pin, the geocoder's answer
/// stands (and its failure is the booking's failure, as before). With one, the
/// coordinates are the customer's and the source says so; the geocoder still
/// supplies the normalised text and the quality. The pin does not make the
/// address text more precise, so quality is not raised. If the geocoder fails
/// the pin still applies, with quality UNKNOWN.
pub(crate) fn resolve_pinned(
    input: &crate::application::commands::AddressInput,
    pin: Option<logisticos_types::Coordinates>,
    geocoded: anyhow::Result<crate::domain::value_objects::GeocodedAddress>,
    now: chrono::DateTime<Utc>,
) -> anyhow::Result<crate::domain::value_objects::GeocodedAddress> {
    use crate::domain::value_objects::{GeocodedAddress, GeocodingRecord, PROVIDER_CUSTOMER, SOURCE_CUSTOMER_PIN};
    let Some(pin) = pin else { return geocoded };
    let mut out = match geocoded {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!(error = %e, "geocoder failed; the customer pin still applies");
            GeocodedAddress {
                address: logisticos_types::Address {
                    line1:        input.line1.clone(),
                    line2:        input.line2.clone(),
                    barangay:     input.barangay.clone(),
                    city:         input.city.clone(),
                    province:     input.province.clone(),
                    postal_code:  input.postal_code.clone(),
                    country_code: input.country_code.clone(),
                    coordinates:  None,
                },
                geocoding: GeocodingRecord::unknown(),
            }
        }
    };
    out.address.coordinates = Some(pin);
    out.geocoding.source = Some(SOURCE_CUSTOMER_PIN.into());
    out.geocoding.provider = Some(PROVIDER_CUSTOMER.into());
    out.geocoding.place_id = None;
    out.geocoding.confidence = None;
    out.geocoding.geocoded_at = Some(now);
    Ok(out)
}

/// Threshold above which an uncategorized shipment is treated as "heavy" for
/// driver-app iconography and dispatch vehicle matching (20 kg).
const HEAVY_WEIGHT_GRAMS: u32 = 20_000;

/// Resolve the delivery category for the driver task card / vehicle matching.
/// An explicit valid category from the booking wins; otherwise derive:
/// balikbayan → "large" (big shipment), ≥ 20 kg → "heavy", else "parcel".
fn resolve_delivery_category(
    requested: Option<&str>,
    service_type: &str,
    weight_grams: u32,
) -> Result<String, String> {
    if let Some(cat) = requested {
        return match cat {
            "food" | "parcel" | "grocery" | "medicine" | "heavy" | "large" => Ok(cat.to_string()),
            other => Err(format!("Unknown delivery category: {other}")),
        };
    }
    Ok(if service_type == "balikbayan" {
        "large".to_string()
    } else if weight_grams >= HEAVY_WEIGHT_GRAMS {
        "heavy".to_string()
    } else {
        "parcel".to_string()
    })
}

/// Human-readable SLA label for the estimated delivery field on `ShipmentCreated`.
/// Comes from the same table as the stored deadline (`service_promise`).
fn sla_label(service_type: &str) -> &'static str {
    crate::domain::value_objects::service_promise::promise_for(service_type).label
}

/// Bundles the collaborators for the optional "pay online at booking"
/// capability — `PaymentsClient`, the quote-token signing secret, and the
/// checkout return-URL base. Grouped into one struct, held as
/// `Option<PaymentCapability>` on `ShipmentService`, rather than three
/// separate `Option` fields: the three are only ever meaningful together
/// (`Config::payment_config()` in `crate::config` already enforces "all
/// three or none" at the config layer), and a single `Option` makes an
/// inconsistent half-enabled combination unrepresentable here too — there is
/// no way to construct a `ShipmentService` with, say, a signing secret but no
/// client.
pub struct PaymentCapability {
    pub client: Arc<crate::infrastructure::http::PaymentsClient>,
    /// HMAC-SHA256 signing secret for short-TTL quote tokens
    /// (`domain::value_objects::quote_token`) — used to re-verify a token
    /// presented on `create()` before trusting its amount to charge, and to
    /// sign new quotes in `api::http::quote::get_quote`.
    pub quote_token_secret: String,
    /// Base URL merchants/customers land on after completing (or abandoning)
    /// a hosted checkout — the payment gateway's `return_url`.
    pub shipment_return_url_base: String,
}

pub struct ShipmentService {
    pub repo:          Arc<dyn ShipmentRepository>,
    pub publisher:     Arc<dyn EventPublisher>,
    pub normalizer:    Arc<dyn AddressNormalizer>,
    pub awb_generator: Arc<dyn AwbGenerator>,
    /// `None` when the deployment has no payment config (see
    /// `Config::payment_config()`). A booking that carries a `quote_token`
    /// while this is `None` is rejected in `create()` rather than falling
    /// through to the cash/free path — see the check right after the
    /// idempotency replay, before any other work.
    pub payment: Option<PaymentCapability>,
    /// Mesh-internal carrier client, for pricing a consumer move off a rate
    /// card. `None` when `SERVICES__CARRIER_URL` is unset, in which case a move
    /// quote returns 503 rather than silently falling back to the parcel tariff.
    pub carrier: Option<Arc<crate::infrastructure::http::CarrierClient>>,
    /// Accessorial rate card. Empty by default, which simply means this
    /// deployment offers none -- each entry is independently optional.
    pub accessorials: crate::config::AccessorialsConfig,
    /// Cancellation fee policy. Rates default to 0 bps.
    pub cancellation_policy: CancellationPolicy,
    /// Mesh-internal promotions client: prices a promo code into a quote and
    /// spends it at booking. `None` when `SERVICES__PROMOTIONS_URL` is unset.
    pub promotions: Option<Arc<crate::infrastructure::http::PromotionsClient>>,
    /// Whole-home moving rates. All zero by default, which refuses home moves.
    pub home_rates: crate::domain::value_objects::home_move::HomeRates,
    /// The teams each date has, and a move's reserved lead.
    pub home_teams: Arc<crate::infrastructure::http::home_capacity_client::HomeTeamsClient>,
    /// Mesh-internal dispatch, for stop and return. Unconfigured, it answers 503.
    pub stop_dispatch: Arc<crate::infrastructure::http::dispatch_stop_client::DispatchStopClient>,
    /// Driving distance for a quote. The straight line until one is set.
    pub router: Arc<dyn crate::infrastructure::external::RoadRouter>,
    /// Offset for the SLA day boundary (`SLA__UTC_OFFSET_HOURS`, default +08:00).
    pub sla_offset: chrono::FixedOffset,
    /// Loyalty discounts on a customer's price; promotions, when configured.
    pub discounter: Arc<dyn Discounter>,
    /// Partners' box rates; carrier, when configured.
    pub box_pricer: Arc<dyn BoxPricer>,
    /// The companies whose customers may pay a box order by card.
    pub box_card_tenants: std::collections::HashSet<uuid::Uuid>,
}

/// What a card is charged for a booking: the server's price, or a packing
/// visit's total. `None` when there is nothing in AED to charge.
fn card_charge(price: Option<&Price>, packing_total: Option<i64>) -> Option<(i64, String)> {
    let price = price?;
    let amount = packing_total.unwrap_or(price.amount_cents);
    (price.currency == "AED" && amount > 0).then(|| (amount, price.currency.clone()))
}

fn card_refused() -> AppError {
    coded(CARD_NOT_AVAILABLE, "Card payment is not available for this order")
}

fn already_paid() -> AppError {
    coded(ALREADY_PAID, "This order has already been paid by card")
}

/// Only a customer's own box to the Philippines, booked at a price they were
/// shown, can name a partner. Checked before any work is done.
fn check_partner_booking(cmd: &CreateShipmentCommand) -> AppResult<()> {
    if cmd.partner.is_none() {
        return Ok(());
    }
    let service = ServiceType::parse(&cmd.service_type).map_err(AppError::Validation)?;
    let has_pieces = cmd.pieces.as_ref().is_some_and(|p| !p.is_empty());
    let refused = if !cmd.booked_by_customer
        || cmd.home_booking.is_some()
        || cmd.intake.is_some()
        || !is_box_to_ph(service, has_pieces, &cmd.origin.country_code, &cmd.destination.country_code)
    {
        "A partner can be chosen only for your own box to the Philippines"
    } else if cmd.quote_token.is_some() {
        "A partner's box cannot be booked with an online quote"
    } else if cmd.expected_fee_cents.is_none() {
        "A partner's box needs the price you were shown"
    } else {
        return Ok(());
    };
    Err(AppError::Validation(refused.into()))
}

/// What a verified quote was discounted by, all spent at booking.
struct PricedDiscounts {
    code: Option<String>,
    lines: Vec<crate::domain::value_objects::quote_token::TokenDiscount>,
    account_id: uuid::Uuid,
}

/// Returned by `create()`: the persisted shipment, plus a checkout URL when
/// the booking required payment (`payment_status == AwaitingPayment`).
/// `checkout_url` is `None` for every other path, including an idempotent
/// replay of an already-paid-for booking.
pub struct CreateShipmentResult {
    pub shipment: Shipment,
    pub checkout_url: Option<String>,
    /// The price fixed at booking, for a customer's parcel or box.
    pub fee: Option<(i64, String)>,
    /// That price was fixed without asking promotions for its discounts.
    pub discounts_unavailable: bool,
}

impl ShipmentService {
    // One argument per collaborator; a builder would only rename the list.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        repo:          Arc<dyn ShipmentRepository>,
        publisher:     Arc<dyn EventPublisher>,
        normalizer:    Arc<dyn AddressNormalizer>,
        awb_generator: Arc<dyn AwbGenerator>,
        payment: Option<PaymentCapability>,
        carrier: Option<Arc<crate::infrastructure::http::CarrierClient>>,
        accessorials: crate::config::AccessorialsConfig,
        cancellation_policy: CancellationPolicy,
    ) -> Self {
        let box_pricer: Arc<dyn BoxPricer> = match &carrier {
            Some(client) => Arc::clone(client) as Arc<dyn BoxPricer>,
            None => Arc::new(NoBoxPricer),
        };
        Self {
            box_pricer,
            repo, publisher, normalizer, awb_generator, payment, carrier, accessorials, cancellation_policy,
            promotions: None,
            home_rates: Default::default(),
            home_teams: Arc::new(crate::infrastructure::http::home_capacity_client::HomeTeamsClient::new(None, None)),
            stop_dispatch: Arc::new(crate::infrastructure::http::dispatch_stop_client::DispatchStopClient::new(None)),
            router: Arc::new(crate::infrastructure::external::DirectRouter),
            sla_offset: crate::config::SlaConfig::default().offset(),
            discounter: Arc::new(NoDiscount),
            box_card_tenants: Default::default(),
        }
    }

    #[must_use]
    pub fn with_box_card_tenants(mut self, tenants: std::collections::HashSet<uuid::Uuid>) -> Self {
        self.box_card_tenants = tenants;
        self
    }

    /// Whether this company's customer may pay a box order by card.
    pub fn card_available(&self, tenant_id: uuid::Uuid, currency: &str) -> bool {
        currency == "AED"
            && self.box_card_tenants.contains(&tenant_id)
            && self.payment.as_ref().is_some_and(|p| !p.shipment_return_url_base.is_empty())
    }

    #[must_use]
    pub fn with_sla_offset(mut self, offset: chrono::FixedOffset) -> Self {
        self.sla_offset = offset;
        self
    }

    #[must_use]
    pub fn with_router(mut self, router: Arc<dyn crate::infrastructure::external::RoadRouter>) -> Self {
        self.router = router;
        self
    }

    #[must_use]
    pub fn with_home_teams(mut self, client: crate::infrastructure::http::home_capacity_client::HomeTeamsClient) -> Self {
        self.home_teams = Arc::new(client);
        self
    }

    #[must_use]
    pub fn with_dispatch_stop(mut self, dispatch_url: Option<String>) -> Self {
        self.stop_dispatch =
            Arc::new(crate::infrastructure::http::dispatch_stop_client::DispatchStopClient::new(dispatch_url));
        self
    }

    #[must_use]
    pub fn with_home_rates(mut self, rates: crate::domain::value_objects::home_move::HomeRates) -> Self {
        self.home_rates = rates;
        self
    }

    #[must_use]
    pub fn with_promotions(mut self, promotions: Option<Arc<crate::infrastructure::http::PromotionsClient>>) -> Self {
        if let Some(client) = &promotions {
            self.discounter = Arc::clone(client) as Arc<dyn Discounter>;
        }
        self.promotions = promotions;
        self
    }

    pub async fn create(&self, cmd: CreateShipmentCommand) -> AppResult<CreateShipmentResult> {
        tracing::info!(step = "enter", "ShipmentService::create");

        // ── Idempotent replay ──────────────────────────────────────────────────
        // A client retrying a request with the same key (e.g. after a timed-out
        // response whose success it never saw) gets back the shipment already
        // created for that key instead of creating a duplicate — and, on the
        // payment-aware path, instead of opening a second payment intent for
        // money already being collected. No checkout_url: a replay by definition
        // already went through the checkout flow (or never needed to) the first
        // time around. A card order still unpaid is the exception: its page is
        // the only way to pay, so it is given again.
        // `pack:` and `box:` are a box order's own keys; no caller may name them.
        if cmd.box_job.is_none()
            && cmd.idempotency_key.as_deref().is_some_and(|k| k.starts_with("pack:") || k.starts_with("box:"))
        {
            return Err(AppError::Validation("An idempotency_key may not start with pack: or box:".into()));
        }

        if let Some(key) = cmd.idempotency_key.as_deref() {
            if let Some(existing) = self.repo.find_by_idempotency_key(cmd.tenant_id, key).await
                .map_err(AppError::Internal)?
            {
                tracing::info!(shipment_id = %existing.id, "create: idempotent replay — returning existing shipment");
                let fee = self.repo.booking_fee(existing.id.inner()).await.map_err(AppError::Internal)?;
                let unpaid = existing.payment_status == PaymentRequirement::AwaitingPayment
                    && existing.status != ShipmentStatus::Cancelled;
                let checkout_url = if unpaid {
                    self.repo.checkout_url(existing.id.inner()).await.map_err(AppError::Internal)?
                } else {
                    None
                };
                return Ok(CreateShipmentResult { shipment: existing, checkout_url, fee, discounts_unavailable: false });
            }
        }

        check_partner_booking(&cmd)?;

        if cmd.pay_by_card
            && (cmd.quote_token.is_some()
                || !self.card_available(cmd.tenant_id, cmd.tenant_currency.as_deref().unwrap_or_default()))
        {
            return Err(card_refused());
        }

        // ── Reject a quote_token when online payment isn't configured ────────
        // Checked immediately after the idempotency replay and before any real
        // work (address normalization/geocoding, AWB sequence allocation) so a
        // deployment with payment disabled doesn't burn a Redis/Postgres AWB
        // number on a booking that's about to be rejected anyway. The part
        // that actually matters: a `quote_token` must never be allowed to fall
        // through to the free/cash path below — silently booking it for cash
        // would let a customer who believes they've already paid receive a
        // shipment that was never actually charged. So this is a hard reject,
        // not a "treat it as if there were no token" fallback.
        if cmd.quote_token.is_some() && self.payment.is_none() {
            return Err(AppError::ServiceUnavailable(
                "Online payment is not configured for this deployment — a booking \
                 carrying a quote_token cannot be processed".into(),
            ));
        }

        // ── Validate service type ────────────────────────────────────────────
        let service_type = ServiceType::parse(&cmd.service_type).map_err(AppError::Validation)?;
        // A home move is booked only through its own path, which prices it,
        // holds the survey and move to the calendar, and sets the schedule.
        if service_type == ServiceType::HomeMove && cmd.home_booking.is_none() {
            return Err(AppError::Validation("Book a whole-home move through /v1/shipments/home".into()));
        }
        // Boxes and packing are brought only for a box order.
        let packing = match &cmd.box_job {
            Some(BoxOrderJob::Packing(job)) => Some(job.clone()),
            _ => None,
        };
        if (service_type == ServiceType::PackingDelivery) != packing.is_some() {
            return Err(AppError::Validation("Packing is ordered with a box order".into()));
        }
        if let Some(day) = cmd.visit_on {
            let has_pieces = cmd.pieces.as_ref().is_some_and(|p| !p.is_empty());
            let own_box = cmd.booked_by_customer
                && is_box(service_type, has_pieces, &cmd.origin.country_code, &cmd.destination.country_code);
            if packing.is_none() && !own_box {
                return Err(AppError::Validation("A pickup day is chosen only for your own box".into()));
            }
            check_visit_day(day, &cmd.origin.country_code, Utc::now())?;
        }
        tracing::info!(step = "service_type_ok", ?service_type, "create");

        let service_code = match service_type {
            ServiceType::Standard      => ServiceCode::Standard,
            ServiceType::Express       => ServiceCode::Express,
            ServiceType::SameDay       => ServiceCode::SameDay,
            ServiceType::Balikbayan    => ServiceCode::Balikbayan,
            ServiceType::International => ServiceCode::International,
            // No AWB letter of its own: the service type column says what it is.
            ServiceType::HomeMove      => ServiceCode::Standard,
            ServiceType::PackingDelivery => ServiceCode::Standard,
        };

        // ── Business rule: same-day cutoff at 14:00 ──────────────────────────
        if service_type == ServiceType::SameDay {
            let hour = Utc::now().format("%H").to_string().parse::<u32>().unwrap_or(0);
            if hour >= 14 {
                return Err(AppError::BusinessRule(
                    "Same-day orders must be placed before 14:00 local time".into(),
                ));
            }
        }

        // ── Validate weight ──────────────────────────────────────────────────
        // For Balikbayan/International with per-piece declarations the aggregate
        // weight is derived from pieces; skip the single-parcel 70 kg cap.
        let has_pieces = cmd.pieces.as_ref().is_some_and(|p| !p.is_empty());
        // The app books an air box as `express`: a customer's cross-border
        // express with declared boxes takes pieces like any other box.
        let express_box = cmd.booked_by_customer
            && service_type == ServiceType::Express
            && is_box(service_type, has_pieces, &cmd.origin.country_code, &cmd.destination.country_code);
        let takes_pieces = express_box
            || matches!(service_type, ServiceType::Balikbayan | ServiceType::International);
        let is_per_piece = takes_pieces && has_pieces;
        // It is freight all the same: not an express parcel due tomorrow.
        let promised = if express_box { "international" } else { service_type.as_str() };
        let weight = ShipmentWeight::from_grams(cmd.weight_grams);
        // A household is tonnes, not a 70 kg parcel; its weight is the
        // catalogue's sum, signed into its quote.
        if !is_per_piece && service_type != ServiceType::HomeMove {
            weight.validate().map_err(|e| AppError::Validation(e.to_string()))?;
        }

        // A piece weighs something. Refused here, before anything is spent.
        if cmd.pieces.iter().flatten().any(|p| p.weight_grams == 0) {
            return Err(AppError::Validation("Every piece needs a weight above zero".into()));
        }
        if !has_pieces && cmd.piece_count.is_some_and(|n| u32::from(n) > cmd.weight_grams) {
            return Err(AppError::Validation("There are more pieces than grams of weight".into()));
        }

        // ── Resolve delivery category (icon + vehicle matching downstream) ───
        let delivery_category = match packing {
            Some(_) => "packing".to_string(),
            None => resolve_delivery_category(
                cmd.delivery_category.as_deref(),
                cmd.service_type.as_str(),
                cmd.weight_grams,
            ).map_err(AppError::Validation)?,
        };

        // ── Business rule: COD must not exceed declared value ────────────────
        if let (Some(cod), Some(declared)) = (cmd.cod_amount_cents, cmd.declared_value_cents) {
            if cod > declared {
                return Err(AppError::BusinessRule(
                    "COD amount cannot exceed declared value".into(),
                ));
            }
        }

        // ── Normalize and geocode addresses ──────────────────────────────────
        // Checked before any network call.
        let pin = customer_pin(&cmd.destination).map_err(AppError::Validation)?;
        let origin_pin = customer_pin(&cmd.origin).map_err(AppError::Validation)?;
        check_address_parts(&cmd.destination).map_err(AppError::Validation)?;
        // A pin on the sender's address is where the driver goes too.
        let origin_geocoded = self.normalizer.normalize_detailed(&cmd.origin).await;
        let origin = resolve_pinned(&cmd.origin, origin_pin, origin_geocoded, Utc::now())
            .map_err(AppError::Internal)?
            .address;
        let geocoded = self.normalizer.normalize_detailed(&cmd.destination).await;
        let destination_geocoded = resolve_pinned(&cmd.destination, pin, geocoded, Utc::now())
            .map_err(AppError::Internal)?;
        let dest_parts = crate::domain::value_objects::AddressParts {
            building: cmd.destination.building.clone(),
            unit:     cmd.destination.unit.clone(),
            area:     cmd.destination.area.clone(),
        };
        let destination = destination_geocoded.address;
        let dest_geocoding = destination_geocoded.geocoding;
        tracing::info!(step = "normalized", "create");

        // ── Dimensions (shipment-level, for Standard/Express/SameDay) ─────────
        let dimensions = match (cmd.length_cm, cmd.width_cm, cmd.height_cm) {
            (Some(l), Some(w), Some(h)) => Some(ShipmentDimensions { length_cm: l, width_cm: w, height_cm: h }),
            _ => None,
        };

        // ── Generate master AWB ───────────────────────────────────────────────
        let tenant_code = logisticos_types::awb::TenantCode::new(&cmd.tenant_code)
            .map_err(|e| AppError::Validation(e.to_string()))?;
        tracing::info!(step = "tenant_code_ok", tenant_code = %tenant_code.as_str(), "create");
        let master_awb = self
            .awb_generator
            .next_awb(&tenant_code, service_code)
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
        tracing::info!(step = "awb_generated", awb = %master_awb.as_str(), "create");

        let now = Utc::now();
        let shipment_id = ShipmentId::new();

        // ── Build piece records (track-specific) ──────────────────────────────
        let (piece_count, pieces, shipment_weight_grams) = match takes_pieces {
            true => {
                match cmd.pieces.as_ref().filter(|p| !p.is_empty()) {
                    Some(piece_inputs) => {
                        // Per-piece declaration path (Balikbayan standard flow).
                        let count = piece_inputs.len() as u16;
                        if count > 999 {
                            return Err(AppError::Validation("Shipment cannot exceed 999 pieces.".into()));
                        }
                        let aggregate_grams: u32 = piece_inputs.iter().map(|p| p.weight_grams).sum();
                        let child_awbs = generate_child_awbs(&master_awb, count)
                            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
                        let piece_vec: Vec<Piece> = piece_inputs
                            .iter()
                            .zip(child_awbs.iter())
                            .enumerate()
                            .map(|(i, (input, child))| {
                                let dims = match (input.length_cm, input.width_cm, input.height_cm) {
                                    (Some(l), Some(w), Some(h)) => Some(ShipmentDimensions { length_cm: l, width_cm: w, height_cm: h }),
                                    _ => None,
                                };
                                Piece {
                                    id:               uuid::Uuid::new_v4(),
                                    shipment_id:      shipment_id.clone(),
                                    piece_number:     (i + 1) as u16,
                                    piece_awb:        child.clone(),
                                    declared_weight:  ShipmentWeight::from_grams(input.weight_grams),
                                    actual_weight:    None,
                                    dimensions:       dims,
                                    description:      input.description.clone(),
                                    status:           logisticos_types::PieceStatus::Pending,
                                    last_hub_id:      None,
                                    last_scanned_at:  None,
                                    created_at:       now,
                                    updated_at:       now,
                                }
                            })
                            .collect();
                        (count, piece_vec, aggregate_grams)
                    }
                    None => {
                        // Fallback: uniform pieces from piece_count + aggregate weight.
                        let count = cmd.piece_count.unwrap_or(1).clamp(1, 999);
                        let child_awbs = generate_child_awbs(&master_awb, count)
                            .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
                        let piece_weight = ShipmentWeight::from_grams(weight.grams / count as u32);
                        let piece_vec: Vec<Piece> = child_awbs.iter().map(|child| Piece {
                            id:              uuid::Uuid::new_v4(),
                            shipment_id:     shipment_id.clone(),
                            piece_number:    child.piece_number(),
                            piece_awb:       child.clone(),
                            declared_weight: piece_weight,
                            actual_weight:   None,
                            dimensions,
                            description:     cmd.description.clone(),
                            status:          logisticos_types::PieceStatus::Pending,
                            last_hub_id:     None,
                            last_scanned_at: None,
                            created_at:      now,
                            updated_at:      now,
                        }).collect();
                        (count, piece_vec, weight.grams)
                    }
                }
            }
            false => {
                // Standard / Express / SameDay — pieces array must not be provided.
                if cmd.pieces.as_ref().map(|p| !p.is_empty()).unwrap_or(false) {
                    return Err(AppError::Validation(PIECES_NOT_ALLOWED.into()));
                }
                let count = cmd.piece_count.unwrap_or(1).clamp(1, 999);
                let child_awbs = generate_child_awbs(&master_awb, count)
                    .map_err(|e| AppError::Internal(anyhow::anyhow!(e.to_string())))?;
                let piece_weight = ShipmentWeight::from_grams(weight.grams / count as u32);
                let piece_vec: Vec<Piece> = child_awbs.iter().map(|child| Piece {
                    id:              uuid::Uuid::new_v4(),
                    shipment_id:     shipment_id.clone(),
                    piece_number:    child.piece_number(),
                    piece_awb:       child.clone(),
                    declared_weight: piece_weight,
                    actual_weight:   None,
                    dimensions,
                    description:     cmd.description.clone(),
                    status:          logisticos_types::PieceStatus::Pending,
                    last_hub_id:     None,
                    last_scanned_at: None,
                    created_at:      now,
                    updated_at:      now,
                }).collect();
                (count, piece_vec, weight.grams)
            }
        };

        // ── Billable weight at shipment level ─────────────────────────────────
        let billable_grams = dimensions
            .map(|d| d.volumetric_weight_grams().max(shipment_weight_grams))
            .unwrap_or(shipment_weight_grams);

        // ── Verify the quote token (if any) and decide whether payment gates
        //    dispatch ─────────────────────────────────────────────────────────
        // Verified before the shipment row is written so a bad/tampered/expired
        // token fails the request before anything is persisted.
        let mut promo: Option<PricedDiscounts> = None;
        // Whether the quote, if any, was a vehicle move's.
        let mut move_quote = None;
        let (payment_status, verified_amount_cents, verified_currency) = match &cmd.quote_token {
            // The amount is the price worked out below.
            None if cmd.pay_by_card => (PaymentRequirement::AwaitingPayment, None, None),
            None => (PaymentRequirement::NotRequired, None, None),
            Some(token) => {
                // `.expect` is safe: the guard immediately after the
                // idempotency check above already rejected any request that
                // reaches here with `self.payment` still `None`.
                let payment = self.payment.as_ref().expect(
                    "quote_token present implies self.payment is Some — enforced by \
                     the early guard in create()"
                );
                let payload = crate::domain::value_objects::quote_token::verify(
                    payment.quote_token_secret.as_bytes(), token,
                ).map_err(|e| AppError::Validation(format!("Invalid quote: {e}")))?;
                if payload.tenant_id != cmd.tenant_id {
                    return Err(AppError::Validation("Quote token does not belong to this tenant".into()));
                }
                if payload.service_type != cmd.service_type || payload.weight_grams != cmd.weight_grams {
                    return Err(AppError::Validation(
                        "Quote token does not match this booking's service type or weight".into(),
                    ));
                }
                // A move is priced on its total weight; listed pieces replace it.
                let is_move = matches!(payload.pricing_mode.as_deref(), Some("rate_card" | "home_move"));
                if is_move && has_pieces {
                    return Err(AppError::Validation("A move's quote cannot book listed pieces".into()));
                }
                if let Some(quoted) = &payload.piece_weights {
                    let booked = crate::domain::value_objects::quote_token::declared_pieces(
                        cmd.pieces.iter().flatten().map(|p| p.weight_grams),
                        cmd.piece_count,
                        cmd.weight_grams,
                    );
                    if *quoted != booked {
                        return Err(AppError::Validation(
                            "This quote was priced for different pieces — get a new quote".into(),
                        ));
                    }
                }
                payload.check_route(&cmd.origin, &cmd.destination)
                    .map_err(|e| AppError::Validation(e.to_string()))?;
                let lines = payload.discount_lines();
                // A code, a tier and credit are all one account's, so the
                // discount they bought books for that account only. A loyalty
                // tier has no line to spend: the account on the token says it.
                if (!lines.is_empty() || payload.account_id.is_some()) && payload.account_id != Some(cmd.merchant_id) {
                    return Err(AppError::Validation(
                        "This quote was priced for a different account — get a new quote".into(),
                    ));
                }
                if !lines.is_empty() {
                    promo = Some(PricedDiscounts {
                        code: payload.promo_code.clone().filter(|_| lines.iter().any(|l| l.kind == "code")),
                        lines,
                        account_id: cmd.merchant_id,
                    });
                }
                move_quote = Some(payload.route.is_some() || payload.pricing_mode.as_deref() == Some("rate_card"));
                (PaymentRequirement::AwaitingPayment, Some(payload.amount_cents), Some(payload.currency))
            }
        };

        // ── What a customer booked, decided once ─────────────────────────────
        let kind = (cmd.booked_by_customer && packing.is_none()).then(|| {
            booking_kind(KindSigns {
                home_move: service_type == ServiceType::HomeMove,
                intake: cmd.intake.is_some(),
                move_quote,
                is_box: is_box(service_type, has_pieces, &cmd.origin.country_code, &cmd.destination.country_code),
                parcel_screen: cmd.declared_value_cents.is_some() || cmd.expected_fee_cents.is_some(),
            })
        });

        // ── The customer's price, fixed now ──────────────────────────────────
        // A booking paid online is charged the quote, so that is its price.
        // Refused here, nothing is saved, spent or published.
        // Points taken for this shipment: given back if it does not come to be.
        let mut spent_points = false;
        let mut booked_partner = None;
        let price = if let Some(job) = &packing {
            // Worked out from the partner's card by the box order; the driver
            // collects exactly this.
            booked_partner = Some(job.partner.clone());
            Some(Price::new(&job.currency, job.rows.clone(), Default::default()))
        } else if !matches!(kind, Some(BookingKind::Parcel | BookingKind::Box)) {
            None
        } else {
            let box_order = match &cmd.box_job {
                Some(BoxOrderJob::Ready(b)) => Some(b),
                _ => None,
            };
            let price = match (verified_amount_cents, verified_currency.as_deref()) {
                (Some(amount), Some(currency)) => Price::new(
                    currency,
                    vec![PriceRow { label: "Online quote".into(), note: String::new(), amount_cents: amount }],
                    Default::default(),
                ),
                _ => {
                    let weights: Vec<u32> = cmd.pieces.iter().flatten().map(|p| p.weight_grams).collect();
                    let (mut rows, currency) = gross_rows(&PriceInput {
                        service: service_type,
                        pieces: &weights,
                        piece_count: cmd.piece_count,
                        weight_grams: cmd.weight_grams,
                        from_country: &cmd.origin.country_code,
                        to_country: &cmd.destination.country_code,
                        freight_mode: cmd.freight_mode,
                        fragile: cmd.fragile,
                        aed: cmd.tenant_currency.as_deref() == Some("AED"),
                    })
                    .map_err(AppError::Validation)?;
                    // The company's own price has it; a partner's offer says for itself.
                    let mut member_discount = true;
                    // Asked again now: the partner's price or standing may have changed.
                    if let Some(partner) = &cmd.partner {
                        let size_of = |i: usize| box_order.and_then(|b| b.size_ids.get(i).cloned());
                        let declared = cmd.pieces.iter().flatten().enumerate().map(|(i, p)| BoxSpec {
                            weight_grams: p.weight_grams,
                            length_cm: p.length_cm,
                            width_cm: p.width_cm,
                            height_cm: p.height_cm,
                            size_id: size_of(i),
                        });
                        let query = BoxOfferQuery {
                            tenant_id: cmd.tenant_id,
                            currency: currency.to_owned(),
                            mode: freight_mode_of(service_type, cmd.freight_mode),
                            carrier_id: Some(partner.carrier_id),
                            origin_name: Some(partner.origin_name.clone()),
                            from: OfferFrom {
                                country_code: cmd.origin.country_code.clone(),
                                city: Some(cmd.origin.city.clone()),
                            },
                            to: OfferTo {
                                country_code: cmd.destination.country_code.clone(),
                                city: Some(cmd.destination.city.clone()),
                                province: Some(cmd.destination.province.clone()),
                            },
                            boxes: boxes_of(declared.collect(), cmd.piece_count, cmd.weight_grams),
                            rate_version: box_order.and_then(|b| b.rate_version),
                            // Boxes sent under a box order: the customer already
                            // ordered, whether or not the price is still held.
                            placed_order: box_order.is_some(),
                        };
                        let offer = chosen_offer(self.box_pricer.as_ref(), &query).await?;
                        rows = with_credit(
                            offer.rows,
                            box_order.map_or(0, |b| b.credit_cents),
                            box_order.is_some_and(|b| b.taken_off_shipping),
                        );
                        member_discount = offer.member_discounts;
                        booked_partner = Some(BookedPartner {
                            carrier_id: offer.carrier_id,
                            rate_version: offer.rate_version,
                            origin_name: offer.origin_name,
                        });
                    }
                    let other_currency = cmd.partner.as_ref().is_some_and(|p| p.currency != currency);
                    let gross = rows.iter().map(|r| r.amount_cents).sum();
                    let ask = DiscountRequest {
                        tenant_id: cmd.tenant_id,
                        account_id: cmd.merchant_id,
                        gross_cents: gross,
                        currency,
                        redeem_points: cmd.redeem_points,
                        member_discount,
                    };
                    let price = Price::discounted(currency, rows, self.discounter.price(ask).await);
                    let too_dear = |p: &Price| cmd.expected_fee_cents.is_some_and(|shown| p.amount_cents > shown);
                    if other_currency {
                        return Err(price_changed(&price));
                    }
                    if too_dear(&price) || price.points_spent == 0 {
                        price
                    } else {
                        // The balance may have moved since: what spend answers is the price.
                        let off = self.discounter.spend(ask, shipment_id.inner()).await;
                        spent_points = off.is_some();
                        let price = Price::discounted(currency, price.rows, off);
                        // A spend with no answer may still have happened.
                        if !spent_points || too_dear(&price) {
                            self.discounter.release(shipment_id.inner()).await;
                            spent_points = false;
                        }
                        price
                    }
                }
            };
            if cmd.expected_fee_cents.is_some_and(|shown| price.amount_cents > shown) {
                return Err(price_changed(&price));
            }
            Some(price)
        };
        let fee = price.as_ref().map(|p| (p.amount_cents, p.currency.clone()));
        let discounts_unavailable = price.as_ref().is_some_and(|p| p.discounts_unavailable);
        let partner_carrier_id = booked_partner.as_ref().map(|p| p.carrier_id);
        let (verified_amount_cents, verified_currency) = if cmd.pay_by_card {
            let Some((amount, currency)) = card_charge(price.as_ref(), packing.as_ref().map(|p| p.total_cents)) else {
                if spent_points {
                    self.discounter.release(shipment_id.inner()).await;
                }
                return Err(card_refused());
            };
            (Some(amount), Some(currency))
        } else {
            (verified_amount_cents, verified_currency)
        };
        let mut extras = BookingExtras {
            fragile: cmd.fragile,
            kind,
            price,
            freight_mode: booked_partner
                .as_ref()
                .filter(|_| packing.is_none())
                .map(|_| freight_mode_of(service_type, cmd.freight_mode)),
            partner: booked_partner,
            visit_on: cmd.visit_on,
            checkout_url: None,
        };
        // A chosen day is where the delivery promise starts. It is not a
        // schedule: that would switch on the cancellation fees of a move.
        let visit_start = cmd.visit_on.map(|day| day_start(day, &cmd.origin.country_code));

        // ── Build shipment record ─────────────────────────────────────────────
        let mut shipment = Shipment {
            id: shipment_id.clone(),
            tenant_id: TenantId::from_uuid(cmd.tenant_id),
            merchant_id: MerchantId::from_uuid(cmd.merchant_id),
            customer_id: CustomerId::new(),
            customer_name: cmd.customer_name.clone(),
            customer_phone: cmd.customer_phone.clone(),
            customer_email: cmd.customer_email.clone(),
            booked_by_customer: cmd.booked_by_customer,
            auto_dispatch: cmd.auto_dispatch.unwrap_or(true),
            awb: master_awb.clone(),
            piece_count,
            status: ShipmentStatus::Pending,
            service_type,
            origin,
            destination,
            weight: ShipmentWeight::from_grams(billable_grams),
            dimensions,
            declared_value: cmd.declared_value_cents.map(|v| Money::new(v, Currency::PHP)),
            // Paid by card, the driver collects nothing.
            cod_amount: packing
                .as_ref()
                .map(|p| p.total_cents)
                .or(cmd.cod_amount_cents)
                .filter(|_| !cmd.pay_by_card)
                .map(|v| Money::new(v, Currency::PHP)),
            special_instructions: cmd.special_instructions,
            merchant_reference: cmd.merchant_reference.clone(),
            source_platform: cmd.source_platform.clone(),
            external_order_id: cmd.external_order_id.clone(),
            payment_intent_id: None,
            payment_status,
            pending_dispatch_events: None,
            idempotency_key: cmd.idempotency_key.clone(),
            // Only a whole-home move books a slot, and only its own path sets it.
            scheduled_pickup_at: cmd.home_booking.as_ref().map(|h| h.move_at),
            sla_due_at: crate::domain::value_objects::service_promise::sla_due_at(
                promised,
                now,
                cmd.home_booking.as_ref().map(|h| h.move_at).or(visit_start),
                self.sla_offset,
            ),
            cancellation_policy_version: Some(self.cancellation_policy.version.clone()),
            booking_amount_cents: verified_amount_cents,
            booking_currency: verified_currency.clone(),
            dest_geocoding,
            dest_parts,
            created_at: now,
            updated_at: now,
        };

        // ── Build the lifecycle events (payload construction only — nothing is
        //    published yet; whether these fire now or wait for payment is
        //    decided below) ────────────────────────────────────────────────────
        let awb_event = Event::new(
            "logisticos/order-intake",
            "awb.issued",
            cmd.tenant_id,
            AwbIssued {
                awb:          master_awb.as_str().to_string(),
                tenant_id:    cmd.tenant_id,
                shipment_id:  shipment.id.inner(),
                merchant_id:  cmd.merchant_id,
                service_code: service_code.as_str().to_string(),
                sequence:     master_awb.sequence(),
                piece_count,
                issued_at:    now.to_rfc3339(),
            },
        );

        let (total_fee_cents, fee_currency) = fee.clone().unwrap_or_else(|| {
            (shipment.compute_base_fee_with_pieces(&pieces).amount, "PHP".into())
        });
        let event = Event::new(
            "logisticos/order-intake",
            "shipment.created",
            cmd.tenant_id,
            ShipmentCreated {
                booking_kind:         kind.map(|k| k.as_str().to_owned()),
                partner_carrier_id,
                visit_on:             cmd.visit_on,
                shipment_id:          shipment.id.inner(),
                merchant_id:          cmd.merchant_id,
                customer_id:          shipment.customer_id.inner(),
                customer_name:        cmd.customer_name.clone(),
                customer_phone:       cmd.customer_phone.clone(),
                home_move:            cmd.home_booking.as_ref().map(|h| h.requirement.clone()),
                customer_email:       cmd.customer_email.clone().unwrap_or_default(),
                origin_address:       format!("{}, {}", shipment.origin.city, shipment.origin.province),
                origin_city:          shipment.origin.city.clone(),
                origin_province:      shipment.origin.province.clone(),
                origin_postal_code:   shipment.origin.postal_code.clone(),
                origin_lat:           shipment.origin.coordinates.map(|c| c.lat),
                origin_lng:           shipment.origin.coordinates.map(|c| c.lng),
                destination_address:  format!("{}, {}", shipment.destination.city, shipment.destination.province),
                destination_city:         shipment.destination.city.clone(),
                destination_province:     shipment.destination.province.clone(),
                destination_postal_code:  shipment.destination.postal_code.clone(),
                destination_lat:      shipment.destination.coordinates.map(|c| c.lat),
                destination_lng:      shipment.destination.coordinates.map(|c| c.lng),
                origin_country:       Some(shipment.origin.country_code.clone()),
                destination_country:  Some(shipment.destination.country_code.clone()),
                service_type:         service_type.as_str().into(),
                cod_amount_cents:     shipment.cod_amount.map(|m| m.amount),
                tracking_number:      master_awb.as_str().to_string(),
                total_fee_cents,
                currency:             fee_currency,
                weight_grams:         billable_grams,
                estimated_delivery:   sla_label(promised).to_string(),
                booked_by_customer:   shipment.booked_by_customer,
                auto_dispatch:        shipment.auto_dispatch,
                special_instructions: shipment.special_instructions.clone(),
                sender_name:          cmd.sender_name.clone(),
                sender_phone:         cmd.sender_phone.clone(),
                sender_email:         cmd.sender_email.clone(),
                merchant_name:        cmd.merchant_name.clone().unwrap_or_default(),
                delivery_category:    delivery_category.clone(),
            },
        );

        // Booking is confirmed synchronously (validated + AWB issued). Advances
        // the customer-facing tracking read-model (delivery-experience already
        // consumes this topic) and fires merchant webhooks. order-intake's own
        // status_consumer does NOT subscribe to this topic, so the canonical
        // `shipments.status` stays Pending until dispatch — matching the
        // "initial status must be Pending" invariant.
        let confirmed_event = Event::new(
            "logisticos/order-intake",
            "shipment.confirmed",
            cmd.tenant_id,
            serde_json::json!({ "shipment_id": shipment.id.inner() }),
        );

        // ── Hold the events on the row ─────────────────────────────────────────
        // Saved with the shipment, so that a publish which does not happen is
        // sent again. They go out after the row is persisted, never before: a
        // failed save must not leave dispatch/engagement/analytics acting on a
        // shipment that does not exist.
        //
        // AwaitingPayment: they wait until payment.intent.captured (Task 19),
        // so dispatch never sees an unpaid shipment. A payment intent is opened
        // here (before the row is written, so a failed payments call leaves
        // nothing behind) and its checkout URL is returned to the caller.
        shipment.pending_dispatch_events = Some(serde_json::json!({
            "awb_issued": serde_json::to_value(&awb_event).map_err(|e| AppError::Internal(e.into()))?,
            "shipment_created": serde_json::to_value(&event).map_err(|e| AppError::Internal(e.into()))?,
            "shipment_confirmed": serde_json::to_value(&confirmed_event).map_err(|e| AppError::Internal(e.into()))?,
        }));

        let mut checkout_url: Option<String> = None;

        // ── Spend what the quote was discounted by ───────────────────────────
        // Every line together, before the payment intent: a code or credit
        // another booking spent since the quote stops this one before any
        // money moves. The ledger decides a race; this booking's own retry is
        // not a second spend.
        let spent_code = match (&promo, &self.promotions) {
            (None, _) => false,
            (Some(_), None) => {
                return Err(AppError::ServiceUnavailable(
                    "This quote carries a discount and promotions is not configured here — get a new quote".into(),
                ))
            }
            (Some(p), Some(client)) => {
                let currency = verified_currency.clone().unwrap_or_default();
                client
                    .redeem(cmd.tenant_id, p.account_id, shipment.id.inner(), &currency, p.code.as_deref(), &p.lines)
                    .await
                    .map_err(|e| match e {
                        crate::infrastructure::http::RedeemError::Refused(_) => AppError::Conflict(
                            "PROMO_ALREADY_USED: this code was spent on another booking since the quote — get a new quote".into(),
                        ),
                        crate::infrastructure::http::RedeemError::CreditChanged => AppError::Conflict(
                            "CREDIT_CHANGED: your account credit was used on another booking since the quote — get a new quote".into(),
                        ),
                        crate::infrastructure::http::RedeemError::Unavailable(m) => {
                            AppError::ServiceUnavailable(format!("Promotions is unavailable, so the discounted quote cannot be booked: {m}"))
                        }
                    })?;
                true
            }
        };

        // Everything from here to the saved row either succeeds or gives the
        // code and credit back: a booking that never exists must not cost the
        // customer their month's code or their balance.
        let persisted: AppResult<()> = async {
        if payment_status == PaymentRequirement::AwaitingPayment {
            let amount_cents = verified_amount_cents
                .expect("AwaitingPayment always comes with an amount: a verified quote's or the card charge");
            let currency = verified_currency
                .expect("AwaitingPayment always comes with a currency: a verified quote's or the card charge");
            // Same invariant as above: both a quote_token and a card choice
            // were refused earlier without `self.payment`.
            let payment = self.payment.as_ref().expect(
                "payment_status AwaitingPayment implies self.payment is Some — enforced \
                 by the early guard in create()"
            );
            let return_url = format!(
                "{}/payment/return?shipment_id={}",
                payment.shipment_return_url_base.trim_end_matches('/'),
                shipment.id,
            );
            let intent = payment.client
                .create_shipping_fee_intent(cmd.tenant_id, shipment.id.inner(), amount_cents, &currency, &return_url)
                .await
                .map_err(|e| {
                    if !cmd.pay_by_card {
                        return AppError::Internal(e);
                    }
                    tracing::warn!(error = %e, shipment_id = %shipment.id, "card page could not be opened");
                    AppError::ServiceUnavailable(
                        "Card payment is not available right now. Try again or choose cash".into(),
                    )
                })?;
            shipment.payment_intent_id = Some(intent.intent_id);
            if cmd.pay_by_card {
                extras.checkout_url = Some(intent.checkout_url.clone());
            }
            checkout_url = Some(intent.checkout_url);
        }

        // ── Persist ───────────────────────────────────────────────────────────
        // Only now, once quote verification and any payment intent creation
        // have succeeded, so nothing is ever saved half-built (e.g.
        // AwaitingPayment without a payment_intent_id). Still before the
        // publishes below, so a published event always implies a stored row.
        self.repo.save_booking(&shipment, &extras, &pieces).await.map_err(|e| {
            tracing::error!(error = ?e, "shipment_repo.save_booking failed");
            AppError::Internal(e)
        })?;
        tracing::info!(step = "shipment_saved", "create");
        Ok(())
        }
        .await;
        if let Err(e) = persisted {
            if spent_code {
                if let Some(client) = &self.promotions {
                    client.release(shipment.id.inner()).await;
                }
            }
            if spent_points {
                self.discounter.release(shipment.id.inner()).await;
            }
            return Err(e);
        }

        // ── Stamp the opening timeline milestones ─────────────────────────────
        // A successful booking is received (`created` → pending) and validated +
        // AWB-issued (`confirmed`) synchronously. Both are stamped now so the
        // admin and customer timelines show a date/time/location for the earliest
        // steps. The stored status stays Pending (booking awaiting dispatch);
        // `confirmed` is a timeline milestone, not a status change here.
        // Runs after `save()`, not before: `shipment_events.shipment_id` carries
        // a FK to `shipments(id)` (migration 0002), so stamping first would fail
        // the constraint on every booking. Best-effort regardless: a timeline
        // write must never fail shipment creation.
        let actor_type = if shipment.booked_by_customer { "customer" } else { "merchant" };
        let pickup_city = Some(shipment.origin.city.clone());
        if let Err(e) = self.repo.record_event(NewShipmentEvent {
            shipment_id: shipment.id.clone(),
            tenant_id:   cmd.tenant_id,
            event_type:  "created".into(),
            from_status: None,
            to_status:   "pending".into(),
            actor_type:  actor_type.into(),
            location:    pickup_city.clone(),
        }).await {
            tracing::warn!(error = %e, shipment_id = %shipment.id, "created timeline event failed (non-fatal)");
        }
        if let Err(e) = self.repo.record_event(NewShipmentEvent {
            shipment_id: shipment.id.clone(),
            tenant_id:   cmd.tenant_id,
            event_type:  "confirmed".into(),
            from_status: Some("pending".into()),
            to_status:   "confirmed".into(),
            actor_type:  "system".into(),
            location:    pickup_city,
        }).await {
            tracing::warn!(error = %e, shipment_id = %shipment.id, "confirmed timeline event failed (non-fatal)");
        }

        // ── How it was described ──────────────────────────────────────────────
        // Measurement only, and best-effort: a booking never fails over it.
        if let Some(intake) = cmd.intake.as_ref().and_then(crate::application::commands::IntakeInput::to_store) {
            if let Err(e) = self.repo.record_intake(cmd.tenant_id, shipment.id.inner(), intake).await {
                tracing::warn!(error = %e, shipment_id = %shipment.id, "intake record failed (non-fatal)");
            }
        }

        // ── Publish the lifecycle events ──────────────────────────────────────
        // An unpaid shipment's stay held until payment captures. Otherwise a
        // failed publish never fails the booking: the sweep sends them again.
        if payment_status != PaymentRequirement::AwaitingPayment {
            if let Err(e) = self.send_held(&shipment).await {
                tracing::warn!(error = %e, shipment_id = %shipment.id, "events not published, kept to be sent again");
            }
        }

        tracing::info!(
            shipment_id  = %shipment.id,
            awb          = %master_awb,
            piece_count,
            service_type = service_type.as_str(),
            "Shipment created"
        );
        Ok(CreateShipmentResult { shipment, checkout_url, fee, discounts_unavailable })
    }

    /// What cancelling now would cost: all that was paid online once the
    /// parcel was collected, before that the policy's tier on the booked total,
    /// and on a whole-home move the survey deposit it keeps on top. One
    /// calculation for the preview and the cancellation both.
    pub async fn cancellation_quote(
        &self,
        shipment: &Shipment,
        now: chrono::DateTime<Utc>,
    ) -> AppResult<(crate::domain::value_objects::cancellation_policy::CancellationQuote, i64)> {
        use crate::domain::value_objects::home_move::{home_retention_bps, survey_retained_cents};
        let id = shipment.id.inner();
        // Only what was paid online can be kept. By its timeline too: it may
        // have been given another status since the pickup.
        if shipment.payment_status == PaymentRequirement::Paid
            && (was_collected(shipment.status)
                || self.repo.reached(id, &COLLECTED).await.map_err(AppError::Internal)?)
        {
            return Ok((quote_collected(shipment.booking_amount_cents), 0));
        }
        let mut quote = quote_cancellation(&self.cancellation_policy, shipment.scheduled_pickup_at, now, shipment.booking_amount_cents);
        if shipment.service_type != ServiceType::HomeMove {
            return Ok((quote, 0));
        }
        let Some(survey) = self.repo.home_survey(shipment.id.inner()).await.map_err(AppError::Internal)? else {
            return Ok((quote, 0));
        };
        let kept = survey_retained_cents(
            survey.survey_cents,
            survey.survey_at,
            survey.submitted,
            now,
            self.home_rates.survey_refund_until_hours,
        );
        if kept > 0 {
            let total = shipment.booking_amount_cents.unwrap_or(0);
            quote.retention_bps = home_retention_bps(quote.retention_bps, kept, total);
            quote.fee_cents = shipment
                .booking_amount_cents
                .map(|b| (i128::from(b.max(0)) * i128::from(quote.retention_bps) / 10_000) as i64);
            quote.refund_cents = shipment.booking_amount_cents.zip(quote.fee_cents).map(|(b, f)| b.max(0) - f);
        }
        Ok((quote, kept))
    }

    async fn move_status(&self, shipment: &Shipment, change: StatusChange) -> AppResult<()> {
        if self.repo.save_status(shipment, change).await.map_err(AppError::Internal)? {
            return Ok(());
        }
        Err(just_changed())
    }

    pub async fn cancel(&self, cmd: CancelShipmentCommand) -> AppResult<()> {
        let id = ShipmentId::from_uuid(cmd.shipment_id);
        let mut shipment = self.repo.find_by_id(&id).await.map_err(AppError::Internal)?
            .ok_or(AppError::NotFound { resource: "Shipment", id: cmd.shipment_id.to_string() })?;
        // Before the status check, so a refusal cannot leak whether the id exists.
        authorize_shipment(&cmd.acting_as, &shipment)?;

        if !shipment.can_cancel() {
            return Err(AppError::BusinessRule(
                format!("Cannot cancel shipment in status {:?}", shipment.status),
            ));
        }
        self.refuse_if_booked(&shipment).await?;

        let data = self.priced_cancellation(&shipment, &cmd.reason).await?;
        let change = StatusChange::by("status_changed", &cmd.acting_as);
        if !self.save_cancelled(&mut shipment, change, data).await? {
            return Err(just_changed());
        }
        Ok(())
    }

    /// What `shipment.cancelled` says about the money.
    ///
    /// Every cancellation is priced, even when the price is nothing. An
    /// unscheduled one carries no retention, which payments reads as a full
    /// refund: exactly what every cancellation was before the policy existed.
    async fn priced_cancellation(&self, shipment: &Shipment, reason: &str) -> AppResult<serde_json::Value> {
        let mut data = serde_json::json!({ "shipment_id": shipment.id.inner(), "reason": reason });
        let (quote, survey_kept) = self.cancellation_quote(shipment, Utc::now()).await?;
        if survey_kept > 0 {
            // Inside the retention above; stated apart so the lead's survey
            // pay can be traced to it.
            data["survey_retained_cents"] = serde_json::json!(survey_kept);
        }
        if quote.tier != CancelTier::Unscheduled {
            data["retention_bps"] = serde_json::json!(quote.retention_bps);
            data["cancellation_tier"] = serde_json::json!(quote.tier.as_str());
            data["policy_version"] = serde_json::json!(shipment
                .cancellation_policy_version
                .as_deref()
                .unwrap_or(&self.cancellation_policy.version));
        }
        Ok(data)
    }

    /// Whether the driver did what a card order paid for: a packing visit
    /// delivered, a box collected. The partner is owed for it from then on, even
    /// if a later visit fails or is planned again.
    async fn card_job_done(&self, shipment: &Shipment) -> AppResult<bool> {
        let id = shipment.id.inner();
        // Only a box order to be paid by card has a bank page.
        if self.repo.checkout_url(id).await.map_err(AppError::Internal)?.is_none() {
            return Ok(false);
        }
        let (steps, now): (&[&str], bool) = if shipment.service_type == ServiceType::PackingDelivery {
            let now = matches!(shipment.status, ShipmentStatus::Delivered | ShipmentStatus::PartialDelivery);
            (&["delivered", "partial_delivery"], now)
        } else {
            (&COLLECTED, was_collected(shipment.status))
        };
        Ok(now || self.repo.reached(id, steps).await.map_err(AppError::Internal)?)
    }

    /// A cancellation returns the card money, which must not happen once the
    /// partner is owed its share.
    async fn refuse_if_booked(&self, shipment: &Shipment) -> AppResult<()> {
        if shipment.payment_status == PaymentRequirement::Paid && self.card_job_done(shipment).await? {
            return Err(AppError::BusinessRule(
                "This card order was already carried out, so it cannot be cancelled. The office must handle a refund."
                    .into(),
            ));
        }
        Ok(())
    }

    /// Ends a visit that failed, so that it cannot be planned again. Its
    /// `shipment.cancelled` states no retention: payments returns all of it.
    /// Nothing happens to one already cancelled.
    pub async fn cancel_failed_visit(
        &self,
        shipment_id: uuid::Uuid,
        reason: &str,
        acting_as: &ActingAs,
    ) -> AppResult<()> {
        let id = ShipmentId::from_uuid(shipment_id);
        let mut shipment = self.repo.find_by_id(&id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Shipment", id: shipment_id.to_string() })?;
        authorize_shipment(acting_as, &shipment)?;
        let planned = || AppError::BusinessRule(
            "A visit is already planned for this order, so it cannot be cancelled now".into(),
        );
        match shipment.status {
            ShipmentStatus::Cancelled => return Ok(()),
            ShipmentStatus::Failed | ShipmentStatus::Returned => {}
            _ => return Err(planned()),
        }
        self.refuse_if_booked(&shipment).await?;
        let change = StatusChange::by("status_changed", acting_as);
        // No retention: all of it goes back.
        let data = serde_json::json!({ "shipment_id": shipment_id, "reason": reason });
        if !self.save_cancelled(&mut shipment, change, data).await? {
            return Err(planned());
        }
        Ok(())
    }

    /// Cancels a shipment from the status it was read in and tells dispatch, the
    /// driver, payments and promotions, with `data` as `shipment.cancelled`.
    /// `false`: it has left that status, and nothing was written.
    async fn save_cancelled(
        &self,
        shipment: &mut Shipment,
        change: StatusChange,
        data: serde_json::Value,
    ) -> AppResult<bool> {
        let payload = serde_json::to_value(cancelled_event(shipment, data))
            .map_err(|e| AppError::Internal(e.into()))?;
        let only_from = Some(shipment.status);
        shipment.status     = ShipmentStatus::Cancelled;
        shipment.updated_at = Utc::now();
        let change = StatusChange { only_from, cancel_event: Some(payload.clone()), ..change };
        if !self.repo.save_status(shipment, change).await.map_err(AppError::Internal)? {
            return Ok(false);
        }
        if !self.repo.outboxes_cancellations() {
            self.publisher
                .publish(topics::SHIPMENT_CANCELLED, &shipment.id.to_string(), &payload.to_string())
                .await
                .map_err(AppError::Internal)?;
        }
        Ok(true)
    }

    /// Cancels an order still waiting for its payment and announces it. `false`:
    /// it was paid, changed to cash or moved on first.
    pub(crate) async fn cancel_unpaid(&self, shipment: &Shipment, reason: &str) -> anyhow::Result<bool> {
        let data = serde_json::json!({ "shipment_id": shipment.id.inner(), "reason": reason });
        let payload = serde_json::to_value(cancelled_event(shipment, data))?;
        if !self.repo.cancel_unpaid(shipment.id.inner(), payload.clone()).await? {
            return Ok(false);
        }
        if !self.repo.outboxes_cancellations() {
            self.publisher
                .publish(topics::SHIPMENT_CANCELLED, &shipment.id.to_string(), &payload.to_string())
                .await?;
        }
        Ok(true)
    }

    /// Publishes the dispatch events a shipment still holds, then
    /// drops them. Nothing is sent for one still unpaid, or no longer waiting to
    /// be picked up. Sending twice sends the same events.
    pub async fn release_held(&self, shipment_id: uuid::Uuid) -> anyhow::Result<()> {
        let Some(shipment) = self.repo.find_by_id(&ShipmentId::from_uuid(shipment_id)).await? else {
            return Ok(());
        };
        if !matches!(shipment.status, ShipmentStatus::Pending | ShipmentStatus::Confirmed)
            || shipment.payment_status == PaymentRequirement::AwaitingPayment
        {
            return Ok(());
        }
        self.send_held(&shipment).await
    }

    /// Publishes the events held on a shipment and drops them once all are out.
    /// All three are tried even when one fails, and only that one is kept.
    async fn send_held(&self, shipment: &Shipment) -> anyhow::Result<()> {
        let Some(events) = shipment.pending_dispatch_events.as_ref() else {
            return Ok(());
        };
        let shipment_id = shipment.id.inner();

        let awb_key = shipment.awb.as_str().to_string();
        let shipment_key = shipment_id.to_string();
        let (mut sent, mut failures) = (Vec::new(), Vec::new());
        for (topic, key, data_key) in [
            (topics::AWB_ISSUED, &awb_key, "awb_issued"),
            (topics::SHIPMENT_CREATED, &shipment_key, "shipment_created"),
            (topics::SHIPMENT_CONFIRMED, &shipment_key, "shipment_confirmed"),
        ] {
            // Sent by an earlier try.
            let Some(payload) = events.get(data_key) else { continue };
            match self.publisher.publish(topic, key, &payload.to_string()).await {
                Ok(()) => sent.push(data_key),
                Err(e) => {
                    tracing::error!(shipment_id = %shipment_id, topic, error = %e, "held dispatch event not published");
                    failures.push(topic);
                }
            }
        }
        if !failures.is_empty() && !sent.is_empty() {
            self.repo.forget_held(shipment_id, &sent).await?;
        }
        anyhow::ensure!(
            failures.is_empty(),
            "shipment {shipment_id}: held dispatch events not published ({failures:?}), kept to be sent again"
        );
        self.repo.clear_held(shipment_id).await
    }

    /// Sends the events of shipments booked or released before `older_than` ago
    /// whose publish did not happen. Returns how many were sent. Those booked over a
    /// day ago are left alone: see [`Self::report_stale_held`].
    pub async fn sweep_held_events(&self, older_than: chrono::Duration) -> AppResult<usize> {
        let held = self.repo.held(Utc::now() - older_than).await.map_err(AppError::Internal)?;
        let mut sent = 0;
        let mut failed_in_a_row = 0;
        for shipment_id in held {
            match self.release_held(shipment_id).await {
                Ok(()) => {
                    sent += 1;
                    failed_in_a_row = 0;
                }
                Err(e) => {
                    tracing::error!(shipment_id = %shipment_id, error = %e, "sweep: held events still not sent");
                    failed_in_a_row += 1;
                    if failed_in_a_row == BROKER_DOWN_AFTER {
                        break;
                    }
                }
            }
        }
        Ok(sent)
    }

    /// Names the shipments the sweep no longer sends for their age, so that
    /// somebody looks at them.
    pub async fn report_stale_held(&self) -> AppResult<()> {
        let (stale, ids) = self.repo.stale_held().await.map_err(AppError::Internal)?;
        if stale > 0 {
            tracing::error!(count = stale, shipment_ids = ?ids, "held dispatch events over a day old are not sent");
        }
        Ok(())
    }

    /// The customer of an unpaid card order pays cash instead. The bank page is
    /// closed first, so it cannot be paid afterwards.
    pub async fn switch_to_cash(&self, tenant_id: uuid::Uuid, shipment_id: uuid::Uuid) -> AppResult<()> {
        let not_found = || AppError::NotFound { resource: "Shipment", id: shipment_id.to_string() };
        let id = ShipmentId::from_uuid(shipment_id);
        let shipment = self.repo.find_by_id(&id).await.map_err(AppError::Internal)?
            .filter(|s| s.tenant_id.inner() == tenant_id)
            .ok_or_else(not_found)?;
        if shipment.status == ShipmentStatus::Cancelled {
            return Err(AppError::BusinessRule("This order is cancelled".into()));
        }
        match shipment.payment_status {
            PaymentRequirement::Paid => return Err(already_paid()),
            PaymentRequirement::NotRequired => {}
            PaymentRequirement::PaymentFailed => {
                return Err(AppError::BusinessRule("This order cannot be changed to cash".into()))
            }
            PaymentRequirement::AwaitingPayment => {
                let intent = shipment.payment_intent_id.ok_or_else(|| {
                    AppError::Internal(anyhow::anyhow!("shipment {shipment_id} awaits payment with no intent"))
                })?;
                // Only a box order the customer chose to pay by card has a page.
                if self.repo.checkout_url(shipment_id).await.map_err(AppError::Internal)?.is_none() {
                    return Err(AppError::BusinessRule("This order cannot be changed to cash".into()));
                }
                let unavailable = || AppError::ServiceUnavailable(
                    "The card payment could not be checked. Try again".into(),
                );
                let payment = self.payment.as_ref().ok_or_else(unavailable)?;
                match payment.client.close_intent(intent).await {
                    Ok(CloseOutcome::Closed) => {}
                    Ok(CloseOutcome::Paid) => return Err(already_paid()),
                    Err(e) => {
                        tracing::warn!(shipment_id = %shipment_id, error = %e, "change to cash: page not closed");
                        return Err(unavailable());
                    }
                }
                if !self.repo.to_cash(tenant_id, shipment_id, intent).await.map_err(AppError::Internal)? {
                    // Something else moved the order meanwhile.
                    let now = self.repo.find_by_id(&id).await.map_err(AppError::Internal)?.ok_or_else(not_found)?;
                    match now.payment_status {
                        PaymentRequirement::Paid => return Err(already_paid()),
                        PaymentRequirement::NotRequired => {}
                        _ => return Err(AppError::Conflict("The order has just changed. Check it and try again".into())),
                    }
                }
            }
        }
        // The order is cash now whatever happens here: the sweep sends what
        // does not go out.
        if let Err(e) = self.release_held(shipment_id).await {
            tracing::warn!(shipment_id = %shipment_id, error = %e, "change to cash: not yet announced");
        }
        Ok(())
    }

    /// Asks payments to return whatever was paid by card for a shipment. Safe to
    /// ask again, and when nothing was paid.
    pub async fn refund_card(&self, shipment_id: uuid::Uuid) -> AppResult<()> {
        let unavailable = || AppError::ServiceUnavailable("The card refund could not be requested. Try again".into());
        let payment = self.payment.as_ref().ok_or_else(unavailable)?;
        payment.client.refund_shipment(shipment_id).await.map_err(|e| {
            tracing::error!(shipment_id = %shipment_id, error = %e, "card refund request failed");
            unavailable()
        })
    }

    /// Cancels every shipment still `awaiting_payment` past `ttl_minutes`.
    /// Called by the periodic sweep in `bootstrap.rs`.
    ///
    /// A shipment that captures payment concurrently with this running is not
    /// double-handled: `find_awaiting_payment_older_than` only selects rows
    /// still `payment_status = 'awaiting_payment'`, and the payment-captured
    /// consumer moves a paid shipment to `Paid` before this sweep could see
    /// it. The payments service's own intent sweep also runs on a shorter
    /// interval than this TTL, so an expired intent normally cancels the
    /// shipment via `payment.intent.failed` well before this backstop fires.
    ///
    /// Pre-checks `can_cancel()` per row, the same pattern
    /// `payment_consumer::handle_failed` uses, rather than relying solely on
    /// `cancel()`'s own check: a shipment can legitimately move out of a
    /// cancellable status between the query above and this loop reaching it
    /// (e.g. a merchant-initiated cancel, or the captured-payment consumer,
    /// racing this sweep). That is a benign, expected race, not a failure —
    /// so it is skipped quietly here rather than falling into the
    /// `continue`-on-`Err` branch below, which is reserved for genuine
    /// failures (repo errors, publish errors) worth logging at `error!`.
    pub async fn sweep_expired_payments(&self, ttl_minutes: i64) -> AppResult<usize> {
        let cutoff = Utc::now() - chrono::Duration::minutes(ttl_minutes);
        let stale = self.repo.find_awaiting_payment_older_than(cutoff).await.map_err(AppError::Internal)?;
        let mut cancelled = 0usize;

        for shipment in stale {
            // Conditional at the database, not here: a capture that lands
            // between the query above and this write must win, and the row
            // read a moment ago cannot tell us whether that happened.
            match self.cancel_unpaid(&shipment, "payment_expired").await {
                Ok(true) => cancelled += 1,
                // Paid, already cancelled, or moved on: all benign races.
                Ok(false) => tracing::info!(shipment_id = %shipment.id, "sweep: shipment no longer awaiting payment, skipping"),
                Err(e) => tracing::error!(shipment_id = %shipment.id, error = ?e, "sweep: failed to cancel expired-payment shipment"),
            }
        }

        Ok(cancelled)
    }

    pub async fn reschedule(&self, cmd: RescheduleShipmentCommand) -> AppResult<()> {
        let id = ShipmentId::from_uuid(cmd.shipment_id);
        let mut shipment = self.repo.find_by_id(&id).await.map_err(AppError::Internal)?
            .ok_or(AppError::NotFound { resource: "Shipment", id: cmd.shipment_id.to_string() })?;
        authorize_shipment(&cmd.acting_as, &shipment)?;

        if !shipment.can_reschedule() {
            return Err(AppError::BusinessRule(
                format!("Cannot reschedule shipment in status {:?}", shipment.status),
            ));
        }

        // The store's own job retries or returns it; a second request would
        // send a driver for a parcel the hub does not have.
        if self.repo.store_holds(shipment.tenant_id.inner(), shipment.id.inner()).await.map_err(AppError::Internal)? {
            return Err(AppError::BusinessRule(
                "A MicroHub has the parcel. It will try the delivery again or return it.".into(),
            ));
        }

        // Reset status to Confirmed so dispatch can re-assign
        let only_from = Some(shipment.status);
        shipment.status     = ShipmentStatus::Confirmed;
        shipment.updated_at = Utc::now();
        self.move_status(&shipment, StatusChange { only_from, ..StatusChange::by("rescheduled", &cmd.acting_as) })
            .await?;

        let event = Event::new(
            "logisticos/order-intake",
            "shipment.rescheduled",
            shipment.tenant_id.inner(),
            serde_json::json!({
                "shipment_id":          shipment.id.inner(),
                "preferred_date":       cmd.preferred_date.to_string(),
                "preferred_time_slot":  cmd.preferred_time_slot,
                "reason":               cmd.reason,
            }),
        );
        let payload = serde_json::to_string(&event).map_err(|e| AppError::Internal(e.into()))?;
        // Fire-and-forget — Kafka unavailability must not prevent rescheduling.
        if let Err(e) = self.publisher
            .publish(topics::SHIPMENT_RESCHEDULED, &shipment.id.to_string(), &payload)
            .await
        {
            tracing::warn!(error = %e, shipment_id = %shipment.id, "ShipmentRescheduled event publish failed (non-fatal)");
        }

        Ok(())
    }

    pub async fn override_status(
        &self,
        shipment_id: uuid::Uuid,
        new_status: ShipmentStatus,
        actor: &str,
        acting_as: &ActingAs,
        reason: Option<String>,
    ) -> AppResult<()> {
        let id = ShipmentId::from_uuid(shipment_id);
        let shipment = self.repo.find_by_id(&id).await.map_err(AppError::Internal)?
            .ok_or(AppError::NotFound { resource: "Shipment", id: shipment_id.to_string() })?;
        authorize_shipment(acting_as, &shipment)?;

        let old_status = shipment.status;
        let change = StatusChange { reason, is_override: true, ..StatusChange::by("status_changed", acting_as) };
        // Only a box order to be paid by card has a bank page.
        if self.repo.checkout_url(shipment_id).await.map_err(AppError::Internal)?.is_some() {
            self.override_card_order(shipment, new_status, change).await?;
        } else {
            self.override_ordinary(shipment, new_status, change).await?;
        }

        tracing::info!(
            shipment_id = %shipment_id,
            old_status  = ?old_status,
            new_status  = ?new_status,
            actor,
            "Admin status override"
        );
        Ok(())
    }

    /// A status set by staff on any other shipment.
    async fn override_ordinary(
        &self,
        mut shipment: Shipment,
        new_status: ShipmentStatus,
        change: StatusChange,
    ) -> AppResult<()> {
        let old_status = shipment.status;
        // Dispatch and the driver app never take a cancelled shipment back, so
        // reopened it would wait for a driver for ever. A parcel the driver
        // still had can come back, and is then still a cancelled one.
        if !matches!(new_status, ShipmentStatus::Cancelled | ShipmentStatus::Returned)
            && (old_status == ShipmentStatus::Cancelled
                || self.repo.reached(shipment.id.inner(), &["cancelled"]).await.map_err(AppError::Internal)?)
        {
            return Err(AppError::BusinessRule(
                "A cancelled shipment cannot be reopened. Book it again.".into(),
            ));
        }
        // One that has ended has no driver to stop.
        let ended = matches!(
            old_status,
            ShipmentStatus::Delivered
                | ShipmentStatus::PartialDelivery
                | ShipmentStatus::Returned
                | ShipmentStatus::Cancelled
        );
        if new_status == ShipmentStatus::Cancelled && !ended {
            let data = self.priced_cancellation(&shipment, "Cancelled by staff").await?;
            return match self.save_cancelled(&mut shipment, change, data).await? {
                true => Ok(()),
                false => Err(just_changed()),
            };
        }
        shipment.status     = new_status;
        shipment.updated_at = Utc::now();
        self.move_status(&shipment, StatusChange { only_from: Some(old_status), ..change }).await
    }

    /// A status set by staff on a card order, which must not leave money taken
    /// for a cancelled order, or returned for a live one.
    async fn override_card_order(
        &self,
        mut shipment: Shipment,
        new_status: ShipmentStatus,
        change: StatusChange,
    ) -> AppResult<()> {
        let old_status = shipment.status;
        // Paid or not yet: its cancellation closed the bank page and returns the money.
        if old_status == ShipmentStatus::Cancelled && new_status != ShipmentStatus::Cancelled {
            return Err(AppError::BusinessRule(
                "This card order was cancelled, so it cannot be reopened. The customer must order again.".into(),
            ));
        }
        if new_status == ShipmentStatus::Cancelled && old_status != ShipmentStatus::Cancelled {
            self.refuse_if_booked(&shipment).await?;
            if !self.card_job_done(&shipment).await? {
                // No retention: all of it goes back.
                let data = serde_json::json!({ "shipment_id": shipment.id.inner(), "reason": "Cancelled by staff" });
                if self.save_cancelled(&mut shipment, change, data).await? {
                    return Ok(());
                }
                return Err(just_changed());
            }
        }
        shipment.status     = new_status;
        shipment.updated_at = Utc::now();
        self.move_status(&shipment, StatusChange { only_from: Some(old_status), ..change }).await
    }

    pub async fn bulk_create(&self, cmd: BulkCreateShipmentCommand) -> AppResult<BulkCreateResult> {
        let mut created = Vec::new();
        let mut failed  = Vec::new();

        for (i, row) in cmd.rows.into_iter().enumerate() {
            let reference = row.merchant_reference.clone();
            // A row that breaks the request's own rules fails alone, reported
            // against its index like any other bad row.
            if let Err(e) = validator::Validate::validate(&row) {
                failed.push(BulkRowError { row_index: i, merchant_reference: reference, error: e.to_string() });
                continue;
            }
            match self.create(row).await {
                Ok(result) => created.push(result.shipment.id.inner()),
                Err(e) => failed.push(BulkRowError {
                    row_index: i,
                    merchant_reference: reference,
                    error: e.to_string(),
                }),
            }
        }

        tracing::info!(created = created.len(), failed = failed.len(), "Bulk shipment creation complete");
        Ok(BulkCreateResult { created, failed })
    }
}

#[cfg(test)]
mod card_charge_tests {
    use super::*;

    fn price(currency: &str, amount_cents: i64) -> Price {
        let row = PriceRow { label: "Box".into(), note: String::new(), amount_cents };
        Price::new(currency, vec![row], Default::default())
    }

    #[test]
    fn a_card_is_charged_the_servers_price_or_the_packing_total() {
        let p = price("AED", 48_500);
        assert_eq!(card_charge(Some(&p), None), Some((48_500, "AED".into())));
        assert_eq!(card_charge(Some(&p), Some(12_500)), Some((12_500, "AED".into())));
    }

    #[test]
    fn nothing_to_charge_in_aed_is_no_card_payment() {
        assert_eq!(card_charge(None, None), None);
        assert_eq!(card_charge(Some(&price("AED", 0)), None), None);
        assert_eq!(card_charge(Some(&price("PHP", 48_500)), None), None);
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;
    use crate::application::commands::AddressInput;
    use crate::domain::value_objects::{GeocodedAddress, GeocodingRecord};
    use logisticos_types::{Address, Coordinates, GeocodeQuality};

    fn input(lat: Option<f64>, lng: Option<f64>) -> AddressInput {
        AddressInput {
            line1: "Marina Tower".into(), line2: None, barangay: None, city: "Dubai".into(),
            province: "Dubai".into(), postal_code: "00000".into(), country_code: "AE".into(),
            pin_lat: lat, pin_lng: lng, building: Some("Marina Tower".into()),
            unit: Some("1204".into()), area: Some("Dubai Marina".into()),
        }
    }

    fn geocoded() -> anyhow::Result<GeocodedAddress> {
        Ok(GeocodedAddress {
            address: Address {
                line1: "Marina Tower, Dubai".into(), line2: None, barangay: None, city: "Dubai".into(),
                province: "Dubai".into(), postal_code: "00000".into(), country_code: "AE".into(),
                coordinates: Some(Coordinates { lat: 25.0, lng: 55.0 }),
            },
            geocoding: GeocodingRecord {
                quality: GeocodeQuality::Street,
                source: Some("provider".into()),
                provider: Some("mapbox".into()),
                place_id: Some("p1".into()),
                confidence: Some("high".into()),
                geocoded_at: None,
            },
        })
    }

    #[test]
    fn pin_overrides_geocoder_and_marks_customer_pin() {
        let i = input(Some(25.0803), Some(55.1403));
        let pin = customer_pin(&i).expect("valid");
        let out = resolve_pinned(&i, pin, geocoded(), Utc::now()).expect("ok");
        assert_eq!(out.address.coordinates, Some(Coordinates { lat: 25.0803, lng: 55.1403 }));
        assert_eq!(out.address.line1, "Marina Tower, Dubai", "the geocoder still supplies the text");
        assert_eq!(out.geocoding.source.as_deref(), Some("customer_pin"));
        assert_eq!(out.geocoding.provider.as_deref(), Some("customer"));
        assert_eq!(out.geocoding.quality, GeocodeQuality::Street, "a pin does not raise quality");
        assert_eq!(out.geocoding.place_id, None);
        assert_eq!(out.geocoding.confidence, None);
        assert!(out.geocoding.geocoded_at.is_some());
    }

    #[test]
    fn pin_survives_a_geocoder_failure() {
        let i = input(Some(25.0803), Some(55.1403));
        let pin = customer_pin(&i).expect("valid");
        let out = resolve_pinned(&i, pin, Err(anyhow::anyhow!("down")), Utc::now()).expect("ok");
        assert_eq!(out.address.coordinates, Some(Coordinates { lat: 25.0803, lng: 55.1403 }));
        assert_eq!(out.geocoding.quality, GeocodeQuality::Unknown);
        assert_eq!(out.geocoding.source.as_deref(), Some("customer_pin"));
    }

    #[test]
    fn pin_with_only_one_coordinate_is_rejected() {
        assert!(customer_pin(&input(Some(25.0), None)).is_err());
        assert!(customer_pin(&input(None, Some(55.0))).is_err());
    }

    #[test]
    fn pin_out_of_range_is_rejected() {
        assert!(customer_pin(&input(Some(91.0), Some(55.0))).is_err());
        assert!(customer_pin(&input(Some(25.0), Some(-181.0))).is_err());
        assert!(customer_pin(&input(Some(f64::NAN), Some(55.0))).is_err());
        assert!(customer_pin(&input(Some(25.0), Some(f64::INFINITY))).is_err());
    }

    #[test]
    fn pin_at_zero_zero_is_rejected() {
        assert!(customer_pin(&input(Some(0.0), Some(0.0))).is_err());
    }

    #[test]
    fn booking_without_a_pin_is_unchanged() {
        let i = input(None, None);
        assert_eq!(customer_pin(&i), Ok(None));
        let out = resolve_pinned(&i, None, geocoded(), Utc::now()).expect("ok");
        assert_eq!(out.address.coordinates, Some(Coordinates { lat: 25.0, lng: 55.0 }));
        assert_eq!(out.geocoding.source.as_deref(), Some("provider"));
        assert_eq!(out.geocoding.place_id.as_deref(), Some("p1"));
        // and a geocoder failure is still the booking's failure
        assert!(resolve_pinned(&i, None, Err(anyhow::anyhow!("down")), Utc::now()).is_err());
    }

    #[test]
    fn a_request_without_pin_fields_still_deserializes() {
        let i: AddressInput = serde_json::from_value(serde_json::json!({
            "line1": "12345 Main", "city": "Manila", "province": "NCR",
            "postal_code": "1000", "country_code": "PH"
        })).expect("old clients unaffected");
        assert_eq!((i.pin_lat, i.pin_lng, i.building), (None, None, None));
    }

    #[test]
    fn address_part_over_100_chars_is_rejected() {
        let mut i = input(None, None);
        i.unit = Some("x".repeat(101));
        let e = check_address_parts(&i).expect_err("too long");
        assert!(e.contains("unit"), "names the field: {e}");
        i.unit = None;
        i.area = Some("x".repeat(101));
        assert!(check_address_parts(&i).expect_err("too long").contains("area"));
        i.area = None;
        i.building = Some("x".repeat(101));
        assert!(check_address_parts(&i).expect_err("too long").contains("building"));
    }

    #[test]
    fn address_part_of_100_arabic_chars_is_accepted() {
        let mut i = input(None, None);
        let arabic = "ب".repeat(100); // 200 bytes
        i.building = Some(arabic.clone());
        i.unit = Some(arabic.clone());
        i.area = Some(arabic);
        assert_eq!(check_address_parts(&i), Ok(()));
    }

    #[test]
    fn missing_address_parts_are_accepted() {
        let mut i = input(None, None);
        i.building = None;
        i.unit = None;
        i.area = None;
        assert_eq!(check_address_parts(&i), Ok(()));
    }
}
