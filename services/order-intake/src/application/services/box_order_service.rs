//! Box orders: packing delivered first, the boxes sent when the customer says
//! they are ready. Visit one and the box shipment are both ordinary shipments
//! made by `ShipmentService::create`; carrier alone works prices out.

use std::{collections::HashSet, future::Future, pin::Pin, sync::Arc};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use validator::Validate;

use logisticos_errors::{AppError, AppResult};
use logisticos_types::ShipmentStatus;

use crate::application::commands::{
    normalize_phone, phone_in_range, AddressInput, BoxBooking, BoxOrderJob, CancelShipmentCommand,
    CreateShipmentCommand, PackingJob, PieceInput,
};
use crate::application::services::box_order_payment::{
    due_cents, payment_state, payment_view, PaymentFacts, PaymentMethod, PaymentState, PaymentView,
};
use crate::application::services::shipment_service::{CreateShipmentResult, ShipmentService};
use crate::domain::entities::shipment::PaymentRequirement;
use crate::domain::entities::shipment::Shipment;
use crate::domain::value_objects::box_offer::{
    chosen_offer, partner_is_gone, pricer_error, BookedPartner, BoxOfferQuery, BoxSizeInfo, BoxSpec,
    ChosenPartner, OfferFrom, OfferTo, PackingOffers, PackingPartner, PackingQuery,
};
use crate::domain::value_objects::box_order::{
    account_for_phone, check_visit_day, coded, derive_state, packing_total, price_held,
    price_holds_until, split_credit, with_credit, OrderState, PackingLine, StateSigns,
    BOX_ALREADY_SENT, CARD_NOT_AVAILABLE, MAX_BOXES, MAX_EXTRA_QTY, NOT_READY, NOT_REPRICEABLE, PACKING_SERVICE,
};
use crate::domain::value_objects::ServiceType;
use crate::domain::value_objects::cancel_authority::{ActingAs, Actor};
use crate::domain::value_objects::customer_price::{
    price_changed, DiscountRequest, Discounts, FreightMode, Price, PriceRow,
};

/// A claim this old with no box sent means its request died.
const STALE_CLAIM_MINUTES: i64 = 5;

/// Who is asking, as the handler read it from the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// Their own orders only.
    Customer,
    /// A partner's own orders only.
    Partner(Uuid),
    Staff,
}

pub struct Asker {
    pub caller: Caller,
    pub tenant_id: Uuid,
    pub user_id: Uuid,
    /// The company's billing currency.
    pub currency: &'static str,
    pub tenant_code: String,
    pub email: String,
    pub phone: Option<String>,
}

impl Asker {
    fn sees(&self, order: &BoxOrderRecord) -> bool {
        match self.caller {
            Caller::Customer => order.account_id == self.user_id,
            Caller::Partner(pid) => order.carrier_id == pid,
            Caller::Staff => true,
        }
    }
}

// ── Stored shapes ────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct BoxRow {
    pub id: Uuid,
    pub size_id: String,
    pub size_name: String,
    pub credit_cents: i64,
    pub shipment_id: Option<Uuid>,
    /// Read from the shipment; not stored.
    pub tracking_number: Option<String>,
    /// Of the shipment the box is on; of a cancelled one only if it was to be
    /// paid by card.
    pub payment: Option<PaymentFacts>,
}

#[derive(Debug, Clone)]
pub struct PackingShipment {
    pub tracking_number: String,
    pub status: String,
    pub payment: PaymentFacts,
}

#[derive(Debug, Clone)]
pub struct BoxOrderRecord {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub account_id: Uuid,
    pub carrier_id: Uuid,
    pub carrier_name: String,
    pub origin_name: String,
    pub currency: String,
    pub rate_version: i32,
    pub has_packing: bool,
    pub taken_off_shipping: bool,
    pub customer_name: String,
    pub customer_phone: String,
    pub customer_email: Option<String>,
    pub address: AddressInput,
    pub visit_on: Option<NaiveDate>,
    pub packing_total_cents: i64,
    pub packing_rows: Vec<PriceRow>,
    pub packing_shipment_id: Option<Uuid>,
    pub idempotency_key: String,
    pub created_at: DateTime<Utc>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub closed_at: Option<DateTime<Utc>>,
    /// Read from the packing shipment; not stored.
    pub packing_shipment: Option<PackingShipment>,
    pub boxes: Vec<BoxRow>,
}

impl BoxOrderRecord {
    /// The bank has yet to answer for a sent box, which may then come back.
    fn box_payment_waiting(&self) -> bool {
        self.boxes.iter().filter_map(|b| b.payment.as_ref()).any(|p| {
            payment_state(p, false, false) == PaymentState::Waiting
        })
    }

    pub fn state(&self) -> OrderState {
        derive_state(StateSigns {
            cancelled: self.cancelled_at.is_some(),
            closed: self.closed_at.is_some(),
            open_boxes: self.boxes.iter().filter(|b| b.shipment_id.is_none()).count(),
            has_packing: self.has_packing,
            packing_status: self.packing_shipment.as_ref().map(|s| s.status.as_str()),
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct OrderFilter {
    pub tenant_id: Uuid,
    pub account_id: Option<Uuid>,
    pub carrier_id: Option<Uuid>,
    pub phone: Option<String>,
    pub state: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// Every box was free.
    Fresh,
    /// This key already held one: an earlier try of the same request.
    Resumed,
    Taken,
}

/// What re-pricing a box at the door reads.
#[derive(Debug, Clone)]
pub struct RepriceFacts {
    pub tenant_id: Uuid,
    pub carrier_id: Option<Uuid>,
    pub rate_version: Option<i32>,
    pub origin_name: Option<String>,
    pub service_type: String,
    pub freight_mode: Option<String>,
    pub status: String,
    /// Paid by card; `None` while a card payment is not settled.
    pub paid_cents: Option<i64>,
    pub fee_cents: Option<i64>,
    pub fee_currency: Option<String>,
    /// The stored `Price`, plus `size_ids` once re-priced.
    pub breakdown: serde_json::Value,
    /// Declared grams of each box, in piece order.
    pub weights: Vec<u32>,
    pub from: OfferFrom,
    pub to: OfferTo,
    /// Packing already paid for the boxes in this shipment.
    pub credit_cents: i64,
    /// Their order takes it off the shipping price; else it is a refund.
    pub taken_off_shipping: bool,
}

#[derive(Debug, Clone)]
pub struct NewBoxPrice {
    pub tenant_id: Uuid,
    pub shipment_id: Uuid,
    pub total_cents: i64,
    pub breakdown: serde_json::Value,
    pub size_ids: Vec<String>,
    pub actor_id: Uuid,
}

type Fut<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + Send + 'a>>;

pub trait BoxOrderRepository: Send + Sync {
    /// `false`: the idempotency key is taken and nothing was written.
    fn insert<'a>(&'a self, order: &'a BoxOrderRecord) -> Fut<'a, bool>;
    fn find_by_key<'a>(&'a self, tenant_id: Uuid, key: &'a str) -> Fut<'a, Option<BoxOrderRecord>>;
    fn get<'a>(&'a self, tenant_id: Uuid, id: Uuid) -> Fut<'a, Option<BoxOrderRecord>>;
    fn list<'a>(&'a self, filter: &'a OrderFilter) -> Fut<'a, (Vec<BoxOrderRecord>, i64)>;
    fn set_packing_shipment<'a>(&'a self, tenant_id: Uuid, id: Uuid, shipment_id: Uuid) -> Fut<'a, ()>;
    fn delete<'a>(&'a self, tenant_id: Uuid, id: Uuid) -> Fut<'a, ()>;
    /// All of the boxes for `key`, or none: a key is for one set of boxes.
    /// Nothing of a cancelled or closed order.
    fn claim<'a>(&'a self, tenant_id: Uuid, order_id: Uuid, box_ids: &'a [Uuid], key: &'a str) -> Fut<'a, Claim>;
    /// Keys holding one of these boxes since before `before` with nothing sent,
    /// each with every unsent box it holds.
    fn stale_claims<'a>(&'a self, tenant_id: Uuid, order_id: Uuid, box_ids: &'a [Uuid], before: DateTime<Utc>) -> Fut<'a, Vec<(String, Vec<Uuid>)>>;
    /// Free those of these boxes that `key` holds and has not sent.
    fn release<'a>(&'a self, tenant_id: Uuid, order_id: Uuid, key: &'a str, box_ids: &'a [Uuid]) -> Fut<'a, ()>;
    /// Those of these boxes that `key` holds went into this shipment. Returns
    /// how many are on it now.
    fn attach<'a>(&'a self, tenant_id: Uuid, order_id: Uuid, key: &'a str, box_ids: &'a [Uuid], shipment_id: Uuid) -> Fut<'a, u64>;
    fn mark_cancelled<'a>(&'a self, tenant_id: Uuid, id: Uuid) -> Fut<'a, ()>;
    fn mark_closed<'a>(&'a self, tenant_id: Uuid, id: Uuid) -> Fut<'a, ()>;
    fn reprice_facts<'a>(&'a self, shipment_id: Uuid) -> Fut<'a, Option<RepriceFacts>>;
    /// Stores the new fee and its timeline row together. `true` also when this
    /// price and these sizes are already stored; `false` when the shipment can
    /// no longer be re-priced.
    fn store_box_price<'a>(&'a self, price: &'a NewBoxPrice) -> Fut<'a, bool>;
}

// ── Request and answer bodies ────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct BoxCount {
    pub size_id: String,
    pub count: u32,
}

#[derive(Debug, Deserialize)]
pub struct ExtraQty {
    pub id: String,
    pub qty: u32,
}

#[derive(Debug, Deserialize)]
pub struct CreateBoxOrder {
    pub carrier_id: Uuid,
    pub origin_name: String,
    pub currency: String,
    pub rate_version: i32,
    pub has_packing: bool,
    pub boxes: Vec<BoxCount>,
    #[serde(default)]
    pub extras: Vec<ExtraQty>,
    #[serde(default)]
    pub visit_on: Option<NaiveDate>,
    pub address: AddressInput,
    #[serde(default)]
    pub customer_name: Option<String>,
    #[serde(default)]
    pub customer_phone: Option<String>,
    #[serde(default)]
    pub customer_email: Option<String>,
    pub expected_total_cents: i64,
    pub idempotency_key: String,
    /// Absent is cash.
    #[serde(default)]
    pub payment_method: Option<PaymentMethod>,
}

/// The body of `ready` and of `ready/price`, which needs less of it.
#[derive(Debug, Deserialize)]
pub struct ReadyRequest {
    pub box_ids: Vec<Uuid>,
    pub freight_mode: FreightMode,
    #[serde(default)]
    pub visit_on: Option<NaiveDate>,
    #[serde(default)]
    pub pickup_address: Option<AddressInput>,
    #[serde(default)]
    pub recipient_name: Option<String>,
    #[serde(default)]
    pub recipient_phone: Option<String>,
    pub destination: AddressInput,
    pub weights_grams: Vec<u32>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub declared_value_cents: Option<i64>,
    #[serde(default)]
    pub expected_fee_cents: Option<i64>,
    #[serde(default)]
    pub redeem_points: bool,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Absent is cash.
    #[serde(default)]
    pub payment_method: Option<PaymentMethod>,
}

#[derive(Debug, Serialize)]
pub struct ReadyPrice {
    #[serde(flatten)]
    pub price: Price,
    pub price_held: bool,
    pub transit_days: String,
    pub card_available: bool,
}

#[derive(Debug, Serialize)]
pub struct PackingView {
    pub total_cents: i64,
    pub rows: Vec<PriceRow>,
    pub shipment_id: Option<Uuid>,
    pub tracking_number: Option<String>,
    pub status: Option<String>,
    pub payment: Option<PaymentView>,
}

#[derive(Debug, Serialize)]
pub struct BoxView {
    pub id: Uuid,
    pub size_id: String,
    pub size_name: String,
    pub credit_cents: i64,
    pub shipment_id: Option<Uuid>,
    pub tracking_number: Option<String>,
    pub payment: Option<PaymentView>,
}

#[derive(Debug, Serialize)]
pub struct BoxOrderView {
    pub id: Uuid,
    pub state: &'static str,
    pub carrier_id: Uuid,
    pub carrier_name: String,
    pub origin_name: String,
    pub currency: String,
    pub has_packing: bool,
    pub taken_off_shipping: bool,
    pub customer_name: String,
    pub customer_phone: String,
    pub address: AddressInput,
    pub visit_on: Option<NaiveDate>,
    pub price_holds_until: NaiveDate,
    pub created_at: DateTime<Utc>,
    pub packing: Option<PackingView>,
    pub boxes: Vec<BoxView>,
    pub can_ready: bool,
    pub can_cancel: bool,
    pub can_close: bool,
}

impl BoxOrderView {
    /// `owner`: the order is read by its own customer.
    fn of(o: BoxOrderRecord, owner: bool) -> Self {
        let cancelled = o.cancelled_at.is_some();
        let waiting = o.box_payment_waiting();
        let state = o.state();
        let status = o.packing_shipment.as_ref().map(|s| s.status.clone());
        let cancellable = match state {
            OrderState::PackingOrdered => matches!(status.as_deref(), None | Some("pending" | "confirmed")),
            OrderState::PackingFailed => true,
            _ => false,
        };
        Self {
            id: o.id,
            state: state.as_str(),
            carrier_id: o.carrier_id,
            carrier_name: o.carrier_name,
            origin_name: o.origin_name,
            currency: o.currency,
            has_packing: o.has_packing,
            taken_off_shipping: o.taken_off_shipping,
            customer_name: o.customer_name,
            customer_phone: o.customer_phone,
            price_holds_until: price_holds_until(o.created_at, &o.address.country_code),
            address: o.address,
            visit_on: o.visit_on,
            created_at: o.created_at,
            packing: o.has_packing.then(|| PackingView {
                total_cents: o.packing_total_cents,
                rows: o.packing_rows,
                shipment_id: o.packing_shipment_id,
                payment: o.packing_shipment.as_ref().and_then(|s| payment_view(&s.payment, true, cancelled, owner)),
                tracking_number: o.packing_shipment.map(|s| s.tracking_number),
                status,
            }),
            boxes: o
                .boxes
                .into_iter()
                .map(|b| BoxView {
                    payment: b.payment.as_ref().and_then(|p| payment_view(p, false, false, owner)),
                    id: b.id,
                    size_id: b.size_id,
                    size_name: b.size_name,
                    credit_cents: b.credit_cents,
                    shipment_id: b.shipment_id,
                    tracking_number: b.tracking_number,
                })
                .collect(),
            can_ready: state == OrderState::WithCustomer,
            can_cancel: cancellable,
            can_close: state == OrderState::WithCustomer && !waiting,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct RepriceSizes {
    pub sizes: Vec<BoxSizeInfo>,
    pub boxes: usize,
    pub currency: String,
    pub total_cents: i64,
}

#[derive(Debug, Deserialize)]
pub struct RepriceRequest {
    pub size_ids: Vec<String>,
    #[serde(default)]
    pub agreed_total_cents: Option<i64>,
    pub actor_id: Uuid,
}

#[derive(Debug, Serialize)]
pub struct Repriced {
    pub total_cents: i64,
    pub currency: String,
    pub rows: Vec<PriceRow>,
    pub changed: bool,
    /// What the driver collects.
    pub due_cents: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paid_cents: Option<i64>,
}

// ── Service ──────────────────────────────────────────────────────────────────

pub struct BoxOrderService {
    pub shipments: Arc<ShipmentService>,
    pub repo: Arc<dyn BoxOrderRepository>,
}

fn invalid(message: &str) -> AppError {
    AppError::Validation(message.into())
}

fn not_found(id: Uuid) -> AppError {
    AppError::NotFound { resource: "Box order", id: id.to_string() }
}

fn check_address(address: &AddressInput) -> AppResult<()> {
    address.validate().map_err(|e| AppError::Validation(e.to_string()))
}

fn filled(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

fn not_own(order: &BoxOrderRecord, s: &Shipment) -> AppError {
    tracing::error!(order_id = %order.id, shipment_id = %s.id, "box order: the shipment under its key is not its own");
    AppError::Internal(anyhow::anyhow!("shipment {} is not box order {}'s own", s.id, order.id))
}

fn card_refused() -> AppError {
    coded(CARD_NOT_AVAILABLE, "Card payment is not available for this order")
}

/// The shipment command of a box order; `job` and the addresses decide what it is.
struct Visit {
    customer_name: String,
    customer_phone: String,
    origin: AddressInput,
    destination: AddressInput,
    service_type: &'static str,
    weight_grams: u32,
    idempotency_key: String,
    job: BoxOrderJob,
    visit_on: Option<NaiveDate>,
}

fn command(asker: &Asker, order: &BoxOrderRecord, visit: Visit) -> CreateShipmentCommand {
    CreateShipmentCommand {
        tenant_id: order.tenant_id,
        merchant_id: order.account_id,
        tenant_code: asker.tenant_code.clone(),
        customer_name: visit.customer_name,
        customer_phone: visit.customer_phone,
        customer_email: order.customer_email.clone(),
        sender_name: Some(order.customer_name.clone()),
        sender_phone: Some(order.customer_phone.clone()),
        sender_email: order.customer_email.clone(),
        origin: visit.origin,
        destination: visit.destination,
        service_type: visit.service_type.into(),
        weight_grams: visit.weight_grams,
        length_cm: None,
        width_cm: None,
        height_cm: None,
        declared_value_cents: None,
        cod_amount_cents: None,
        special_instructions: None,
        merchant_reference: None,
        description: None,
        source_platform: None,
        external_order_id: None,
        piece_count: None,
        pieces: None,
        booked_by_customer: true,
        auto_dispatch: Some(true),
        merchant_name: None,
        delivery_category: None,
        quote_token: None,
        home_booking: None,
        box_job: Some(visit.job),
        pay_by_card: false,
        visit_on: visit.visit_on,
        intake: None,
        idempotency_key: Some(visit.idempotency_key),
        freight_mode: None,
        fragile: false,
        redeem_points: false,
        expected_fee_cents: None,
        partner: None,
        tenant_currency: Some(order.currency.clone()),
    }
}

/// What the driver is told to bring.
fn bring_list(order: &BoxOrderRecord) -> String {
    let lines: Vec<String> = order
        .packing_rows
        .iter()
        .filter(|r| r.label != "Delivery of packing")
        .map(|r| format!("{} ({})", r.label, r.note))
        .collect();
    format!("Bring: {}", lines.join(", "))
}

/// One box's size name and refund.
type SizedBox<'a> = (&'a str, i64);

/// The packing of a partner as asked for: rows, total, and each box's size name
/// and refund.
fn price_packing<'a>(
    partner: &'a PackingPartner,
    body: &CreateBoxOrder,
) -> Option<(Vec<PriceRow>, i64, Vec<SizedBox<'a>>)> {
    let mut names = Vec::new();
    let mut lines = Vec::new();
    let mut notes = Vec::new();
    for b in &body.boxes {
        let size = partner.sizes.iter().find(|s| s.id == b.size_id)?;
        let refund = size.refund_cents.clamp(0, size.box_cents.max(0));
        names.extend((0..b.count).map(|_| (size.name.as_str(), refund)));
        notes.push(format!("x {}", b.count));
        lines.push((format!("{} box", size.name), b.count, size.box_cents));
    }
    for e in &body.extras {
        let extra = partner.extras.iter().find(|x| x.id == e.id)?;
        notes.push(format!("x {}", e.qty));
        lines.push((extra.name.clone(), e.qty, extra.unit_cents));
    }
    let lines: Vec<PackingLine> = lines
        .into_iter()
        .zip(&notes)
        .map(|((label, qty, unit_cents), note)| PackingLine { label, note, qty, unit_cents })
        .collect();
    let (rows, total) = packing_total(&lines, partner.delivery_fee_cents)?;
    Some((rows, total, names))
}

fn check_counts(body: &CreateBoxOrder) -> AppResult<u32> {
    let boxes = body.boxes.iter().try_fold(0_u32, |sum, b| {
        (b.count >= 1).then(|| sum.checked_add(b.count)).flatten()
    });
    let Some(boxes @ 1..=MAX_BOXES) = boxes else {
        return Err(invalid("Order from 1 to 20 boxes"));
    };
    if body.extras.iter().any(|e| !(1..=MAX_EXTRA_QTY).contains(&e.qty)) {
        return Err(invalid("Each extra is from 1 to 50"));
    }
    if body.extras.len() > MAX_EXTRA_QTY as usize {
        return Err(invalid("Too many extras"));
    }
    Ok(boxes)
}

impl BoxOrderService {
    pub async fn packing_offers(
        &self,
        asker: &Asker,
        from: OfferFrom,
    ) -> AppResult<PackingOffers> {
        let carrier_id = match asker.caller {
            Caller::Partner(pid) => Some(pid),
            _ => None,
        };
        let query = PackingQuery { tenant_id: asker.tenant_id, currency: asker.currency.into(), carrier_id, from };
        let mut offers = self.shipments.box_pricer.packing_offers(&query).await.map_err(pricer_error)?;
        offers
            .partners
            .retain(|p| p.currency == asker.currency && carrier_id.is_none_or(|id| id == p.carrier_id));
        let card = self.card_offered(asker, asker.currency);
        for p in &mut offers.partners {
            p.card_available = card;
        }
        Ok(offers)
    }

    /// Only a customer ordering for themselves may pay by card.
    fn card_offered(&self, asker: &Asker, currency: &str) -> bool {
        asker.caller == Caller::Customer && self.shipments.card_available(asker.tenant_id, currency)
    }

    /// Whether card was chosen; refused from anyone but the customer.
    fn by_card(asker: &Asker, method: Option<PaymentMethod>) -> AppResult<bool> {
        let card = method == Some(PaymentMethod::Card);
        if card && asker.caller != Caller::Customer {
            return Err(card_refused());
        }
        Ok(card)
    }

    /// Who the order is for: the caller's own account, or one named by phone.
    fn customer_of(asker: &Asker, body: &CreateBoxOrder) -> AppResult<(Uuid, String, String, Option<String>)> {
        let own = asker.caller == Caller::Customer;
        let fallback = |v: Option<&str>| filled(v).filter(|_| own).map(str::to_owned);
        // Optional: a phone sign-in, or a caller, may have none.
        let given = filled(body.customer_email.as_deref());
        if given.is_some_and(|e| !e.contains('@')) {
            return Err(invalid("The customer email is not an email address"));
        }
        let email = given
            .or_else(|| filled(Some(&asker.email)).filter(|e| own && e.contains('@')))
            .map(str::to_owned);
        let phone = filled(body.customer_phone.as_deref())
            .map(str::to_owned)
            .or_else(|| fallback(asker.phone.as_deref()))
            .map(|p| normalize_phone(&p))
            .filter(|p| phone_in_range(p))
            .ok_or_else(|| invalid("A customer phone number is needed"))?;
        let name = filled(body.customer_name.as_deref())
            .map(str::to_owned)
            .or_else(|| fallback(email.as_deref().and_then(|e| e.split('@').next())))
            .filter(|n| n.chars().count() <= 200)
            .ok_or_else(|| invalid("A customer name is needed"))?;
        let account = if own { asker.user_id } else { account_for_phone(asker.tenant_id, &phone) };
        Ok((account, name, phone, email))
    }

    /// The order to be stored, priced by the partner's card.
    async fn quote_order(&self, asker: &Asker, body: &CreateBoxOrder) -> AppResult<BoxOrderRecord> {
        let box_count = check_counts(body)?;
        if !body.has_packing {
            if asker.caller == Caller::Customer {
                return Err(invalid("With your own boxes, book them the usual way"));
            }
            if !body.extras.is_empty() {
                return Err(invalid("Extras are part of a packing order"));
            }
        }
        if body.currency != asker.currency {
            return Err(invalid("The currency is not the company's"));
        }
        check_address(&body.address)?;
        if let Some(day) = body.visit_on {
            check_visit_day(day, &body.address.country_code, Utc::now())?;
        }
        let (account_id, customer_name, customer_phone, customer_email) = Self::customer_of(asker, body)?;
        let from = OfferFrom {
            country_code: body.address.country_code.clone(),
            city: Some(body.address.city.clone()),
        };

        let (carrier_name, taken_off_shipping, rows, total, sizes, paid_for_goods) = if body.has_packing {
            let query = PackingQuery {
                tenant_id: asker.tenant_id,
                currency: body.currency.clone(),
                carrier_id: Some(body.carrier_id),
                from,
            };
            let offers = self.shipments.box_pricer.packing_offers(&query).await.map_err(pricer_error)?;
            let gone = || partner_is_gone("This partner can no longer supply this order. Please choose again.");
            let partner = offers
                .partners
                .iter()
                .find(|p| {
                    p.carrier_id == body.carrier_id
                        && p.origin_name == body.origin_name
                        && p.currency == body.currency
                })
                .ok_or_else(gone)?;
            let current = partner.rate_version == body.rate_version;
            let (rows, total, names) = price_packing(partner, body).ok_or_else(|| {
                if current {
                    invalid("This partner does not sell one of those items")
                } else {
                    gone()
                }
            })?;
            if !current || total > body.expected_total_cents {
                return Err(price_changed(&Price::new(&body.currency, rows, Discounts::default())));
            }
            let names: Vec<(String, i64)> = names.into_iter().map(|(n, refund)| (n.to_owned(), refund)).collect();
            let goods = total - partner.delivery_fee_cents;
            (partner.carrier_name.clone(), partner.taken_off_shipping, rows, total, names, goods)
        } else {
            let answer = self
                .shipments
                .box_pricer
                .box_sizes(asker.tenant_id, body.carrier_id, Some(body.rate_version), false) // not ordered yet
                .await
                .map_err(pricer_error)?;
            let mut names = Vec::new();
            for b in &body.boxes {
                let size = answer
                    .sizes
                    .iter()
                    .find(|s| s.id == b.size_id)
                    .ok_or_else(|| invalid("This partner does not have one of those box sizes"))?;
                names.extend((0..b.count).map(|_| (size.name.clone(), 0)));
            }
            // Only a label; a carrier that gives none leaves it to the packing list.
            let carrier_name = match answer.carrier_name {
                Some(name) => name,
                None => {
                    let query = PackingQuery {
                        tenant_id: asker.tenant_id,
                        currency: body.currency.clone(),
                        carrier_id: Some(body.carrier_id),
                        from,
                    };
                    let offers = self.shipments.box_pricer.packing_offers(&query).await.unwrap_or_default();
                    offers.partners.first().map(|p| p.carrier_name.clone()).unwrap_or_default()
                }
            };
            (carrier_name, false, Vec::new(), 0, names, 0)
        };

        let size_ids = body.boxes.iter().flat_map(|b| (0..b.count).map(|_| b.size_id.clone()));
        // Everything paid for the goods, shared out; else each size's refund.
        let credits = if taken_off_shipping {
            split_credit(paid_for_goods, box_count as usize)
        } else {
            sizes.iter().map(|(_, refund)| *refund).collect()
        };
        let boxes = size_ids
            .zip(sizes)
            .zip(credits)
            .map(|((size_id, (size_name, _)), credit_cents)| BoxRow {
                id: Uuid::new_v4(),
                size_id,
                size_name,
                credit_cents,
                shipment_id: None,
                tracking_number: None,
                payment: None,
            })
            .collect();

        Ok(BoxOrderRecord {
            id: Uuid::new_v4(),
            tenant_id: asker.tenant_id,
            account_id,
            carrier_id: body.carrier_id,
            carrier_name,
            origin_name: body.origin_name.clone(),
            currency: body.currency.clone(),
            rate_version: body.rate_version,
            has_packing: body.has_packing,
            taken_off_shipping,
            customer_name,
            customer_phone,
            customer_email,
            address: body.address.clone(),
            visit_on: body.visit_on,
            packing_total_cents: total,
            packing_rows: rows,
            packing_shipment_id: None,
            idempotency_key: body.idempotency_key.clone(),
            created_at: Utc::now(),
            cancelled_at: None,
            closed_at: None,
            packing_shipment: None,
            boxes,
        })
    }

    pub async fn create(&self, asker: &Asker, body: CreateBoxOrder) -> AppResult<BoxOrderView> {
        let key = body.idempotency_key.trim();
        if key.is_empty() || key.len() > 200 {
            return Err(invalid("An idempotency_key of up to 200 characters is needed"));
        }
        let card = Self::by_card(asker, body.payment_method)?;
        if let Some(existing) = self.replay(asker, &body).await? {
            return self.finish(asker, existing, false, card).await;
        }
        let order = self.quote_order(asker, &body).await?;
        // With the customer's own boxes there is nothing to charge yet.
        if card && !order.has_packing {
            return Err(card_refused());
        }
        if self.repo.insert(&order).await.map_err(AppError::Internal)? {
            return self.finish(asker, order, true, card).await;
        }
        // Someone with the same key got there first.
        let existing = self
            .replay(asker, &body)
            .await?
            .ok_or_else(|| AppError::Conflict("This request is already being made".into()))?;
        self.finish(asker, existing, false, card).await
    }

    async fn replay(&self, asker: &Asker, body: &CreateBoxOrder) -> AppResult<Option<BoxOrderRecord>> {
        let found = self
            .repo
            .find_by_key(asker.tenant_id, &body.idempotency_key)
            .await
            .map_err(AppError::Internal)?;
        match found {
            Some(o) if !asker.sees(&o) || o.carrier_id != body.carrier_id => {
                Err(AppError::Conflict("This idempotency_key was used for another order".into()))
            }
            other => Ok(other),
        }
    }

    /// The packing visit of an order that does not have it yet.
    async fn finish(&self, asker: &Asker, order: BoxOrderRecord, fresh: bool, card: bool) -> AppResult<BoxOrderView> {
        if order.has_packing && order.packing_shipment_id.is_none() && order.cancelled_at.is_none() {
            let key = format!("pack:{}", order.id);
            let count = order.boxes.len() as u32;
            let mut cmd = command(asker, &order, Visit {
                customer_name: order.customer_name.clone(),
                customer_phone: order.customer_phone.clone(),
                origin: order.address.clone(),
                destination: order.address.clone(),
                service_type: PACKING_SERVICE,
                weight_grams: count * 1_000,
                idempotency_key: key.clone(),
                job: BoxOrderJob::Packing(PackingJob {
                    total_cents: order.packing_total_cents,
                    currency: order.currency.clone(),
                    rows: order.packing_rows.clone(),
                    partner: BookedPartner {
                        carrier_id: order.carrier_id,
                        rate_version: order.rate_version,
                        origin_name: order.origin_name.clone(),
                    },
                }),
                visit_on: order.visit_on,
            });
            cmd.piece_count = Some(count as u16);
            cmd.special_instructions = Some(bring_list(&order));
            cmd.pay_by_card = card;
            let visit = match self.shipments.create(cmd).await {
                Ok(done) => done.shipment,
                Err(e) => match self.shipment_of(order.tenant_id, &key).await? {
                    Some(s) => s,
                    None => {
                        // No visit, no order.
                        if fresh {
                            self.repo.delete(order.tenant_id, order.id).await.map_err(AppError::Internal)?;
                        }
                        return Err(e);
                    }
                },
            };
            // The visit exists: the order stays, so a retry can finish it.
            self.check_own_packing(&order, &visit).await?;
            let shipment_id = visit.id.inner();
            self.repo
                .set_packing_shipment(order.tenant_id, order.id, shipment_id)
                .await
                .map_err(AppError::Internal)?;
        }
        self.view(asker, order.id).await
    }

    async fn shipment_of(&self, tenant_id: Uuid, key: &str) -> AppResult<Option<Shipment>> {
        self.shipments.repo.find_by_idempotency_key(tenant_id, key).await.map_err(AppError::Internal)
    }

    /// A shipment found under an order's internal key is linked only if it is
    /// that order's own.
    fn check_own(order: &BoxOrderRecord, s: &Shipment, packing: bool) -> AppResult<()> {
        if s.merchant_id.inner() == order.account_id && (s.service_type == ServiceType::PackingDelivery) == packing {
            return Ok(());
        }
        Err(not_own(order, s))
    }

    async fn check_own_packing(&self, order: &BoxOrderRecord, s: &Shipment) -> AppResult<()> {
        Self::check_own(order, s, true)?;
        let fee = self.shipments.repo.booking_fee(s.id.inner()).await.map_err(AppError::Internal)?;
        if fee.is_some_and(|(cents, _)| cents == order.packing_total_cents) {
            return Ok(());
        }
        Err(not_own(order, s))
    }

    /// The order, if it is the caller's to see; anything else is not found.
    async fn owned(&self, asker: &Asker, id: Uuid) -> AppResult<BoxOrderRecord> {
        self.repo
            .get(asker.tenant_id, id)
            .await
            .map_err(AppError::Internal)?
            .filter(|o| asker.sees(o))
            .ok_or_else(|| not_found(id))
    }

    pub async fn view(&self, asker: &Asker, id: Uuid) -> AppResult<BoxOrderView> {
        Ok(BoxOrderView::of(self.owned(asker, id).await?, asker.caller == Caller::Customer))
    }

    pub async fn list(
        &self,
        asker: &Asker,
        phone: Option<String>,
        state: Option<String>,
        carrier_id: Option<Uuid>,
        limit: i64,
        offset: i64,
    ) -> AppResult<(Vec<BoxOrderView>, i64)> {
        let filter = OrderFilter {
            tenant_id: asker.tenant_id,
            account_id: (asker.caller == Caller::Customer).then_some(asker.user_id),
            // Staff may narrow to one partner; a partner is held to its own.
            carrier_id: match asker.caller {
                Caller::Partner(pid) => Some(pid),
                Caller::Staff => carrier_id,
                Caller::Customer => None,
            },
            phone: phone.map(|p| normalize_phone(&p)).filter(|p| !p.is_empty()),
            state: state.filter(|s| !s.is_empty()),
            limit: limit.clamp(1, 100),
            offset: offset.max(0),
        };
        let (orders, total) = self.repo.list(&filter).await.map_err(AppError::Internal)?;
        let owner = asker.caller == Caller::Customer;
        Ok((orders.into_iter().map(|o| BoxOrderView::of(o, owner)).collect(), total))
    }

    // ── Ready ────────────────────────────────────────────────────────────────

    /// The named boxes, open and matching their weights; with what each is.
    fn chosen<'a>(order: &'a BoxOrderRecord, req: &ReadyRequest) -> AppResult<Vec<&'a BoxRow>> {
        let distinct: HashSet<_> = req.box_ids.iter().collect();
        if req.box_ids.is_empty() || distinct.len() != req.box_ids.len() {
            return Err(invalid("Choose the boxes to send, each once"));
        }
        if req.weights_grams.len() != req.box_ids.len()
            || req.weights_grams.iter().any(|g| !(100..=150_000).contains(g))
        {
            return Err(invalid("Give each box a weight from 0.1 to 150 kg"));
        }
        let boxes = req
            .box_ids
            .iter()
            .map(|id| order.boxes.iter().find(|b| b.id == *id).ok_or_else(|| not_found(order.id)))
            .collect::<AppResult<Vec<_>>>()?;
        if boxes.iter().any(|b| b.shipment_id.is_some()) {
            return Err(coded(BOX_ALREADY_SENT, "One of these boxes has already been sent"));
        }
        if order.state() != OrderState::WithCustomer {
            return Err(coded(NOT_READY, "The packing has not been delivered"));
        }
        Ok(boxes)
    }

    /// The boxes' sizes, the saved rates while the price holds, and the credit.
    fn booking(order: &BoxOrderRecord, boxes: &[&BoxRow]) -> (BoxBooking, bool) {
        let held = price_held(order.created_at, &order.address.country_code, Utc::now());
        let booking = BoxBooking {
            size_ids: boxes.iter().map(|b| b.size_id.clone()).collect(),
            rate_version: held.then_some(order.rate_version),
            credit_cents: boxes.iter().map(|b| b.credit_cents).sum(),
            taken_off_shipping: order.taken_off_shipping,
        };
        (booking, held)
    }

    pub async fn ready_price(&self, asker: &Asker, id: Uuid, req: ReadyRequest) -> AppResult<ReadyPrice> {
        let order = self.owned(asker, id).await?;
        let boxes = Self::chosen(&order, &req)?;
        let pickup = req.pickup_address.as_ref().unwrap_or(&order.address);
        check_address(pickup)?;
        check_address(&req.destination)?;
        if !req.destination.country_code.eq_ignore_ascii_case("PH") {
            return Err(invalid("A partner can be chosen only for your own box to the Philippines"));
        }
        let (booking, price_held) = Self::booking(&order, &boxes);
        let query = BoxOfferQuery {
            tenant_id: order.tenant_id,
            currency: order.currency.clone(),
            mode: req.freight_mode,
            carrier_id: Some(order.carrier_id),
            origin_name: Some(order.origin_name.clone()),
            from: OfferFrom { country_code: pickup.country_code.clone(), city: Some(pickup.city.clone()) },
            to: OfferTo {
                country_code: req.destination.country_code.clone(),
                city: Some(req.destination.city.clone()),
                province: Some(req.destination.province.clone()),
            },
            boxes: req
                .weights_grams
                .iter()
                .zip(&booking.size_ids)
                .map(|(&weight_grams, size)| BoxSpec {
                    weight_grams,
                    length_cm: None,
                    width_cm: None,
                    height_cm: None,
                    size_id: Some(size.clone()),
                })
                .collect(),
            rate_version: booking.rate_version,
            // The box order is already booked, so this is accepted work.
            placed_order: true,
        };
        let offer = chosen_offer(self.shipments.box_pricer.as_ref(), &query).await?;
        let rows = with_credit(offer.rows, booking.credit_cents, booking.taken_off_shipping);
        let off = self
            .shipments
            .discounter
            .price(DiscountRequest {
                tenant_id: order.tenant_id,
                account_id: order.account_id,
                gross_cents: rows.iter().map(|r| r.amount_cents).sum(),
                currency: &order.currency,
                redeem_points: req.redeem_points && asker.caller == Caller::Customer,
                member_discount: offer.member_discounts,
            })
            .await;
        let price = Price::discounted(&order.currency, rows, off);
        Ok(ReadyPrice {
            card_available: price.amount_cents > 0 && self.card_offered(asker, &order.currency),
            price,
            price_held,
            transit_days: offer.transit_days,
        })
    }

    /// Sends boxes: one shipment for the boxes named, whatever is pressed twice.
    pub async fn ready(&self, asker: &Asker, id: Uuid, req: ReadyRequest) -> AppResult<CreateShipmentResult> {
        let card = Self::by_card(asker, req.payment_method)?;
        let order = self.owned(asker, id).await?;
        let client_key = filled(req.idempotency_key.as_deref())
            .filter(|k| k.len() <= 200)
            .ok_or_else(|| invalid("An idempotency_key of up to 200 characters is needed"))?;
        let key = format!("box:{}:{client_key}", order.id);
        if let Some(sent) = self.shipment_of(order.tenant_id, &key).await? {
            return self.sent(asker, &order, &req.box_ids, &key, sent).await;
        }

        let boxes = Self::chosen(&order, &req)?;
        let (Some(name), Some(phone), Some(shown)) = (
            filled(req.recipient_name.as_deref()),
            filled(req.recipient_phone.as_deref()),
            req.expected_fee_cents,
        ) else {
            return Err(invalid("The recipient's name and phone and the price shown are needed"));
        };
        let pickup = req.pickup_address.clone().unwrap_or_else(|| order.address.clone());
        check_address(&pickup)?;
        check_address(&req.destination)?;
        if let Some(day) = req.visit_on {
            check_visit_day(day, &pickup.country_code, Utc::now())?;
        }
        let (booking, _) = Self::booking(&order, &boxes);
        let pieces: Vec<PieceInput> = boxes
            .iter()
            .zip(&req.weights_grams)
            .map(|(b, &weight_grams)| PieceInput {
                weight_grams,
                length_cm: None,
                width_cm: None,
                height_cm: None,
                description: Some(b.size_name.clone()),
            })
            .collect();

        let mut cmd = command(asker, &order, Visit {
            customer_name: name.to_owned(),
            customer_phone: normalize_phone(phone),
            origin: pickup,
            destination: req.destination.clone(),
            // The app books an air box as `express`.
            service_type: match req.freight_mode {
                FreightMode::Sea => "balikbayan",
                FreightMode::Air => "express",
            },
            weight_grams: req.weights_grams.iter().sum(),
            idempotency_key: key.clone(),
            job: BoxOrderJob::Ready(booking),
            visit_on: req.visit_on,
        });
        cmd.pieces = Some(pieces);
        cmd.pay_by_card = card;
        cmd.description = req.description.clone();
        cmd.declared_value_cents = req.declared_value_cents;
        cmd.freight_mode = Some(req.freight_mode);
        cmd.redeem_points = req.redeem_points && asker.caller == Caller::Customer;
        cmd.expected_fee_cents = Some(shown);
        cmd.partner = Some(ChosenPartner {
            carrier_id: order.carrier_id,
            origin_name: order.origin_name.clone(),
            currency: order.currency.clone(),
        });
        cmd.validate().map_err(|e| AppError::Validation(e.to_string()))?;

        let claim = self.claim(&order, &req.box_ids, &key).await?;
        match self.shipments.create(cmd).await {
            Ok(mut done) => {
                // A replay can answer here too.
                if asker.caller != Caller::Customer {
                    done.checkout_url = None;
                }
                if let Err(e) = Self::check_own(&order, &done.shipment, false) {
                    self.give_back(&order, claim, &key, &req.box_ids).await?;
                    return Err(e);
                }
                self.attach(&order, &key, &req.box_ids, done.shipment.id.inner()).await;
                Ok(done)
            }
            Err(e) => match self.shipment_of(order.tenant_id, &key).await? {
                Some(sent) => self.sent(asker, &order, &req.box_ids, &key, sent).await,
                None => {
                    self.give_back(&order, claim, &key, &req.box_ids).await?;
                    Err(e)
                }
            },
        }
    }

    /// Frees what this request claimed. A resumed claim may belong to a request
    /// still running.
    async fn give_back(&self, order: &BoxOrderRecord, claim: Claim, key: &str, ids: &[Uuid]) -> AppResult<()> {
        if claim != Claim::Fresh {
            return Ok(());
        }
        self.repo.release(order.tenant_id, order.id, key, ids).await.map_err(AppError::Internal)
    }

    async fn claim(&self, order: &BoxOrderRecord, ids: &[Uuid], key: &str) -> AppResult<Claim> {
        let (tenant, id) = (order.tenant_id, order.id);
        let claim = self.repo.claim(tenant, id, ids, key).await.map_err(AppError::Internal)?;
        if claim != Claim::Taken {
            return Ok(claim);
        }
        // A request that died with a box held: finish or free it.
        let before = Utc::now() - Duration::minutes(STALE_CLAIM_MINUTES);
        for (old, held) in self.repo.stale_claims(tenant, id, ids, before).await.map_err(AppError::Internal)? {
            match self.shipment_of(tenant, &old).await? {
                Some(sent) => {
                    Self::check_own(order, &sent, false)?;
                    self.attach(order, &old, &held, sent.id.inner()).await;
                }
                None => self.repo.release(tenant, id, &old, &held).await.map_err(AppError::Internal)?,
            }
        }
        match self.repo.claim(tenant, id, ids, key).await.map_err(AppError::Internal)? {
            Claim::Taken => Err(coded(BOX_ALREADY_SENT, "One of these boxes is already being sent")),
            claim => Ok(claim),
        }
    }

    /// The shipment exists whatever happens here; a retry or a later claim attaches it.
    async fn attach(&self, order: &BoxOrderRecord, key: &str, ids: &[Uuid], shipment_id: Uuid) {
        match self.repo.attach(order.tenant_id, order.id, key, ids, shipment_id).await {
            Ok(rows) if rows >= ids.len() as u64 => {}
            Ok(rows) => {
                tracing::error!(order_id = %order.id, %shipment_id, rows, boxes = ids.len(), "box order: not every box is on the shipment");
            }
            Err(e) => {
                tracing::error!(order_id = %order.id, %shipment_id, error = %e, "box order: shipment not attached to its boxes");
            }
        }
    }

    /// Answers with the shipment a key already has.
    async fn sent(
        &self,
        asker: &Asker,
        order: &BoxOrderRecord,
        ids: &[Uuid],
        key: &str,
        shipment: Shipment,
    ) -> AppResult<CreateShipmentResult> {
        Self::check_own(order, &shipment, false)?;
        // A cancelled shipment sent nothing: its boxes stay free.
        if shipment.status != ShipmentStatus::Cancelled {
            self.attach(order, key, ids, shipment.id.inner()).await;
        }
        let fee = self.shipments.repo.booking_fee(shipment.id.inner()).await.map_err(AppError::Internal)?;
        let unpaid = shipment.payment_status == PaymentRequirement::AwaitingPayment
            && shipment.status != ShipmentStatus::Cancelled;
        let checkout_url = if unpaid && asker.caller == Caller::Customer {
            self.shipments.repo.checkout_url(shipment.id.inner()).await.map_err(AppError::Internal)?
        } else {
            None
        };
        Ok(CreateShipmentResult { shipment, checkout_url, fee, discounts_unavailable: false })
    }

    // ── Cancel and close ─────────────────────────────────────────────────────

    pub async fn cancel(&self, asker: &Asker, id: Uuid) -> AppResult<BoxOrderView> {
        let order = self.owned(asker, id).await?;
        let shipment_id = order.packing_shipment_id;
        match order.state() {
            OrderState::PackingOrdered => {
                if let Some(shipment_id) = shipment_id {
                    // The order was checked above; the shipment is its own.
                    self.shipments
                        .cancel(CancelShipmentCommand {
                            shipment_id,
                            reason: "Box order cancelled".into(),
                            acting_as: ActingAs::User(Actor {
                                tenant_id: asker.tenant_id,
                                user_id: asker.user_id,
                                tenant_wide: true,
                            }),
                        })
                        .await?;
                }
            }
            // The visit ends with the order, or it could be planned again and
            // delivered with nothing to collect.
            OrderState::PackingFailed => {
                if let Some(shipment_id) = shipment_id {
                    let by = ActingAs::User(Actor {
                        tenant_id: asker.tenant_id,
                        user_id: asker.user_id,
                        tenant_wide: true,
                    });
                    self.shipments.cancel_failed_visit(shipment_id, "Box order cancelled", &by).await?;
                }
            }
            // The visit was cancelled and the order not yet marked.
            OrderState::Cancelled if order.cancelled_at.is_none() => {}
            _ => {
                return Err(AppError::BusinessRule(
                    "An order can be cancelled only before the packing is delivered".into(),
                ))
            }
        }
        self.repo.mark_cancelled(asker.tenant_id, id).await.map_err(AppError::Internal)?;
        self.view(asker, id).await
    }

    /// The customer of an unpaid card order pays cash instead.
    pub async fn pay_cash(&self, asker: &Asker, id: Uuid, shipment_id: Uuid) -> AppResult<BoxOrderView> {
        if asker.caller != Caller::Customer {
            return Err(AppError::Forbidden { resource: "box orders".into() });
        }
        let order = self.owned(asker, id).await?;
        // A cancelled shipment is still the order's: the refusal then says so.
        let own = order.packing_shipment_id == Some(shipment_id)
            || order.boxes.iter().any(|b| {
                b.shipment_id == Some(shipment_id)
                    || b.payment.as_ref().is_some_and(|p| p.shipment_id == shipment_id)
            });
        if !own {
            return Err(AppError::NotFound { resource: "Shipment", id: shipment_id.to_string() });
        }
        self.shipments.switch_to_cash(asker.tenant_id, shipment_id).await?;
        self.view(asker, id).await
    }

    pub async fn close(&self, asker: &Asker, id: Uuid) -> AppResult<BoxOrderView> {
        let order = self.owned(asker, id).await?;
        if order.state() != OrderState::WithCustomer {
            return Err(AppError::BusinessRule("Only an order with boxes at the customer can be closed".into()));
        }
        if order.box_payment_waiting() {
            return Err(AppError::BusinessRule("A card payment for a box is still waiting".into()));
        }
        self.repo.mark_closed(asker.tenant_id, id).await.map_err(AppError::Internal)?;
        self.view(asker, id).await
    }

    // ── A new size at the door (internal) ────────────────────────────────────

    /// The shipment's facts, if it is a partner's sea box still to be collected
    /// with no card payment open.
    async fn repriceable(&self, shipment_id: Uuid) -> AppResult<(RepriceFacts, BookedPartner, i64, String)> {
        let facts = self
            .repo
            .reprice_facts(shipment_id)
            .await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Shipment", id: shipment_id.to_string() })?;
        let refused = || coded(NOT_REPRICEABLE, "This shipment's price cannot be changed");
        let by_sea = match facts.freight_mode.as_deref() {
            Some(mode) => mode == "sea",
            // Booked before the mode was stored: the price says whether it flies.
            None => {
                facts.service_type == "balikbayan"
                    && !facts.breakdown["rows"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|r| r["label"].as_str().is_some_and(|l| l.starts_with("Air"))))
            }
        };
        let waiting = matches!(facts.status.as_str(), "pending" | "confirmed" | "pickup_assigned");
        if !by_sea || !waiting || facts.paid_cents.is_none() || facts.service_type == PACKING_SERVICE {
            return Err(refused());
        }
        let (Some(carrier_id), Some(rate_version), Some(origin_name), Some(total), Some(currency)) = (
            facts.carrier_id,
            facts.rate_version,
            facts.origin_name.clone(),
            facts.fee_cents,
            facts.fee_currency.clone(),
        ) else {
            return Err(refused());
        };
        let partner = BookedPartner { carrier_id, rate_version, origin_name };
        Ok((facts, partner, total, currency))
    }

    pub async fn reprice_sizes(&self, shipment_id: Uuid) -> AppResult<RepriceSizes> {
        let (facts, partner, total_cents, currency) = self.repriceable(shipment_id).await?;
        // Already booked, so accepted work, with or without a box order.
        let answer = self
            .shipments
            .box_pricer
            .box_sizes(facts.tenant_id, partner.carrier_id, Some(partner.rate_version), true)
            .await
            .map_err(pricer_error)?;
        Ok(RepriceSizes { sizes: answer.sizes, boxes: facts.weights.len(), currency, total_cents })
    }

    pub async fn reprice(&self, shipment_id: Uuid, req: RepriceRequest) -> AppResult<Repriced> {
        let (facts, partner, old_total, currency) = self.repriceable(shipment_id).await?;
        if req.size_ids.len() != facts.weights.len() {
            return Err(invalid("Give one size for each box"));
        }
        let query = BoxOfferQuery {
            tenant_id: facts.tenant_id,
            currency: currency.clone(),
            mode: FreightMode::Sea,
            carrier_id: Some(partner.carrier_id),
            origin_name: Some(partner.origin_name.clone()),
            from: facts.from.clone(),
            to: facts.to.clone(),
            boxes: facts
                .weights
                .iter()
                .zip(&req.size_ids)
                .map(|(&weight_grams, size)| BoxSpec {
                    weight_grams,
                    length_cm: None,
                    width_cm: None,
                    height_cm: None,
                    size_id: Some(size.clone()),
                })
                .collect(),
            rate_version: Some(partner.rate_version),
            // Already booked, so accepted work, with or without a box order.
            placed_order: true,
        };
        let offer = chosen_offer(self.shipments.box_pricer.as_ref(), &query).await?;
        let rows = with_credit(offer.rows, facts.credit_cents, facts.taken_off_shipping);
        // What was given at booking stays given.
        let stored = |name: &str| facts.breakdown[name].as_i64().unwrap_or(0);
        let off = Discounts {
            tier_off_cents: stored("tier_discount_cents"),
            points_off_cents: stored("points_discount_cents"),
            points_spent: stored("points_spent"),
        };
        let price = Price::new(&currency, rows, off);
        if let Some(agreed) = req.agreed_total_cents {
            if agreed != price.amount_cents {
                return Err(price_changed(&price));
            }
            let mut breakdown = serde_json::to_value(&price).map_err(|e| AppError::Internal(e.into()))?;
            breakdown["size_ids"] = serde_json::json!(req.size_ids);
            let stored = self
                .repo
                .store_box_price(&NewBoxPrice {
                    tenant_id: facts.tenant_id,
                    shipment_id,
                    total_cents: price.amount_cents,
                    breakdown,
                    size_ids: req.size_ids.clone(),
                    actor_id: req.actor_id,
                })
                .await
                .map_err(AppError::Internal)?;
            if !stored {
                return Err(coded(NOT_REPRICEABLE, "This shipment's price cannot be changed"));
            }
        }
        Ok(Repriced {
            changed: price.amount_cents != old_total,
            total_cents: price.amount_cents,
            due_cents: due_cents(price.amount_cents, facts.paid_cents.unwrap_or(0)),
            paid_cents: facts.paid_cents.filter(|c| *c > 0),
            currency,
            rows: price.rows,
        })
    }
}
