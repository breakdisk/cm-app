use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;
use logisticos_types::TenantId;
use crate::domain::entities::{BookingPaymentStatus, BookingStatus, Carrier, CarrierId, MarketplaceBooking, SlaRecord, VehicleListing, ZoneSlaRow};

#[async_trait]
pub trait CarrierRepository: Send + Sync {
    async fn find_by_id(&self, id: &CarrierId) -> anyhow::Result<Option<Carrier>>;
    async fn find_by_code(&self, tenant_id: &TenantId, code: &str) -> anyhow::Result<Option<Carrier>>;
    /// Whether another carrier in the tenant holds this contact email, ignoring case.
    async fn contact_email_in_use(&self, tenant_id: &TenantId, email: &str, except: Option<&CarrierId>) -> anyhow::Result<bool>;
    async fn list(&self, tenant_id: &TenantId, limit: i64, offset: i64) -> anyhow::Result<Vec<Carrier>>;
    async fn list_active(&self, tenant_id: &TenantId) -> anyhow::Result<Vec<Carrier>>;
    async fn save(&self, carrier: &Carrier) -> anyhow::Result<()>;
}

/// Repository for per-shipment SLA commitment records.
/// Created by dispatch when a carrier is allocated; updated on delivery outcome.
#[async_trait]
pub trait SlaRecordRepository: Send + Sync {
    /// Persist a new SLA record (status = in_transit).
    async fn create(&self, record: &SlaRecord) -> anyhow::Result<()>;

    /// The tenant's latest SLA record for the shipment. Another tenant can hold
    /// a record against the same shipment id, so events are looked up with this.
    async fn find_for_tenant(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<Option<SlaRecord>>;

    /// Look up by shipment_id alone, for the gRPC call that carries no tenant.
    async fn find_by_shipment(&self, shipment_id: Uuid) -> anyhow::Result<Option<SlaRecord>>;

    /// Persist updated outcome fields (delivered_at, on_time, status, failure_reason).
    async fn save_outcome(&self, record: &SlaRecord) -> anyhow::Result<()>;

    /// Paginated history for a single carrier — used by partner portal detail view.
    async fn list_by_carrier(&self, carrier_id: Uuid, limit: i64, offset: i64) -> anyhow::Result<Vec<SlaRecord>>;

    /// Zone-level SLA aggregate for a carrier over a time window.
    /// Used by `GET /v1/carriers/:id/sla-summary`.
    async fn zone_summary(
        &self,
        carrier_id: Uuid,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> anyhow::Result<Vec<ZoneSlaRow>>;

    /// Aggregate failed SLA records by failure_reason for a carrier over a time
    /// window. Used by `GET /v1/carriers/breach-reasons` (partner-portal SLA page).
    async fn breach_reasons(
        &self,
        carrier_id: Uuid,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> anyhow::Result<Vec<BreachReasonRow>>;
}

#[derive(Debug, serde::Serialize)]
pub struct BreachReasonRow {
    pub reason: String,
    pub count:  i64,
}

/// Repository for the carrier marketplace — vehicle listings and spot bookings.
#[async_trait]
pub trait MarketplaceRepository: Send + Sync {
    // ── Listings ──────────────────────────────────────────────────────────────

    async fn create_listing(&self, listing: &VehicleListing) -> anyhow::Result<()>;
    async fn find_listing_by_id(&self, id: Uuid) -> anyhow::Result<Option<VehicleListing>>;
    async fn list_listings_by_carrier(
        &self,
        carrier_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<VehicleListing>>;
    /// Every listing in a tenant, across all carriers, newest first. Only the
    /// admin oversight route uses this; carrier-facing reads stay on
    /// `list_listings_by_carrier`.
    async fn list_listings_by_tenant(
        &self,
        tenant_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<VehicleListing>>;
    /// Total listings in a tenant -- the `total` that makes a paged
    /// `list_listings_by_tenant` honest about what it left out.
    async fn count_listings_by_tenant(&self, tenant_id: Uuid) -> anyhow::Result<i64>;
    async fn update_listing(&self, listing: &VehicleListing) -> anyhow::Result<()>;
    async fn delete_listing(&self, id: Uuid) -> anyhow::Result<bool>;

    // ── Bookings ──────────────────────────────────────────────────────────────

    /// Listings a merchant may book right now: active, inside their idle
    /// window, and big enough for the load. Tenant-scoped -- the buy side is
    /// the one marketplace read that deliberately crosses carriers, because
    /// choosing between them is the product. `only` keeps to those carriers,
    /// before `limit` is counted.
    async fn find_available_listings(
        &self,
        tenant_id:     Uuid,
        min_weight_kg: f32,
        size_class:    Option<&str>,
        at:            chrono::DateTime<chrono::Utc>,
        limit:         i64,
        only:          Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<VehicleListing>>;

    async fn create_booking(&self, booking: &MarketplaceBooking) -> anyhow::Result<()>;

    /// Writes back the intent id and checkout URL only.
    ///
    /// Its own method rather than a field on `save_booking`, because those two
    /// columns are set exactly once — between the row being inserted and the
    /// gateway call returning — and `save_booking` is the hot path every
    /// status transition runs through. Folding them in would mean every later
    /// save re-asserting a URL it has no business touching.
    async fn save_booking_payment_reference(&self, booking: &MarketplaceBooking) -> anyhow::Result<()>;

    /// The bookings a merchant placed, newest first. Scoped to the user, not
    /// the tenant: another merchant's freight rates and destinations are not
    /// theirs to read.
    async fn list_bookings_by_booker(
        &self,
        tenant_id: Uuid,
        user_id:   Uuid,
        limit:     i64,
        offset:    i64,
    ) -> anyhow::Result<Vec<MarketplaceBooking>>;

    /// Pending bookings whose carrier-response window may have run out. The
    /// window itself is per-booking, so this returns candidates and
    /// `MarketplaceBooking::response_window_expired` makes the decision.
    async fn list_pending_bookings(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>>;

    /// The booking a driver-ops completion event for `shipment_id` belongs to:
    /// one with a driver assigned, in a status that can still receive driver
    /// events, most recent first. `None` for an ordinary (non-marketplace)
    /// shipment.
    async fn find_booking_for_driver_event(&self, shipment_id: Uuid) -> anyhow::Result<Option<MarketplaceBooking>>;
    /// Accepted bookings with a driver chosen that dispatch has not taken yet.
    /// Refusal codes in `dispatch_error` stop retries; `DISPATCH_UNAVAILABLE`
    /// keeps retrying.
    async fn list_bookings_awaiting_dispatch(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>>;
    /// Rejected/cancelled bookings whose dispatch hold was placed and never released.
    /// Operator cancels are excluded: their release is retried by hand, because
    /// the sweeper's held-only release would record one that did not happen on a
    /// dispatched shipment.
    async fn list_bookings_awaiting_hold_release(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>>;
    /// Narrow write: stamp `hold_released_at` only if still NULL. Never touches
    /// other columns, so it cannot clobber a concurrent compare-and-set write.
    /// Returns whether a row was updated.
    async fn mark_hold_released(&self, tenant_id: Uuid, booking_id: Uuid, at: DateTime<Utc>) -> anyhow::Result<bool>;
    /// Narrow write after the dispatch network call. Only touches the dispatch
    /// columns (and `driver_id`, to the driver dispatch actually assigned), and
    /// only while the booking still has `expected_driver_id` and has not been
    /// dispatched, so it can never clobber a concurrent change of driver or any
    /// other compare-and-set write. `dispatch_error` is always written (NULL
    /// clears it); the other dispatch fields keep their value when `None`.
    /// Returns whether a row was updated.
    #[allow(clippy::too_many_arguments)]
    async fn record_dispatch_outcome(
        &self,
        tenant_id: Uuid,
        booking_id: Uuid,
        expected_driver_id: Uuid,
        actual_driver_id: Uuid,
        assignment_id: Option<Uuid>,
        dispatched_at: Option<DateTime<Utc>>,
        dispatch_error: Option<String>,
    ) -> anyhow::Result<bool>;
    /// Narrow compare-and-set for a change of driver: only an `accepted`,
    /// not-yet-dispatched booking. Clears `dispatch_error`. Switching to no driver
    /// (`None`) needs a stored dispatch refusal. Returns whether a
    /// row was updated.
    async fn set_booking_driver(&self, tenant_id: Uuid, booking_id: Uuid, driver_id: Option<Uuid>) -> anyhow::Result<bool>;
    /// Narrow compare-and-set for a pickup / delivery transition: writes ONLY
    /// the lifecycle and evidence columns of `b` (status, pickup and delivery
    /// stamps, `pop_id`, `pod_id`, `updated_at`), and only while the stored row
    /// is still at `expected_status`. Evidence columns never overwrite an
    /// existing value with NULL. Dispatch, payment and dispute columns are not
    /// touched, so a concurrent dispatch-sweeper or change-of-driver write
    /// cannot be clobbered. Returns whether a row was updated.
    async fn transition_lifecycle(&self, b: &MarketplaceBooking, expected_status: &BookingStatus) -> anyhow::Result<bool>;
    /// Narrow compare-and-set for a dispute or its resolution: writes ONLY
    /// `status`, the dispute / resolution columns, `delivered_at` (never over an
    /// existing value: a resolution as delivered stamps it only when NULL) and
    /// `updated_at`, and only while the stored row is still at
    /// `expected_status`. Dispatch, payment, pickup and evidence columns are not
    /// touched. Returns whether a row was updated.
    async fn transition_dispute(&self, b: &MarketplaceBooking, expected_status: &BookingStatus) -> anyhow::Result<bool>;
    /// Narrow write for a driver event that arrives after the booking moved on:
    /// fills `pop_id` / `pod_id` / `delivered_at` only where they are still NULL,
    /// whatever the status. Returns whether the booking exists.
    async fn fill_late_evidence(
        &self,
        tenant_id: Uuid,
        booking_id: Uuid,
        pop_id: Option<Uuid>,
        pod_id: Option<Uuid>,
        delivered_at: Option<DateTime<Utc>>,
    ) -> anyhow::Result<bool>;
    /// Taken before every assign call to dispatch. Stamps the attempt and
    /// returns true only while the booking is still accepted, on `driver_id`
    /// and not dispatched. Does not touch `updated_at`.
    async fn claim_dispatch_attempt(&self, tenant_id: Uuid, booking_id: Uuid, driver_id: Uuid) -> anyhow::Result<bool>;
    /// Narrow compare-and-set `accepted -> cancelled` by an operator: writes
    /// only `status`, `payment_status`, the admin-cancel columns, `refund_due`
    /// and `updated_at`, and only while the row is still accepted, not picked
    /// up, at `expected_payment`, with no assign attempted inside
    /// `DISPATCH_ATTEMPT_WINDOW_SECS`. Returns whether a row was updated.
    async fn transition_admin_cancel(
        &self,
        b: &MarketplaceBooking,
        expected_payment: BookingPaymentStatus,
    ) -> anyhow::Result<bool>;
    async fn find_booking_by_id(&self, id: Uuid) -> anyhow::Result<Option<MarketplaceBooking>>;
    async fn list_bookings_by_carrier(
        &self,
        carrier_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<MarketplaceBooking>>;
    /// Every booking in a tenant, across all carriers, newest first. Admin
    /// oversight only.
    async fn list_bookings_by_tenant(
        &self,
        tenant_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<MarketplaceBooking>>;
    /// Total bookings `list_bookings_by_tenant` can return for the tenant.
    /// Counts the same set the list pages over: bookings the carrier has not
    /// been offered yet (an online hold still pending) are in neither.
    async fn count_bookings_by_tenant(&self, tenant_id: Uuid) -> anyhow::Result<i64>;
    async fn save_booking(&self, booking: &MarketplaceBooking) -> anyhow::Result<()>;

    /// Compare-and-set: writes `booking` only if the stored row is still at
    /// `expected_status` and `expected_payment`. Returns `false` (nothing
    /// written) when it is not, i.e. someone else moved the booking since it
    /// was read. Every transition out of `Pending` that moves money goes
    /// through this, so two racing callers cannot both win. No row lock is held
    /// across the provider call: the guard lives in the single UPDATE.
    async fn transition_booking(
        &self,
        booking: &MarketplaceBooking,
        expected_status: &BookingStatus,
        expected_payment: BookingPaymentStatus,
    ) -> anyhow::Result<bool>;
}
