//! In-memory doubles and an `AppState` builder shared by the HTTP and MCP
//! tests. Test-only: nothing here is compiled into the service binary.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;
use logisticos_auth::jwt::JwtService;
use logisticos_errors::{AppError, AppResult};
use logisticos_events::producer::KafkaProducer;
use logisticos_types::TenantId;
use uuid::Uuid;

use crate::application::services::{CarrierService, MarketplaceService, ShipmentDirectory, ShipmentOwner};
use crate::application::services::service_gate::ServiceGate;
use crate::domain::entities::{
    BookingStatus, Carrier, CarrierId, CarrierStatus, MarketplaceBooking, SlaRecord, VehicleListing, ZoneSlaRow,
};
use crate::domain::repositories::{
    BreachReasonRow, CarrierRepository, MarketplaceRepository, SlaRecordRepository,
};
use crate::infrastructure::adapters::AdapterRegistry;
use crate::infrastructure::compliance_client::{PartnerDocument, PartnerDocuments};
use crate::infrastructure::identity_client::IdentityClient;
use crate::infrastructure::{external::ExternalCarrierClient, messaging::CarrierPublisher};
use crate::domain::box_rates::BoxRates;
use crate::domain::partner_services::{Country, Facts, PartnerService, ProofRule, Service, ServiceEvent, Status};
use crate::infrastructure::db::partner_service_repo::{
    reason_of_move, Application, OpenWork, LIST_LIMIT,
};
use crate::infrastructure::db::{
    BoxRateRepository, CarrierBookingRecord, CarrierBookingStore, PartnerServiceRepository, StoredBoxRates,
};
use crate::AppState;

#[derive(Default)]
pub struct Carriers(pub Mutex<Vec<Carrier>>);

#[async_trait]
impl CarrierRepository for Carriers {
    async fn find_by_id(&self, id: &CarrierId) -> anyhow::Result<Option<Carrier>> {
        Ok(self.0.lock().unwrap().iter().find(|c| c.id == *id).cloned())
    }
    async fn find_by_code(&self, _t: &TenantId, _c: &str) -> anyhow::Result<Option<Carrier>> { Ok(None) }
    async fn contact_email_in_use(&self, t: &TenantId, e: &str, except: Option<&CarrierId>) -> anyhow::Result<bool> {
        Ok(self.0.lock().unwrap().iter().any(|c| {
            c.tenant_id == *t && Some(&c.id) != except && c.contact_email.eq_ignore_ascii_case(e)
        }))
    }
    async fn list(&self, _t: &TenantId, _l: i64, _o: i64) -> anyhow::Result<Vec<Carrier>> { Ok(vec![]) }
    async fn list_active(&self, t: &TenantId) -> anyhow::Result<Vec<Carrier>> {
        Ok(self.0.lock().unwrap().iter()
            .filter(|c| c.tenant_id == *t && c.status == CarrierStatus::Active)
            .cloned()
            .collect())
    }
    async fn save(&self, c: &Carrier) -> anyhow::Result<()> {
        let mut all = self.0.lock().unwrap();
        all.retain(|x| x.id != c.id);
        all.push(c.clone());
        Ok(())
    }
}

/// `(tenant, shipment, booking, carrier, driver)`.
pub type DispatchCall = (Uuid, Uuid, Uuid, Uuid, Uuid);

/// Records every call and answers from a script; permissive by default.
#[derive(Default)]
pub struct FakeDispatch {
    pub holds:        Mutex<Vec<(Uuid, Uuid, Uuid)>>,
    pub releases:     Mutex<Vec<(Uuid, Uuid, Uuid)>>,
    /// `release_ended_booking` calls, and `Some(code)` to refuse them.
    pub ended_releases: Mutex<Vec<(Uuid, Uuid, Uuid)>>,
    pub refuse_ended:   Mutex<Option<String>>,
    /// `can_end_booking` calls, `Some(code)` to refuse, or down.
    pub can_ends:       Mutex<Vec<(Uuid, Uuid, Uuid)>>,
    pub refuse_can_end: Mutex<Option<String>>,
    pub can_end_down:   std::sync::atomic::AtomicBool,
    /// `Some(code)` -> `place_hold` is refused with that code.
    pub refuse_hold:  Mutex<Option<String>>,
    pub hold_down:    std::sync::atomic::AtomicBool,
    /// Fail this many `release_hold` calls (as unavailable), then succeed.
    pub release_fail_first: std::sync::atomic::AtomicUsize,
    /// `(tenant, shipment, booking, carrier, driver)` of every validate / assign call.
    pub validates:    Mutex<Vec<DispatchCall>>,
    pub assigns:      Mutex<Vec<DispatchCall>>,
    /// `Some(code)` -> validate / assign is refused with that code.
    pub refuse_validate: Mutex<Option<String>>,
    pub refuse_assign:   Mutex<Option<String>>,
    pub validate_down:   std::sync::atomic::AtomicBool,
    pub assign_down:     std::sync::atomic::AtomicBool,
    /// `Some(d)` -> assign answers that the assignment is on driver `d`
    /// (dispatch's idempotent repeat for a booking it already assigned).
    pub assign_reports_driver: Mutex<Option<Uuid>>,
}

#[async_trait]
impl crate::application::services::MarketplaceDispatch for FakeDispatch {
    async fn place_hold(&self, t: Uuid, s: Uuid, b: Uuid) -> Result<(), crate::application::services::DispatchCallError> {
        use crate::application::services::DispatchCallError as E;
        if self.hold_down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(E::Unavailable(anyhow::anyhow!("dispatch down")));
        }
        if let Some(code) = self.refuse_hold.lock().unwrap().clone() { return Err(E::Refused(code)); }
        self.holds.lock().unwrap().push((t, s, b));
        Ok(())
    }
    async fn release_hold(&self, t: Uuid, s: Uuid, b: Uuid) -> Result<(), crate::application::services::DispatchCallError> {
        use std::sync::atomic::Ordering::SeqCst;
        let left = self.release_fail_first.load(SeqCst);
        if left > 0 {
            self.release_fail_first.store(left - 1, SeqCst);
            return Err(crate::application::services::DispatchCallError::Unavailable(anyhow::anyhow!("dispatch down")));
        }
        self.releases.lock().unwrap().push((t, s, b));
        Ok(())
    }
    async fn release_ended_booking(&self, t: Uuid, s: Uuid, b: Uuid) -> Result<(), crate::application::services::DispatchCallError> {
        use std::sync::atomic::Ordering::SeqCst;
        use crate::application::services::DispatchCallError as E;
        let left = self.release_fail_first.load(SeqCst);
        if left > 0 {
            self.release_fail_first.store(left - 1, SeqCst);
            return Err(E::Unavailable(anyhow::anyhow!("dispatch down")));
        }
        if let Some(code) = self.refuse_ended.lock().unwrap().clone() { return Err(E::Refused(code)); }
        self.ended_releases.lock().unwrap().push((t, s, b));
        Ok(())
    }
    async fn can_end_booking(&self, t: Uuid, s: Uuid, b: Uuid) -> Result<(), crate::application::services::DispatchCallError> {
        use crate::application::services::DispatchCallError as E;
        if self.can_end_down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(E::Unavailable(anyhow::anyhow!("dispatch down")));
        }
        if let Some(code) = self.refuse_can_end.lock().unwrap().clone() { return Err(E::Refused(code)); }
        self.can_ends.lock().unwrap().push((t, s, b));
        Ok(())
    }
    async fn validate_driver(&self, t: Uuid, s: Uuid, b: Uuid, c: Uuid, d: Uuid) -> Result<(), crate::application::services::DispatchCallError> {
        use crate::application::services::DispatchCallError as E;
        self.validates.lock().unwrap().push((t, s, b, c, d));
        if self.validate_down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(E::Unavailable(anyhow::anyhow!("dispatch down")));
        }
        if let Some(code) = self.refuse_validate.lock().unwrap().clone() { return Err(E::Refused(code)); }
        Ok(())
    }
    async fn assign_driver(&self, t: Uuid, s: Uuid, b: Uuid, c: Uuid, d: Uuid) -> Result<crate::application::services::AssignedDispatch, crate::application::services::DispatchCallError> {
        use crate::application::services::DispatchCallError as E;
        self.assigns.lock().unwrap().push((t, s, b, c, d));
        if self.assign_down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(E::Unavailable(anyhow::anyhow!("dispatch down")));
        }
        if let Some(code) = self.refuse_assign.lock().unwrap().clone() { return Err(E::Refused(code)); }
        let driver_id = self.assign_reports_driver.lock().unwrap().unwrap_or(d);
        Ok(crate::application::services::AssignedDispatch { assignment_id: Uuid::new_v4(), driver_id })
    }
}

tokio::task_local! {
    /// `(tenant, user)` of the booking being placed, for `OwnedByBooker`.
    pub static BOOKER: (Uuid, Uuid);
}

/// The tracking number `OwnedByBooker` shipments carry.
pub const SHIPMENT_AWB: &str = "CM-PH1-0000001X";

#[derive(Default, Clone)]
pub enum DirectoryAnswer {
    /// The shipment belongs to whoever is booking it (`BOOKER`); outside a
    /// `BOOKER` scope there is no such shipment.
    #[default]
    OwnedByBooker,
    Owned(ShipmentOwner),
    Missing,
    Down,
}

#[derive(Default)]
pub struct FakeDirectory(pub Mutex<DirectoryAnswer>);

impl FakeDirectory {
    pub fn answering(a: DirectoryAnswer) -> Arc<Self> {
        Arc::new(Self(Mutex::new(a)))
    }
}

#[async_trait]
impl ShipmentDirectory for FakeDirectory {
    async fn owner(&self, _shipment_id: Uuid) -> anyhow::Result<Option<ShipmentOwner>> {
        match self.0.lock().unwrap().clone() {
            DirectoryAnswer::OwnedByBooker => Ok(BOOKER
                .try_with(|&(tenant_id, merchant_id)| ShipmentOwner {
                    tenant_id, merchant_id, awb: SHIPMENT_AWB.into(),
                })
                .ok()),
            DirectoryAnswer::Owned(o) => Ok(Some(o)),
            DirectoryAnswer::Missing => Ok(None),
            DirectoryAnswer::Down => anyhow::bail!("order-intake down"),
        }
    }
}

pub struct NoSla;

#[async_trait]
impl SlaRecordRepository for NoSla {
    async fn create(&self, _r: &SlaRecord) -> anyhow::Result<()> { Ok(()) }
    async fn find_for_tenant(&self, _t: Uuid, _s: Uuid) -> anyhow::Result<Option<SlaRecord>> { Ok(None) }
    async fn find_by_shipment(&self, _s: Uuid) -> anyhow::Result<Option<SlaRecord>> { Ok(None) }
    async fn save_outcome(&self, _r: &SlaRecord) -> anyhow::Result<()> { Ok(()) }
    async fn list_by_carrier(&self, _c: Uuid, _l: i64, _o: i64) -> anyhow::Result<Vec<SlaRecord>> { Ok(vec![]) }
    async fn zone_summary(&self, _c: Uuid, _f: chrono::DateTime<Utc>, _t: chrono::DateTime<Utc>) -> anyhow::Result<Vec<ZoneSlaRow>> { Ok(vec![]) }
    async fn breach_reasons(&self, _c: Uuid, _f: chrono::DateTime<Utc>, _t: chrono::DateTime<Utc>) -> anyhow::Result<Vec<BreachReasonRow>> { Ok(vec![]) }
}

/// Slice a vector the way SQL `LIMIT .. OFFSET ..` would.
fn page<T>(all: Vec<T>, limit: i64, offset: i64) -> Vec<T> {
    all.into_iter()
        .skip(usize::try_from(offset.max(0)).unwrap_or(0))
        .take(usize::try_from(limit.max(0)).unwrap_or(0))
        .collect()
}

/// Consumes one of the counted failures, if any are left.
fn take_one(left: &std::sync::atomic::AtomicUsize) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    left.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok()
}

#[derive(Default)]
pub struct Market {
    pub listings: Mutex<Vec<VehicleListing>>,
    pub bookings: Mutex<Vec<MarketplaceBooking>>,
    /// The next N `find_booking_by_id` calls fail -- a database blip.
    pub fail_finds: std::sync::atomic::AtomicUsize,
    /// The next N `transition_booking` calls lose the compare-and-set.
    pub lose_transitions: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl MarketplaceRepository for Market {
    async fn create_listing(&self, l: &VehicleListing) -> anyhow::Result<()> {
        self.listings.lock().unwrap().push(l.clone());
        Ok(())
    }
    async fn find_listing_by_id(&self, id: Uuid) -> anyhow::Result<Option<VehicleListing>> {
        Ok(self.listings.lock().unwrap().iter().find(|l| l.id == id).cloned())
    }
    async fn list_listings_by_carrier(&self, _c: Uuid, _l: i64, _o: i64) -> anyhow::Result<Vec<VehicleListing>> { Ok(vec![]) }
    async fn list_listings_by_tenant(&self, t: Uuid, l: i64, o: i64) -> anyhow::Result<Vec<VehicleListing>> {
        let all = self.listings.lock().unwrap().iter().filter(|x| x.tenant_id == t).cloned().collect();
        Ok(page(all, l, o))
    }
    async fn count_listings_by_tenant(&self, t: Uuid) -> anyhow::Result<i64> {
        let n = self.listings.lock().unwrap().iter().filter(|x| x.tenant_id == t).count();
        Ok(i64::try_from(n).unwrap_or(i64::MAX))
    }
    async fn update_listing(&self, _l: &VehicleListing) -> anyhow::Result<()> { Ok(()) }
    async fn delete_listing(&self, _id: Uuid) -> anyhow::Result<bool> { Ok(true) }
    async fn find_available_listings(
        &self, _t: Uuid, _w: f32, _s: Option<&str>, _at: chrono::DateTime<Utc>, _l: i64, _only: Option<&[Uuid]>,
    ) -> anyhow::Result<Vec<VehicleListing>> { Ok(vec![]) }
    async fn create_booking(&self, b: &MarketplaceBooking) -> anyhow::Result<()> {
        self.bookings.lock().unwrap().push(b.clone());
        Ok(())
    }
    async fn save_booking_payment_reference(&self, _b: &MarketplaceBooking) -> anyhow::Result<()> { Ok(()) }
    async fn list_bookings_by_booker(&self, _t: Uuid, _u: Uuid, _l: i64, _o: i64) -> anyhow::Result<Vec<MarketplaceBooking>> { Ok(vec![]) }
    async fn list_pending_bookings(&self, l: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
        Ok(page(self.bookings.lock().unwrap().iter()
            .filter(|b| b.status == BookingStatus::Pending).cloned().collect(), l, 0))
    }
    async fn find_booking_by_id(&self, id: Uuid) -> anyhow::Result<Option<MarketplaceBooking>> {
        if take_one(&self.fail_finds) {
            anyhow::bail!("connection reset by peer");
        }
        Ok(self.bookings.lock().unwrap().iter().find(|b| b.id == id).cloned())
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
        Ok(page(self.bookings.lock().unwrap().iter()
            .filter(|b| b.status == BookingStatus::Accepted && b.driver_id.is_some()
                && b.dispatched_at.is_none()
                && b.dispatch_error.as_deref().is_none_or(|e| e == "DISPATCH_UNAVAILABLE"))
            .cloned().collect(), limit, 0))
    }
    async fn mark_hold_released(&self, t: Uuid, id: Uuid, at: chrono::DateTime<Utc>) -> anyhow::Result<bool> {
        let mut all = self.bookings.lock().unwrap();
        match all.iter_mut().find(|b| b.id == id && b.tenant_id == t && b.hold_released_at.is_none()) {
            Some(b) => { b.hold_released_at = Some(at); Ok(true) }
            None => Ok(false),
        }
    }
    async fn record_dispatch_outcome(
        &self, t: Uuid, id: Uuid, expected: Uuid, actual: Uuid,
        assignment: Option<Uuid>, at: Option<chrono::DateTime<Utc>>, err: Option<String>,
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
            && b.status == BookingStatus::Accepted && b.dispatched_at.is_none())
        {
            Some(b) => { b.driver_id = driver; b.dispatch_error = None; b.updated_at = Utc::now(); Ok(true) }
            None => Ok(false),
        }
    }
    async fn transition_lifecycle(&self, b: &MarketplaceBooking, expected: &BookingStatus) -> anyhow::Result<bool> {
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
        Ok(page(self.bookings.lock().unwrap().iter()
            .filter(|b| matches!(b.status, BookingStatus::Rejected | BookingStatus::Cancelled)
                && b.hold_placed_at.is_some() && b.hold_released_at.is_none()
                && b.dispute_outcome.is_none() && b.admin_cancelled_at.is_none())
            .cloned().collect(), limit, 0))
    }
    async fn claim_dispatch_attempt(&self, t: Uuid, id: Uuid, driver: Uuid) -> anyhow::Result<bool> {
        Ok(self.bookings.lock().unwrap().iter().any(|b| b.id == id && b.tenant_id == t
            && b.status == BookingStatus::Accepted && b.driver_id == Some(driver) && b.dispatched_at.is_none()))
    }
    async fn transition_admin_cancel(
        &self, b: &MarketplaceBooking, expected_payment: crate::domain::entities::BookingPaymentStatus,
    ) -> anyhow::Result<bool> {
        let mut all = self.bookings.lock().unwrap();
        match all.iter_mut().find(|x| x.id == b.id && x.tenant_id == b.tenant_id
            && x.status == BookingStatus::Accepted && x.payment_status == expected_payment)
        {
            Some(e) => { *e = b.clone(); Ok(true) }
            None => Ok(false),
        }
    }
    async fn list_bookings_by_carrier(&self, _c: Uuid, _l: i64, _o: i64) -> anyhow::Result<Vec<MarketplaceBooking>> { Ok(vec![]) }
    async fn list_bookings_by_tenant(&self, t: Uuid, l: i64, o: i64) -> anyhow::Result<Vec<MarketplaceBooking>> {
        let all = self.bookings.lock().unwrap().iter()
            .filter(|x| x.tenant_id == t && x.is_offered_to_carrier()).cloned().collect();
        Ok(page(all, l, o))
    }
    async fn count_bookings_by_tenant(&self, t: Uuid) -> anyhow::Result<i64> {
        let n = self.bookings.lock().unwrap().iter()
            .filter(|x| x.tenant_id == t && x.is_offered_to_carrier()).count();
        Ok(i64::try_from(n).unwrap_or(i64::MAX))
    }
    async fn save_booking(&self, b: &MarketplaceBooking) -> anyhow::Result<()> {
        let mut all = self.bookings.lock().unwrap();
        if let Some(e) = all.iter_mut().find(|x| x.id == b.id) { *e = b.clone(); }
        Ok(())
    }
    async fn transition_booking(
        &self,
        b: &MarketplaceBooking,
        expected_status: &crate::domain::entities::BookingStatus,
        expected_payment: crate::domain::entities::BookingPaymentStatus,
    ) -> anyhow::Result<bool> {
        if take_one(&self.lose_transitions) {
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

/// In-memory booking log. Lookups are tenant-scoped exactly like the SQL.
#[derive(Default)]
pub struct Bookings(pub Mutex<Vec<(Uuid, String, String, String)>>);

impl Bookings {
    /// Record that `tenant` booked `booking_ref` / `tracking` with `carrier`.
    pub fn seed(&self, tenant: Uuid, carrier: &str, booking_ref: &str, tracking: &str) {
        self.0.lock().unwrap().push((tenant, carrier.into(), booking_ref.into(), tracking.into()));
    }
}

#[async_trait]
impl CarrierBookingStore for Bookings {
    async fn insert(&self, r: &CarrierBookingRecord) -> anyhow::Result<()> {
        self.seed(r.tenant_id, &r.carrier_code, &r.booking_ref, &r.tracking_number);
        Ok(())
    }
    async fn carrier_for_booking_ref(
        &self, t: Uuid, c: Option<&str>, r: &str,
    ) -> anyhow::Result<Option<String>> {
        Ok(self.0.lock().unwrap().iter()
            .find(|(bt, bc, br, _)| *bt == t && br == r && c.is_none_or(|c| c == bc))
            .map(|(_, bc, _, _)| bc.clone()))
    }
    async fn carrier_for_tracking_number(
        &self, t: Uuid, c: Option<&str>, n: &str,
    ) -> anyhow::Result<Option<String>> {
        Ok(self.0.lock().unwrap().iter()
            .find(|(bt, bc, _, bn)| *bt == t && bn == n && c.is_none_or(|c| c == bc))
            .map(|(_, bc, _, _)| bc.clone()))
    }
}

/// Saved rate cards, `(tenant, carrier, card)`, with the SQL's version rule.
#[derive(Default)]
pub struct BoxRateCards(pub Mutex<Vec<(Uuid, Uuid, StoredBoxRates)>>);

#[async_trait]
impl BoxRateRepository for BoxRateCards {
    async fn latest(&self, t: Uuid, c: Uuid) -> anyhow::Result<Option<StoredBoxRates>> {
        Ok(self.0.lock().unwrap().iter()
            .filter(|(rt, rc, _)| *rt == t && *rc == c)
            .max_by_key(|(_, _, s)| s.version)
            .map(|(_, _, s)| s.clone()))
    }
    // Names and statuses are the database's; every carrier here counts as active.
    async fn latest_for_tenant(&self, t: Uuid) -> anyhow::Result<Vec<(Uuid, String, StoredBoxRates)>> {
        let mut latest = std::collections::BTreeMap::new();
        for (_, c, s) in self.0.lock().unwrap().iter().filter(|(rt, _, _)| *rt == t) {
            latest.insert(*c, s.clone());
        }
        Ok(latest.into_iter().map(|(c, s)| (c, "Partner".to_owned(), s)).collect())
    }
    async fn active_version(&self, t: Uuid, c: Uuid, version: i32) -> anyhow::Result<Option<(String, StoredBoxRates)>> {
        Ok(self.0.lock().unwrap().iter()
            .find(|(rt, rc, s)| *rt == t && *rc == c && s.version == version)
            .map(|(_, _, s)| ("Partner".to_owned(), s.clone())))
    }
    async fn append(
        &self, t: Uuid, c: Uuid, expected: i32, rates: &BoxRates, _by: Uuid,
    ) -> anyhow::Result<Option<StoredBoxRates>> {
        let mut all = self.0.lock().unwrap();
        let current = all.iter().filter(|(rt, rc, _)| *rt == t && *rc == c)
            .map(|(_, _, s)| s.version).max().unwrap_or(0);
        if current != expected {
            return Ok(None);
        }
        let stored = StoredBoxRates { version: current + 1, rates: rates.clone(), saved_at: Utc::now() };
        all.push((t, c, stored.clone()));
        Ok(Some(stored))
    }
}

/// Partners' services, with the SQL's version and tenant rules. Seed
/// `partners` (`services` is filled from `rows`) and `rules` as a test needs.
/// A MicroHub or an unknown carrier is one that is not in `partners`.
#[derive(Default)]
pub struct PartnerServices {
    pub partners: Mutex<Vec<(Uuid, Facts)>>,
    pub rows:     Mutex<Vec<PartnerService>>,
    /// `(tenant, carrier, service, entry)`.
    pub history:  Mutex<Vec<(Uuid, Uuid, Service, ServiceEvent)>>,
    pub rules:    Mutex<Vec<(Service, Country, ProofRule)>>,
    /// `(tenant, carrier, work)`; a partner without an entry has none.
    pub work:     Mutex<Vec<(Uuid, Uuid, OpenWork)>>,
    /// Every read fails once something has been saved -- a database blip.
    pub reads_fail_after_save: std::sync::atomic::AtomicBool,
    /// Every `facts` read fails -- compliance with the rule cannot be known.
    pub reads_fail: std::sync::atomic::AtomicBool,
    /// How often `facts` was asked.
    pub reads:    std::sync::atomic::AtomicUsize,
    /// The next N `save` calls find the version old.
    pub lose_saves: std::sync::atomic::AtomicUsize,
    /// How often `carriers_with_proof` was asked.
    pub sweeps: std::sync::atomic::AtomicUsize,
}

impl PartnerServices {
    /// An active partner of `tenant`, with a price card and these services approved.
    pub fn add_partner(&self, tenant: Uuid, carrier: Uuid, approved: &[Service]) {
        self.partners.lock().unwrap().push((tenant, Facts {
            carrier_id: carrier, name: "Partner".into(), active: true, has_price_card: true, services: vec![],
        }));
        self.rows.lock().unwrap().extend(approved.iter().map(|&service| PartnerService {
            status: Status::Approved,
            version: 1,
            ..PartnerService::new(tenant, carrier, service)
        }));
    }

    /// The company stops one of the partner's services.
    pub fn stop(&self, carrier: Uuid, service: Service) {
        for row in self.rows.lock().unwrap().iter_mut() {
            if row.carrier_id == carrier && row.service == service {
                row.status = Status::Stopped;
            }
        }
    }

    fn readable(&self) -> anyhow::Result<()> {
        if self.reads_fail_after_save.load(std::sync::atomic::Ordering::SeqCst)
            && !self.history.lock().unwrap().is_empty()
        {
            anyhow::bail!("connection reset by peer");
        }
        Ok(())
    }

    fn is_partner(&self, tenant: Uuid, carrier: Uuid) -> bool {
        self.partners.lock().unwrap().iter().any(|(t, f)| *t == tenant && f.carrier_id == carrier)
    }
}

#[async_trait]
impl PartnerServiceRepository for PartnerServices {
    async fn facts(&self, t: Uuid, c: Option<Uuid>) -> anyhow::Result<Vec<Facts>> {
        self.readable()?;
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.reads_fail.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("connection reset by peer");
        }
        let rows = self.rows.lock().unwrap();
        Ok(self.partners.lock().unwrap().iter()
            .filter(|(pt, f)| *pt == t && c.is_none_or(|c| f.carrier_id == c))
            .map(|(_, f)| Facts {
                services: rows.iter().filter(|s| s.tenant_id == t && s.carrier_id == f.carrier_id).cloned().collect(),
                ..f.clone()
            })
            .collect())
    }
    async fn save(&self, next: &PartnerService, expected: i32, action: &str, by: Uuid) -> anyhow::Result<bool> {
        if take_one(&self.lose_saves) {
            return Ok(false);
        }
        let mut rows = self.rows.lock().unwrap();
        let at = rows.iter().position(|s| s.carrier_id == next.carrier_id && s.service == next.service);
        let current = at.map(|i| &rows[i]);
        if current.map_or(0, |s| s.version) != expected || current.is_some_and(|s| s.tenant_id != next.tenant_id) {
            return Ok(false);
        }
        if expected == 0 && !self.is_partner(next.tenant_id, next.carrier_id) {
            return Ok(false);
        }
        let reason = reason_of_move(current, next).map(str::to_owned);
        let before = current.map(serde_json::to_value).transpose()?;
        self.history.lock().unwrap().push((next.tenant_id, next.carrier_id, next.service, ServiceEvent {
            version: next.version,
            action: action.to_owned(),
            reason,
            actor_id: by,
            before,
            after: serde_json::to_value(next)?,
            created_at: Utc::now(),
        }));
        match at {
            Some(i) => rows[i] = next.clone(),
            None => rows.push(next.clone()),
        }
        Ok(true)
    }
    async fn events(&self, t: Uuid, c: Uuid, service: Service) -> anyhow::Result<Vec<ServiceEvent>> {
        if !self.is_partner(t, c) {
            return Ok(vec![]);
        }
        Ok(self.history.lock().unwrap().iter()
            .filter(|(ht, hc, hs, _)| *ht == t && *hc == c && *hs == service)
            .map(|(_, _, _, e)| e.clone())
            .collect())
    }
    async fn proof_rules(&self, service: Service, country: Country) -> anyhow::Result<Vec<ProofRule>> {
        self.readable()?;
        Ok(self.rules.lock().unwrap().iter()
            .filter(|(s, c, _)| *s == service && *c == country)
            .map(|(_, _, r)| r.clone())
            .collect())
    }
    async fn waiting(&self, t: Uuid) -> anyhow::Result<(Vec<Application>, i64)> {
        let partners = self.partners.lock().unwrap();
        let mut all: Vec<Application> = self.rows.lock().unwrap().iter()
            .filter(|s| s.tenant_id == t && (s.status == Status::Submitted
                || (s.status == Status::Approved && s.pending_details.is_some())))
            .filter_map(|s| {
                let (_, partner) = partners.iter().find(|(pt, f)| *pt == t && f.carrier_id == s.carrier_id)?;
                Some(Application {
                    carrier_id:   s.carrier_id,
                    carrier_name: partner.name.clone(),
                    service:      s.service,
                    submitted_at: s.submitted_at,
                    is_change:    s.status == Status::Approved,
                })
            })
            .collect();
        // As the SQL orders: a missing time last, then the service's stored word.
        all.sort_by_cached_key(|a| {
            let service = serde_json::to_value(a.service).ok().and_then(|v| v.as_str().map(str::to_owned));
            (a.submitted_at.is_none(), a.submitted_at, a.carrier_id, service)
        });
        let total = i64::try_from(all.len())?;
        Ok((page(all, LIST_LIMIT, 0), total))
    }
    async fn carriers_with_proof(&self) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        self.sweeps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut pairs: Vec<(Uuid, Uuid)> = self.rows.lock().unwrap().iter()
            .filter(|s| s.status == Status::Approved && !s.proof.is_empty())
            .map(|s| (s.tenant_id, s.carrier_id))
            .collect();
        pairs.sort_unstable();
        pairs.dedup();
        Ok(pairs)
    }
    async fn open_work(&self, t: Uuid, c: Uuid) -> anyhow::Result<OpenWork> {
        Ok(self.work.lock().unwrap().iter()
            .find(|(wt, wc, _)| *wt == t && *wc == c)
            .map(|(_, _, work)| work.clone())
            .unwrap_or_default())
    }
}

/// Partners' documents as compliance holds them. `unreadable` stands for
/// compliance being down.
#[derive(Default)]
pub struct PartnerDocs {
    /// `(tenant, carrier, document)`.
    pub docs:       Mutex<Vec<(Uuid, Uuid, PartnerDocument)>>,
    pub unreadable: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl PartnerDocuments for PartnerDocs {
    async fn list(&self, t: Uuid, c: Uuid) -> AppResult<Vec<PartnerDocument>> {
        if self.unreadable.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(AppError::ServiceUnavailable("the documents cannot be read right now".into()));
        }
        Ok(self.docs.lock().unwrap().iter()
            .filter(|(dt, dc, _)| *dt == t && *dc == c)
            .map(|(_, _, d)| d.clone())
            .collect())
    }
}

pub fn noop_kafka() -> Arc<KafkaProducer> {
    let cluster = rdkafka::mocking::MockCluster::new(1).expect("mock kafka cluster");
    let brokers = cluster.bootstrap_servers();
    Box::leak(Box::new(cluster));
    Arc::new(KafkaProducer::new(&brokers).expect("noop kafka producer"))
}

/// A gate that refuses nothing, for tests about something else.
pub fn open_gate() -> Arc<ServiceGate> {
    Arc::new(ServiceGate::new(Arc::new(PartnerServices::default()), false))
}

/// The secret the real internal router reads from the environment, set once.
pub fn internal_secret() -> String {
    static SET: std::sync::Once = std::sync::Once::new();
    SET.call_once(|| {
        if logisticos_auth::internal::secret().is_empty() {
            std::env::set_var(logisticos_auth::internal::SECRET_ENV, "test-internal");
        }
    });
    logisticos_auth::internal::secret()
}

/// An `AppState` over in-memory repos, signing JWTs with `secret`.
pub fn app_state(
    carriers: Arc<Carriers>,
    market: Arc<Market>,
    adapters: AdapterRegistry,
    secret: &str,
    bookings: Option<Arc<Bookings>>,
) -> AppState {
    let kafka = noop_kafka();
    AppState {
        carrier_svc:      Arc::new(CarrierService::new(
            carriers,
            Arc::new(NoSla),
            Arc::new(CarrierPublisher::new(kafka.clone())),
            Arc::new(ExternalCarrierClient::new(None).expect("client")),
        )),
        marketplace_svc:  Arc::new(
            MarketplaceService::new(market, kafka, open_gate())
                .with_dispatch(Arc::new(FakeDispatch::default()))
                .with_shipments(Arc::new(FakeDirectory::default())),
        ),
        jwt:              Arc::new(JwtService::new(secret, 300, 600)),
        adapter_registry: Arc::new(adapters),
        storage:          None,
        booking_repo:     bookings.map(|b| b as Arc<dyn CarrierBookingStore>),
        box_rates:        Arc::new(BoxRateCards::default()),
        partner_services: Arc::new(PartnerServices::default()),
        partner_documents: Arc::new(PartnerDocs::default()),
        gate:             Arc::new(ServiceGate::new(Arc::new(PartnerServices::default()), false)),
        // Nothing listens here; tests that link a user replace it.
        identity:         Arc::new(IdentityClient::new("http://127.0.0.1:1", "test-internal")),
    }
}
