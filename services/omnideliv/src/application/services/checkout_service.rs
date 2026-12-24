//! Checkout — the commit path.
//!
//! Deliberately not reachable from any agent tool. The mesh proposes; a human
//! tap commits. Everything here moves money or dispatches a courier, which is
//! exactly the set of actions no `AgentRole` is permitted to reach.

use std::sync::Arc;

use uuid::Uuid;

use crate::application::services::order_payments::OrderPayments;
use crate::config::DEFAULT_MAX_DELIVERY_KM;
use crate::domain::entities::eta::{haversine_km, LatLng};
use crate::domain::entities::{
    Basket, BasketStatus, ConsolidationPlan, Fulfilment, Order, OrderSource, PaymentMethod,
    PendingStop, Tariff, TemperatureClass, VendorLeg,
};
use crate::domain::repositories::{BasketRepository, OrderRepository, VendorRepository};

#[derive(Debug, thiserror::Error)]
pub enum CheckoutError {
    #[error("basket {0} not found")]
    BasketNotFound(Uuid),
    #[error("basket has {0} line(s) awaiting review — the customer must decide first")]
    AwaitingReview(usize),
    #[error("basket is empty")]
    EmptyBasket,
    #[error("vendor {0} is no longer orderable")]
    VendorUnavailable(Uuid),
    #[error("no courier available")]
    NoCourier,
    /// This basket already has its order. A retried or double-tapped checkout
    /// lands here instead of placing a second order and a second charge.
    #[error("this basket has already been ordered")]
    AlreadyPlaced,
    /// The basket was edited while this checkout was pricing it. Nothing was
    /// placed; the customer should look at the basket again and retry.
    #[error("your basket changed while checking out — review it and try again")]
    BasketChanged,
    #[error("This store is not taking orders online yet.")]
    OrderingOff,
    #[error("That address is too far from the store. It delivers within {limit_km} km.")]
    TooFar { limit_km: f64 },
    #[error(
        "You already have {MAX_OPEN_CASH_ORDERS} orders on the way. You can order again once one arrives."
    )]
    TooManyOpenOrders,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Unfinished cash orders one customer may have before a web order is refused.
pub const MAX_OPEN_CASH_ORDERS: i64 = 2;

/// How far the first offer reaches. The recovery sweep widens from here.
pub const FIRST_OFFER_RADIUS_KM: f64 = 5.0;

/// Read-only capacity, for deciding whether a delivery can be promised.
///
/// Separate from `CourierDispatch` because the callers are different: this is
/// what the Fleet agent asks while planning, and it must never be able to
/// dispatch as a side effect of asking.
#[async_trait::async_trait]
pub trait CourierSupply: Send + Sync {
    /// Couriers who could take a job at this point right now.
    async fn available_near(
        &self,
        tenant_id: Uuid,
        lat: f64,
        lng: f64,
        radius_km: f64,
    ) -> anyhow::Result<usize>;
}

/// One pickup, reduced to what a courier needs before they commit.
pub struct CardStop {
    pub vendor_name: String,
    pub vertical:    String,
    pub temperature: String,
}

/// The pre-claim summary handed to field-ops as an opaque blob.
///
/// Names businesses but never the customer. `offer_to_nearest` fans out to the
/// nearest N couriers, so every field here reaches people who will decline this
/// job: a vendor is a public storefront, a delivery address is not.
pub fn build_offer_card(
    stops: &[CardStop],
    distance_m: i64,
    deadline_hint_mins: i64,
) -> serde_json::Value {
    // Deduplicated, order-preserving. Two restaurants must not read as a more
    // varied run than it is, and the first vertical is the one the courier will
    // reach first.
    let mut verticals: Vec<&str> = Vec::new();
    let mut temperature: Vec<&str> = Vec::new();
    for s in stops {
        if !verticals.contains(&s.vertical.as_str()) {
            verticals.push(&s.vertical);
        }
        if !temperature.contains(&s.temperature.as_str()) {
            temperature.push(&s.temperature);
        }
    }

    serde_json::json!({
        // Bumped only on a breaking change. The app renders defensively on an
        // unknown version rather than failing to draw the offer at all.
        "v": 1,
        // Pickups plus the single dropoff. A courier counts doors, not legs.
        "stops": stops.len() + 1,
        "pickups": stops.len(),
        "distance_m": distance_m,
        "deadline_hint_mins": deadline_hint_mins,
        "vendors": stops.iter().map(|s| s.vendor_name.clone()).collect::<Vec<_>>(),
        "verticals": verticals,
        "temperature": temperature,
    })
}

/// Placing an order requires a courier. The trait keeps `services/omnideliv`
/// from depending on field-ops types directly — a product service calling a
/// platform service through an interface it owns, not the reverse.
#[async_trait::async_trait]
pub trait CourierDispatch: Send + Sync {
    /// Offer the job to nearby couriers. Returns the assignment ids offered.
    ///
    /// The earning travels with the offer: field-ops credits the courier on
    /// delivery from what we declare here, because pricing is ours and a
    /// platform tier that computed pay would need every product's tariff.
    #[allow(clippy::too_many_arguments)]
    ///
    /// `radius_km` is explicit so a retry can widen the search. The first offer
    /// goes near; an order nobody took goes wider, which is the only lever
    /// available before giving up and calling a human.
    ///
    /// `cod_amount_cents` is the cash the courier collects at the door. Today
    /// it is the order's grand total, because every OmniDeliv order is
    /// cash-on-delivery. It becomes 0 for prepaid orders when that rail exists
    /// — an amount rather than a payment-method flag, so that change is a value
    /// change and not a new branch through dispatch.
    ///
    /// `offer_card` is the pre-claim summary a courier judges the job by. It is
    /// opaque to field-ops, which stores and returns it without reading it, and
    /// it is disclosed to every courier in the fan-out -- so it must never carry
    /// the customer's identity or any street address. `None` is legal: the card
    /// is an affordance, not a precondition for dispatch.
    ///
    /// `pickup_refs` are the vendors still to be collected from. field-ops
    /// stores them opaquely and compares them with what the courier reports.
    async fn offer(
        &self,
        tenant_id: Uuid,
        order_id: Uuid,
        lat: f64,
        lng: f64,
        radius_km: f64,
        trip_cents: i64,
        tip_cents: i64,
        cod_amount_cents: i64,
        offer_card: Option<serde_json::Value>,
        pickup_refs: Vec<Uuid>,
    ) -> anyhow::Result<Vec<Uuid>>;

    /// Take back every still-open offer for this order: the job is gone (every
    /// restaurant refused). A courier who already claimed it is not touched;
    /// claiming expires the other offers on its own. Returns how many offers
    /// were withdrawn.
    ///
    /// Defaulted to a no-op so a test double with no opinion need not
    /// implement it. The field-ops client overrides it.
    async fn withdraw(&self, _tenant_id: Uuid, _order_id: Uuid) -> anyhow::Result<u64> {
        Ok(0)
    }
}

/// What `place` hands back: the order it built, plus — for `PaymentMethod::Online`
/// only — the hosted-checkout URL the customer must complete before a courier
/// is ever offered the job. `None` for `Cod`, which never opens a gateway
/// session.
pub struct PlaceOutcome {
    pub order: Order,
    pub checkout_url: Option<String>,
}

pub struct CheckoutService {
    baskets:  Arc<dyn BasketRepository>,
    vendors:  Arc<dyn VendorRepository>,
    dispatch: Arc<dyn CourierDispatch>,
    payments: Arc<dyn OrderPayments>,
    /// Read only, for the open-order limit.
    orders:   Arc<dyn OrderRepository>,
    /// The currency every `authorize` call is opened in. One value for the
    /// whole service rather than per-request: OmniDeliv has no multi-currency
    /// concept anywhere else in this crate (baskets, prices and fees are all
    /// bare cents with no currency tag), so introducing one only for the
    /// payments boundary would be a precision this feature does not need yet.
    currency: String,
    /// Base URL the customer's browser/WebView is redirected to after
    /// completing (or abandoning) the hosted checkout page — the gateway's
    /// `return_url`. `order.id` is appended as a query parameter so the
    /// landing page can look the order back up.
    payment_return_url_base: String,
    tariff: Tariff,
    max_delivery_km: f64,
}

impl CheckoutService {
    pub fn new(
        baskets: Arc<dyn BasketRepository>,
        vendors: Arc<dyn VendorRepository>,
        dispatch: Arc<dyn CourierDispatch>,
        payments: Arc<dyn OrderPayments>,
        orders: Arc<dyn OrderRepository>,
        currency: String,
        payment_return_url_base: String,
    ) -> Self {
        Self {
            baskets, vendors, dispatch, payments, orders, currency, payment_return_url_base,
            tariff: Tariff::default(),
            max_delivery_km: DEFAULT_MAX_DELIVERY_KM,
        }
    }

    pub fn with_tariff(mut self, tariff: Tariff) -> Self {
        self.tariff = tariff;
        self
    }

    pub fn with_max_delivery_km(mut self, km: f64) -> Self {
        self.max_delivery_km = km;
        self
    }

    /// Place an order from a reviewed basket.
    ///
    /// Order of operations matters. The basket is validated, vendors re-checked
    /// and legs computed *before* anything irreversible happens, so a failure
    /// here leaves no money moved and no courier dispatched.
    ///
    /// `customer_login` and `customer_phone_claim` both come from the validated
    /// token and never from the request body — a client-supplied contact would
    /// let anyone put an arbitrary phone number on an order, and that is a
    /// number a courier would then call.
    ///
    /// The phone claim is preferred; the login is only decoded when the token
    /// predates identity carrying the number.
    ///
    /// `payment_method` decides everything after the order itself is built:
    /// `Cod` offers the job to couriers immediately, exactly as before this
    /// parameter existed. `Online` opens an authorization hold instead and
    /// defers the courier offer to the `payment.intent.authorized` consumer
    /// — see the module doc comment on `infrastructure::messaging::payment_consumer`
    /// for why that has to be a separate, asynchronous step rather than
    /// something this method can simply wait for.
    ///
    /// `customer_id` is the caller (from the token): a basket that is not
    /// theirs reads as not found. The basket is claimed (`draft` ->
    /// `confirmed`) once it has passed every check and before anything
    /// irreversible, and handed back only if this checkout fails before money
    /// or a courier moved — never when another checkout holds it.
    #[allow(clippy::too_many_arguments)]
    pub async fn place(
        &self,
        tenant_id: Uuid,
        customer_id: Uuid,
        basket_id: Uuid,
        tip_cents: i64,
        delivery_lat: f64,
        delivery_lng: f64,
        customer_login: &str,
        customer_phone_claim: Option<&str>,
        delivery_note: Option<&str>,
        payment_method: PaymentMethod,
        fulfilment: Fulfilment,
        source: OrderSource,
    ) -> Result<PlaceOutcome, CheckoutError> {
        let mut claimed = false;
        let result = self
            .place_claimed(
                &mut claimed, tenant_id, customer_id, basket_id, tip_cents, delivery_lat,
                delivery_lng, customer_login, customer_phone_claim, delivery_note,
                payment_method, fulfilment, source,
            )
            .await;
        // Handed back ONLY when nothing left this service. `NoCourier` is an
        // empty offer: no task, no hold. Any other error after the claim came
        // from dispatch or the payment gateway and is ambiguous — a timeout
        // can follow a real offer or a real authorization hold — so the
        // basket stays closed rather than invite a second order and a second
        // hold on retry. Such an order is the recovery sweep's to reconcile.
        if claimed && matches!(result, Err(CheckoutError::NoCourier)) {
            if let Err(e) = self.baskets.release_checkout(tenant_id, basket_id).await {
                tracing::error!(err = %e, %basket_id,
                    "could not release a basket after a failed checkout — it stays closed");
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn place_claimed(
        &self,
        claimed: &mut bool,
        tenant_id: Uuid,
        customer_id: Uuid,
        basket_id: Uuid,
        tip_cents: i64,
        delivery_lat: f64,
        delivery_lng: f64,
        customer_login: &str,
        customer_phone_claim: Option<&str>,
        delivery_note: Option<&str>,
        payment_method: PaymentMethod,
        fulfilment: Fulfilment,
        source: OrderSource,
    ) -> Result<PlaceOutcome, CheckoutError> {
        let basket: Basket = self
            .baskets
            .find_by_id(tenant_id, basket_id)
            .await
            .map_err(CheckoutError::Other)?
            .filter(|b| b.customer_id == customer_id)
            .ok_or(CheckoutError::BasketNotFound(basket_id))?;

        if basket.status != BasketStatus::Draft {
            return Err(CheckoutError::AlreadyPlaced);
        }

        // The customer must resolve every substitution first — Screen C exists
        // precisely so this cannot be silently skipped.
        let pending = basket.lines_awaiting_review().len();
        if pending > 0 {
            return Err(CheckoutError::AwaitingReview(pending));
        }

        // Sorted by vendor id: `subtotals_by_vendor` returns a HashMap, whose
        // iteration order varies between runs. Leaving it unsorted would give
        // an order's legs a different sequence on every placement, which makes
        // the persisted rows and any test over them nondeterministic for no
        // reason. It does not affect the money — the sums are order-independent.
        let mut subtotals: Vec<(Uuid, i64)> = basket.subtotals_by_vendor().into_iter().collect();
        subtotals.sort_by_key(|(vendor_id, _)| *vendor_id);

        if subtotals.is_empty() {
            return Err(CheckoutError::EmptyBasket);
        }

        // Re-check every vendor at commit time. A vendor that paused since the
        // basket was assembled must not receive a dispatched courier.
        let mut legs = Vec::with_capacity(subtotals.len());
        let mut stops = Vec::with_capacity(subtotals.len());
        // Built from the same vendor read, so the card cannot describe a
        // different set of stops from the one the order is placed with.
        let mut card_stops = Vec::with_capacity(subtotals.len());

        for (vendor_id, subtotal) in &subtotals {
            let vendor = self
                .vendors
                .find_by_id(tenant_id, *vendor_id)
                .await
                .map_err(CheckoutError::Other)?
                .ok_or(CheckoutError::VendorUnavailable(*vendor_id))?;

            if !vendor.is_orderable() {
                return Err(CheckoutError::VendorUnavailable(*vendor_id));
            }

            // A diner is already in the room: neither rule below is about them.
            if fulfilment.needs_a_courier() {
                if source == OrderSource::Web && !vendor.takes_web_orders() {
                    return Err(CheckoutError::OrderingOff);
                }
                // A store never placed on the map is left unlimited for the app,
                // which took its orders before there was a limit.
                if vendor.has_location() || source == OrderSource::Web {
                    let km = haversine_km(
                        LatLng { lat: vendor.lat, lng: vendor.lng },
                        LatLng { lat: delivery_lat, lng: delivery_lng },
                    );
                    // An impossible point can come out as NaN, which is not
                    // "above the limit": anything not known to be near is far.
                    if !km.is_finite() || km > self.max_delivery_km {
                        return Err(CheckoutError::TooFar { limit_km: self.max_delivery_km });
                    }
                }
            }

            legs.push(VendorLeg::settle(tenant_id, vendor.id, *subtotal, vendor.commission_bps));
            let temp = temperature_for(&vendor);
            card_stops.push(CardStop {
                vendor_name: vendor.name.clone(),
                vertical:    vendor.vertical.as_str().to_string(),
                temperature: temp.as_str().to_string(),
            });
            stops.push(PendingStop {
                vendor_id:         vendor.id,
                prep_time_minutes: vendor.prep_time_minutes,
                temperature_class: temp,
            });
        }

        // Here rather than in the handler so that a basket already ordered still
        // answers `AlreadyPlaced`: a retry after a lost answer must find its order.
        if source == OrderSource::Web
            && payment_method == PaymentMethod::Cod
            && fulfilment.needs_a_courier()
            && self
                .orders
                .count_open_cash(tenant_id, customer_id)
                .await
                .map_err(CheckoutError::Other)?
                >= MAX_OPEN_CASH_ORDERS
        {
            return Err(CheckoutError::TooManyOpenOrders);
        }

        // `flat` means flat per order, not identical across baskets: both rise
        // with each extra stop.
        let flat_fee_cents = self.tariff.customer_fee(stops.len());
        let courier_trip_cents = self.tariff.courier_trip(stops.len());

        let plan = ConsolidationPlan::sequence(tenant_id, basket.id, stops, 0, flat_fee_cents);

        // The courier's only way to reach the customer. `phone_from_login`
        // returns `None` for a real mailbox, so an account created any other
        // way leaves the manifest without a number rather than showing the
        // courier an email local-part to dial.
        let customer_phone = crate::domain::entities::order::contact_phone(
            customer_phone_claim,
            customer_login,
        );

        let mut order = Order::place(
            tenant_id, basket.customer_id, basket.id, plan.id,
            legs, flat_fee_cents, tip_cents, courier_trip_cents,
            delivery_lat, delivery_lng,
        )
        // No display name on the OTP path — identity has none to give, and a
        // fabricated one would be worse than an honest blank.
        .with_customer_contact(None, customer_phone)
        .with_source(source)
        // The one field the customer types. Cleaned and bounded here rather
        // than trusted: it reaches a courier's screen verbatim.
        .with_delivery_note(crate::domain::entities::order::clean_delivery_note(delivery_note));

        // Applied before anything irreversible: `for_dine_in` also strips the
        // delivery economics, and the database CHECK refuses a dine-in row that
        // still carries them. Doing it after the payment branch would fail the
        // save at the very end of checkout, with money already moved.
        if !fulfilment.needs_a_courier() {
            order = order.for_dine_in();
        }

        // Claimed here: after every check that can refuse the basket (so a
        // refused one stays editable) and before anything irreversible. Losing
        // the race means another checkout of this basket is already placing
        // its order.
        if !self
            .baskets
            .claim_for_checkout(tenant_id, basket_id, basket.version)
            .await
            .map_err(CheckoutError::Other)?
        {
            // Lost: either another checkout holds it, or an edit moved the
            // version under us. Only the second is worth retrying.
            let now = self
                .baskets
                .find_by_id(tenant_id, basket_id)
                .await
                .map_err(CheckoutError::Other)?;
            return Err(match now {
                Some(b) if b.status == BasketStatus::Draft => CheckoutError::BasketChanged,
                _ => CheckoutError::AlreadyPlaced,
            });
        }
        *claimed = true;

        // Only now does anything irreversible happen.
        // The longest prep time is the earliest the courier can expect to leave
        // the last pickup, which is the only deadline signal available before a
        // routing service exists. Stated as a hint, and named one.
        let deadline_hint_mins =
            plan.stops.iter().map(|s| s.prep_time_minutes as i64).max().unwrap_or(0);
        let card = build_offer_card(&card_stops, plan.total_distance_m as i64, deadline_hint_mins);

        // A dine-in order has no courier leg at all: the food crosses a room.
        //
        // This used to return here unconditionally, which silently discarded
        // `payment_method` — a diner asking to pay online got an unpaid order
        // and no checkout page, because the match below was never reached. Only
        // the COD half genuinely has nothing left to do.
        if !fulfilment.needs_a_courier() && payment_method == PaymentMethod::Cod {
            return Ok(PlaceOutcome { order, checkout_url: None });
        }

        match payment_method {
            PaymentMethod::Cod => {
                // Byte-identical to every checkout before this feature existed:
                // `order.cod_amount_cents()` is `grand_total_cents - 0` here,
                // because `with_payment` is never called on this branch and
                // `prepaid_amount_cents` stays at `Order::place`'s default of 0.
                let offered = self
                    .dispatch
                    .offer(tenant_id, order.id, delivery_lat, delivery_lng, FIRST_OFFER_RADIUS_KM,
                           order.courier_trip_cents, order.tip_cents,
                           order.cod_amount_cents(),
                           Some(card), order.outstanding_pickups())
                    .await
                    .map_err(CheckoutError::Other)?;

                if offered.is_empty() {
                    // No charge, no order. Better to tell the customer now than
                    // to take payment for a delivery nobody can make.
                    return Err(CheckoutError::NoCourier);
                }

                order.courier_task_id = offered.first().copied();

                // Offered, not yet claimed. Without this the order sits in
                // `Placed` until a courier accepts, and `AwaitingCourier` is a
                // state nothing ever enters — which would also hide the
                // distinction the recovery sweep needs between "we never
                // managed to offer it" and "we offered it and nobody took it".
                //
                // Infallible from `Placed`, and the sweep still catches an
                // order left in `Placed` anyway, so a failure here is logged
                // rather than failing a checkout whose courier is already
                // offered.
                if let Err(e) = order.courier_offered() {
                    tracing::error!(err = %e, order_id = %order.id,
                        "could not mark the order awaiting a courier");
                }

                Ok(PlaceOutcome { order, checkout_url: None })
            }

            PaymentMethod::Online => {
                // The whole order, prepaid — see the module-level design note
                // on partial prepay for why this call site is the only place
                // that currently ever passes anything other than 0 or the full
                // total to `with_payment`.
                let prepaid_amount_cents = order.grand_total_cents;
                order = order.with_payment(PaymentMethod::Online, prepaid_amount_cents);

                // The offer card is for a courier, so a dine-in order gets
                // none. Attaching one anyway would leave the authorized
                // consumer holding a card for a job that must never be
                // offered — the food crosses a room.
                if fulfilment.needs_a_courier() {
                    // Held for the `payment.intent.authorized` consumer, which
                    // offers the job with this exact card rather than trying to
                    // reconstruct one later from less information — see the
                    // field doc comment on `Order::pending_offer_card`.
                    order = order.with_pending_offer_card(Some(card));
                }

                let return_url = format!(
                    "{}?order_id={}",
                    self.payment_return_url_base.trim_end_matches('/'),
                    order.id,
                );

                // Ring-fence the funds; do NOT offer the job yet. The courier
                // offer is deferred to whenever `payment.intent.authorized`
                // actually lands — which may be seconds or minutes from now,
                // depending on how long the customer takes on the hosted
                // checkout page this call returns a URL for.
                let authorized = self
                    .payments
                    .authorize(tenant_id, order.id, order.grand_total_cents, &self.currency, &return_url)
                    .await
                    .map_err(CheckoutError::Other)?;

                order.payment_intent_id = Some(authorized.intent_id);
                // Persisted, not just returned. Returned-only, this URL existed
                // for exactly one HTTP response: a customer who left the hosted
                // page before paying — a call, a backgrounded app, a Back tap —
                // had an order that could never be paid for and no route back to
                // it. See `Order::resumable_checkout_url` for when it may be
                // handed out again.
                order.payment_checkout_url = Some(authorized.checkout_url.clone());

                Ok(PlaceOutcome { order, checkout_url: Some(authorized.checkout_url) })
            }
        }
    }
}

/// A vendor's temperature class, from its vertical. Coarse but honest: a
/// per-item classification needs a `temperature_class` column on catalog_items,
/// which is a catalog change rather than a checkout one.
fn temperature_for(vendor: &crate::domain::entities::Vendor) -> TemperatureClass {
    use crate::domain::entities::Vertical::*;
    match vendor.vertical {
        Restaurant => TemperatureClass::Hot,
        Grocery | Florist => TemperatureClass::Chilled,
        Pharmacy | Retail => TemperatureClass::Ambient,
    }
}

#[cfg(test)]
mod offer_card {
    use super::*;

    fn stop(name: &str, vertical: &str, temp: &str) -> CardStop {
        CardStop {
            vendor_name: name.to_string(),
            vertical:    vertical.to_string(),
            temperature: temp.to_string(),
        }
    }

    /// Enough to judge the job: how much work, how far, what kind. The pay rides
    /// on the assignment itself, so it is deliberately not duplicated here.
    #[test]
    fn the_card_describes_the_shape_of_the_job() {
        let card = build_offer_card(
            &[
                stop("Kuya's Lutong Bahay", "restaurant", "hot"),
                stop("Mercury Drug", "pharmacy", "chilled"),
            ],
            4_200,
            38,
        );

        assert_eq!(card["v"], 1);
        assert_eq!(card["pickups"], 2);
        assert_eq!(card["stops"], 3, "two pickups plus the dropoff");
        assert_eq!(card["distance_m"], 4_200);
        assert_eq!(card["deadline_hint_mins"], 38);
        assert_eq!(card["verticals"], serde_json::json!(["restaurant", "pharmacy"]));
        assert_eq!(card["temperature"], serde_json::json!(["hot", "chilled"]));
        assert_eq!(
            card["vendors"],
            serde_json::json!(["Kuya's Lutong Bahay", "Mercury Drug"])
        );
    }

    /// The rule the fan-out forces, and the reason this function exists rather
    /// than the manifest being sent early. `offer_to_nearest` offers to N
    /// couriers; anything on the card is handed to everyone who was merely
    /// considered and declined. A vendor is a public storefront. A customer's
    /// address is not.
    #[test]
    fn the_card_discloses_nothing_about_the_customer() {
        let card = build_offer_card(
            &[stop("Kuya's Lutong Bahay", "restaurant", "hot")],
            1_200,
            15,
        );
        let text = serde_json::to_string(&card).unwrap().to_lowercase();

        for leaked in ["\"lat\"", "\"lng\"", "address", "customer", "phone", "notes"] {
            assert!(
                !text.contains(leaked),
                "the offer card must not carry `{leaked}` — it reaches couriers who decline"
            );
        }
    }

    /// Duplicates would tell a courier the run is more varied than it is: two
    /// restaurants is one kind of handling, not two.
    #[test]
    fn repeated_verticals_appear_once_but_pickups_still_count() {
        let card = build_offer_card(
            &[stop("Kuya's", "restaurant", "hot"), stop("Jollibee", "restaurant", "hot")],
            2_000,
            20,
        );
        assert_eq!(card["verticals"], serde_json::json!(["restaurant"]));
        assert_eq!(card["temperature"], serde_json::json!(["hot"]));
        assert_eq!(card["pickups"], 2, "deduplicating kinds must not lose stops");
    }

    /// A single-vendor order is the common case and must not read as zero work.
    #[test]
    fn one_pickup_is_still_two_stops() {
        let card = build_offer_card(&[stop("Kuya's", "restaurant", "hot")], 900, 12);
        assert_eq!(card["pickups"], 1);
        assert_eq!(card["stops"], 2);
    }
}

#[cfg(test)]
mod place_tests {
    use super::*;
    use std::sync::Mutex;

    use crate::application::services::order_payments::AuthorizedIntent;
    use crate::domain::entities::{Basket, BasketLine, OrderStatus, PaymentStatus, Vendor, Vertical};

    fn tenant() -> Uuid { Uuid::from_u128(1) }

    fn a_vendor(tenant_id: Uuid) -> Vendor {
        let mut v = Vendor::new(
            tenant_id, Vertical::Restaurant, "Kuya's Lutong Bahay".into(),
            "123 Mabini St".into(), 14.5995, 120.9842,
        );
        v.activate();
        v
    }

    fn a_basket(tenant_id: Uuid, vendor: &Vendor) -> Basket {
        let mut b = Basket::new(tenant_id, Uuid::new_v4());
        let si = b.browse_sub_intent(Vertical::Restaurant);
        b.add_line(BasketLine::propose(b.id, si, tenant_id, vendor.id, Uuid::new_v4(), 1, 34_000, "browse"));
        b
    }

    struct FakeBaskets {
        basket:   Basket,
        /// What `claim_for_checkout` answers: false = it lost.
        claim_ok: bool,
        /// What a re-read after a lost claim sees: Confirmed = another
        /// checkout won; Draft = an edit moved the version.
        after_claim: BasketStatus,
        reads:    Mutex<usize>,
        claimed:  Mutex<Vec<i64>>,
        released: Mutex<usize>,
    }
    impl FakeBaskets {
        fn of(basket: Basket) -> Self {
            Self {
                basket, claim_ok: true, after_claim: BasketStatus::Confirmed,
                reads: Mutex::new(0), claimed: Mutex::new(vec![]), released: Mutex::new(0),
            }
        }
    }
    #[async_trait::async_trait]
    impl BasketRepository for FakeBaskets {
        async fn find_by_id(&self, _t: Uuid, _id: Uuid) -> anyhow::Result<Option<Basket>> {
            let mut reads = self.reads.lock().unwrap();
            *reads += 1;
            let mut b = self.basket.clone();
            if *reads > 1 {
                b.status = self.after_claim;
            }
            Ok(Some(b))
        }
        async fn set_conflicts(
            &self, _t: Uuid, _id: Uuid, _c: &[crate::domain::entities::BasketConflict],
        ) -> anyhow::Result<()> { Ok(()) }
        async fn save(&self, _b: &Basket) -> anyhow::Result<()> { Ok(()) }
        async fn claim_for_checkout(&self, _t: Uuid, _id: Uuid, v: i64) -> anyhow::Result<bool> {
            self.claimed.lock().unwrap().push(v);
            Ok(self.claim_ok)
        }
        async fn release_checkout(&self, _t: Uuid, _id: Uuid) -> anyhow::Result<()> {
            *self.released.lock().unwrap() += 1;
            Ok(())
        }
    }

    struct FakeVendors(Vendor);
    #[async_trait::async_trait]
    impl VendorRepository for FakeVendors {
        // Checkout never touches the public storefront; these exist so the
        // fake still satisfies the trait.
        async fn find_public_storefront(&self, _h: &str) -> anyhow::Result<Option<Vendor>> {
            Ok(None)
        }
        async fn set_public_handle(&self, _t: Uuid, _v: &Vendor) -> anyhow::Result<bool> {
            Ok(false)
        }
        async fn mark_domain_verified(
            &self, _t: Uuid, _v: Uuid, _d: &str, _tok: &str,
        ) -> anyhow::Result<bool> { Ok(false) }
        async fn set_contact_phone(
            &self, _t: Uuid, _v: Uuid, _p: Option<&str>,
        ) -> anyhow::Result<bool> { Ok(false) }
        async fn mark_contact_phone_verified(
            &self, _t: Uuid, _v: Uuid, _p: &str, _m: &str, _by: Uuid,
        ) -> anyhow::Result<bool> { Ok(false) }
        async fn list_verified_domains(&self) -> anyhow::Result<Vec<String>> { Ok(vec![]) }
        async fn is_verified_domain(&self, _d: &str) -> anyhow::Result<bool> { Ok(false) }
        async fn find_by_id(&self, _t: Uuid, _id: Uuid) -> anyhow::Result<Option<Vendor>> {
            Ok(Some(self.0.clone()))
        }
        async fn save(&self, _v: &Vendor) -> anyhow::Result<()> { Ok(()) }
        async fn find_by_user(&self, _t: Uuid, _u: Uuid) -> anyhow::Result<Option<Vendor>> { Ok(None) }
        async fn list_for_tenant(&self, _t: Uuid) -> anyhow::Result<Vec<Vendor>> { Ok(vec![]) }
        async fn find_near(
            &self, _t: Uuid, _v: Vertical, _lat: f64, _lng: f64, _r: f64, _l: i64,
        ) -> anyhow::Result<Vec<Vendor>> { Ok(vec![]) }
        async fn find_by_ids(&self, _t: Uuid, _ids: &[Uuid]) -> anyhow::Result<Vec<Vendor>> {
            Ok(vec![self.0.clone()])
        }
    }

    #[derive(Default)]
    struct FakeDispatch {
        /// The `cod_amount_cents` passed on every `offer` call, in order.
        cod_offered: Mutex<Vec<i64>>,
        refs_offered: Mutex<Vec<Vec<Uuid>>>,
        respond_empty: bool,
        /// The offer call errors — the ambiguous case: a timeout may follow a
        /// real task.
        fail: bool,
    }
    #[async_trait::async_trait]
    impl CourierDispatch for FakeDispatch {
        #[allow(clippy::too_many_arguments)]
        async fn offer(
            &self, _t: Uuid, _o: Uuid, _lat: f64, _lng: f64, _r: f64,
            _trip: i64, _tip: i64, cod_amount_cents: i64, _card: Option<serde_json::Value>, refs: Vec<Uuid>
        ) -> anyhow::Result<Vec<Uuid>> {
            self.refs_offered.lock().unwrap().push(refs);
            self.cod_offered.lock().unwrap().push(cod_amount_cents);
            if self.fail {
                anyhow::bail!("dispatch timed out");
            }
            if self.respond_empty { Ok(vec![]) } else { Ok(vec![Uuid::new_v4()]) }
        }
    }

    #[derive(Default)]
    struct FakePayments {
        authorize_calls: Mutex<usize>,
    }
    #[async_trait::async_trait]
    impl OrderPayments for FakePayments {
        async fn authorize(
            &self, _t: Uuid, order_id: Uuid, amount_cents: i64, _currency: &str, _return_url: &str,
        ) -> anyhow::Result<AuthorizedIntent> {
            *self.authorize_calls.lock().unwrap() += 1;
            Ok(AuthorizedIntent {
                intent_id: Uuid::new_v4(),
                checkout_url: format!("https://pay.test/{order_id}?amount={amount_cents}"),
            })
        }
        async fn capture(&self, _intent_id: Uuid, _amount_cents: Option<i64>) -> anyhow::Result<()> { Ok(()) }
        async fn void(&self, _intent_id: Uuid) -> anyhow::Result<()> { Ok(()) }
        async fn refund(&self, _intent_id: Uuid, _amount_cents: Option<i64>, _reason: &str) -> anyhow::Result<()> {
            unreachable!("checkout never refunds")
        }
    }

    /// Answers only the open-order count.
    struct FakeOrders(i64);
    #[async_trait::async_trait]
    impl OrderRepository for FakeOrders {
        async fn save(&self, _o: &Order) -> anyhow::Result<()> { unreachable!() }
        async fn find_by_id(&self, _t: Uuid, _id: Uuid) -> anyhow::Result<Option<Order>> {
            unreachable!()
        }
        async fn find_awaiting_courier(&self) -> anyhow::Result<Vec<Order>> { unreachable!() }
        async fn count_open_cash(&self, _t: Uuid, _c: Uuid) -> anyhow::Result<i64> { Ok(self.0) }
        async fn mark_escalated(&self, _t: Uuid, _id: Uuid) -> anyhow::Result<bool> {
            unreachable!()
        }
        async fn list_escalated(
            &self, _t: Uuid,
        ) -> anyhow::Result<Vec<crate::domain::repositories::EscalatedOrder>> { unreachable!() }
        async fn list_summaries_for_customer(
            &self, _t: Uuid, _c: Uuid, _l: i64,
        ) -> anyhow::Result<Vec<crate::domain::repositories::OrderSummary>> { unreachable!() }
    }

    fn service(
        dispatch: Arc<FakeDispatch>, payments: Arc<FakePayments>, vendor: Vendor, basket: Basket,
    ) -> CheckoutService {
        service_with(dispatch, payments, vendor, Arc::new(FakeBaskets::of(basket)))
    }

    fn service_with(
        dispatch: Arc<FakeDispatch>, payments: Arc<FakePayments>, vendor: Vendor,
        baskets: Arc<FakeBaskets>,
    ) -> CheckoutService {
        CheckoutService::new(
            baskets,
            Arc::new(FakeVendors(vendor)),
            dispatch,
            payments,
            Arc::new(FakeOrders(0)),
            "AED".to_string(),
            "https://app.omnideliv.test/payment/return".to_string(),
        )
    }

    /// COD checkout must remain byte-identical to today: the gateway is never
    /// touched, the courier is offered the full grand total immediately, and
    /// the order lands in the same state it always has.
    #[tokio::test]
    async fn cod_checkout_never_touches_the_gateway_and_offers_the_full_total_immediately() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let dispatch = Arc::new(FakeDispatch::default());
        let payments = Arc::new(FakePayments::default());
        let svc = service(dispatch.clone(), payments.clone(), v, b.clone());

        let outcome = svc
            .place(tenant_id, b.customer_id, b.id, 4_000, 14.5995, 120.9842, "customer@demo.com", None, None,
                   PaymentMethod::Cod, Fulfilment::Delivery, OrderSource::App)
            .await
            .expect("cod checkout succeeds");

        assert_eq!(*payments.authorize_calls.lock().unwrap(), 0, "COD must never call the gateway");
        assert_eq!(outcome.checkout_url, None);
        assert_eq!(outcome.order.payment_method, PaymentMethod::Cod);
        assert_eq!(
            outcome.order.cod_amount_cents(), outcome.order.grand_total_cents,
            "the courier collects the entire grand total, exactly as before this feature",
        );
        assert_eq!(
            dispatch.cod_offered.lock().unwrap().as_slice(), &[outcome.order.grand_total_cents],
            "the offer must declare the full grand total, unchanged",
        );
        assert_eq!(
            dispatch.refs_offered.lock().unwrap().as_slice(), &[vec![outcome.order.legs[0].vendor_id]],
            "the offer must name what is to be collected",
        );
        assert_eq!(
            outcome.order.status, OrderStatus::AwaitingCourier,
            "COD offers the job to couriers immediately, reaching the same state as today",
        );
    }

    /// A diner paying on their phone.
    ///
    /// This used to be impossible: `place` returned for any dine-in order
    /// *before* the payment match, so `payment_method` was silently discarded
    /// and `checkout_url` was always `None`. A diner asking to pay online got
    /// an unpaid order and no payment page, with nothing reporting a problem.
    #[tokio::test]
    async fn a_dine_in_order_can_be_paid_online() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let dispatch = Arc::new(FakeDispatch::default());
        let payments = Arc::new(FakePayments::default());
        let svc = service(dispatch.clone(), payments.clone(), v, b.clone());

        let outcome = svc
            .place(tenant_id, b.customer_id, b.id, 0, 0.0, 0.0, "diner@table", None, None,
                   PaymentMethod::Online, Fulfilment::DineIn, OrderSource::App)
            .await
            .expect("a diner may pay online");

        assert!(outcome.checkout_url.is_some(), "the diner needs somewhere to pay");
        assert_eq!(*payments.authorize_calls.lock().unwrap(), 1, "a real hold is opened");
        assert_eq!(outcome.order.payment_method, PaymentMethod::Online);
        assert_eq!(outcome.order.prepaid_amount_cents, outcome.order.grand_total_cents);

        // Still dine-in: no courier, and none of the delivery economics.
        assert!(
            dispatch.cod_offered.lock().unwrap().is_empty(),
            "the food crosses a room -- no courier may ever be offered",
        );
        assert_eq!(outcome.order.delivery_fee_cents, 0);
        assert_eq!(outcome.order.courier_trip_cents, 0);
        assert!(
            outcome.order.pending_offer_card.is_none(),
            "an offer card is for a courier; holding one would leave the authorized              consumer with a card for a job that must never be offered",
        );
    }

    /// The other half: paying at the table is unchanged, and still opens no
    /// hold at all.
    #[tokio::test]
    async fn a_dine_in_cod_order_opens_no_payment_at_all() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let dispatch = Arc::new(FakeDispatch::default());
        let payments = Arc::new(FakePayments::default());
        let svc = service(dispatch.clone(), payments.clone(), v, b.clone());

        let outcome = svc
            .place(tenant_id, b.customer_id, b.id, 0, 0.0, 0.0, "diner@table", None, None,
                   PaymentMethod::Cod, Fulfilment::DineIn, OrderSource::App)
            .await
            .expect("paying at the table succeeds");

        assert!(outcome.checkout_url.is_none(), "nothing to pay online");
        assert_eq!(*payments.authorize_calls.lock().unwrap(), 0);
        assert!(dispatch.cod_offered.lock().unwrap().is_empty());
    }

    /// Online checkout must open an authorization hold and hand back a
    /// checkout URL — and, critically, must NOT offer the job to any courier
    /// yet. `dispatch.offer` returning who a job was *offered to* is not the
    /// same as a courier accepting it; here nobody has even been asked.
    #[tokio::test]
    async fn online_checkout_returns_a_checkout_url_and_does_not_offer_a_courier() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let dispatch = Arc::new(FakeDispatch::default());
        let payments = Arc::new(FakePayments::default());
        let svc = service(dispatch.clone(), payments.clone(), v, b.clone());

        let outcome = svc
            .place(tenant_id, b.customer_id, b.id, 4_000, 14.5995, 120.9842, "customer@demo.com", None, None,
                   PaymentMethod::Online, Fulfilment::Delivery, OrderSource::App)
            .await
            .expect("online checkout succeeds");

        assert!(outcome.checkout_url.is_some(), "the caller needs somewhere to send the customer");
        assert_eq!(*payments.authorize_calls.lock().unwrap(), 1);
        assert!(
            dispatch.cod_offered.lock().unwrap().is_empty(),
            "no courier may be offered the job before the authorization actually lands",
        );
        assert_eq!(outcome.order.payment_method, PaymentMethod::Online);
        assert_eq!(outcome.order.payment_status, PaymentStatus::Pending);
        assert_eq!(outcome.order.status, OrderStatus::Placed, "not yet AwaitingCourier — nothing was offered");
        assert_eq!(outcome.order.prepaid_amount_cents, outcome.order.grand_total_cents);
        assert!(outcome.order.payment_intent_id.is_some());
        assert!(
            outcome.order.pending_offer_card.is_some(),
            "the card must be held for the authorized-payment consumer to replay later",
        );
    }

    // ---- Basket ownership and the one-order-per-basket claim ----

    #[tokio::test]
    async fn someone_elses_basket_reads_as_not_found() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let baskets = Arc::new(FakeBaskets::of(b.clone()));
        let svc = service_with(Arc::new(FakeDispatch::default()), Arc::new(FakePayments::default()),
                               v, baskets.clone());

        let Err(err) = svc
            .place(tenant_id, Uuid::new_v4(), b.id, 0, 0.0, 0.0, "diner@table", None, None,
                   PaymentMethod::Cod, Fulfilment::DineIn, OrderSource::App)
            .await else { panic!("a stranger cannot check out this basket") };
        assert!(matches!(err, CheckoutError::BasketNotFound(_)), "got {err:?}");
        assert!(baskets.claimed.lock().unwrap().is_empty(), "nothing is claimed for a stranger");
    }

    #[tokio::test]
    async fn an_already_ordered_basket_cannot_be_ordered_again() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let mut b = a_basket(tenant_id, &v);
        b.status = BasketStatus::Confirmed;
        let dispatch = Arc::new(FakeDispatch::default());
        let svc = service(dispatch.clone(), Arc::new(FakePayments::default()), v, b.clone());

        let Err(err) = svc
            .place(tenant_id, b.customer_id, b.id, 0, 14.5995, 120.9842, "c@d", None, None,
                   PaymentMethod::Cod, Fulfilment::Delivery, OrderSource::App)
            .await else { panic!("a second order from one basket is refused") };
        assert!(matches!(err, CheckoutError::AlreadyPlaced), "got {err:?}");
        assert!(dispatch.cod_offered.lock().unwrap().is_empty(), "no second courier offer");
    }

    #[tokio::test]
    async fn losing_the_claim_race_places_nothing_and_releases_nothing() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let baskets = Arc::new(FakeBaskets { claim_ok: false, ..FakeBaskets::of(b.clone()) });
        let dispatch = Arc::new(FakeDispatch::default());
        let payments = Arc::new(FakePayments::default());
        let svc = service_with(dispatch.clone(), payments.clone(), v, baskets.clone());

        let Err(err) = svc
            .place(tenant_id, b.customer_id, b.id, 0, 0.0, 0.0, "c@d", None, None,
                   PaymentMethod::Online, Fulfilment::DineIn, OrderSource::App)
            .await else { panic!("the other checkout holds the basket") };
        assert!(matches!(err, CheckoutError::AlreadyPlaced), "got {err:?}");
        assert_eq!(*payments.authorize_calls.lock().unwrap(), 0, "no second hold");
        assert_eq!(*baskets.released.lock().unwrap(), 0,
                   "the winner's claim must never be handed back by the loser");
    }

    #[tokio::test]
    async fn an_edit_during_checkout_is_a_retryable_conflict_not_a_second_order() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let baskets = Arc::new(FakeBaskets {
            claim_ok: false, after_claim: BasketStatus::Draft, ..FakeBaskets::of(b.clone())
        });
        let dispatch = Arc::new(FakeDispatch::default());
        let svc = service_with(dispatch.clone(), Arc::new(FakePayments::default()), v, baskets.clone());

        let Err(err) = svc
            .place(tenant_id, b.customer_id, b.id, 0, 14.5995, 120.9842, "c@d", None, None,
                   PaymentMethod::Cod, Fulfilment::Delivery, OrderSource::App)
            .await else { panic!("the priced basket is stale") };
        assert!(matches!(err, CheckoutError::BasketChanged), "got {err:?}");
        assert!(dispatch.cod_offered.lock().unwrap().is_empty(), "nothing offered");
        assert_eq!(*baskets.released.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn an_ambiguous_dispatch_failure_keeps_the_basket_closed() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let baskets = Arc::new(FakeBaskets::of(b.clone()));
        let dispatch = Arc::new(FakeDispatch { fail: true, ..Default::default() });
        let svc = service_with(dispatch, Arc::new(FakePayments::default()), v, baskets.clone());

        let Err(err) = svc
            .place(tenant_id, b.customer_id, b.id, 0, 14.5995, 120.9842, "c@d", None, None,
                   PaymentMethod::Cod, Fulfilment::Delivery, OrderSource::App)
            .await else { panic!("dispatch failed") };
        assert!(matches!(err, CheckoutError::Other(_)), "got {err:?}");
        assert_eq!(*baskets.released.lock().unwrap(), 0,
                   "a courier may already hold the task: a retry must not place a second order");
    }

    #[tokio::test]
    async fn a_checkout_that_fails_before_anything_moved_gives_the_basket_back() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let baskets = Arc::new(FakeBaskets::of(b.clone()));
        let dispatch = Arc::new(FakeDispatch { respond_empty: true, ..Default::default() });
        let svc = service_with(dispatch, Arc::new(FakePayments::default()), v, baskets.clone());

        let Err(err) = svc
            .place(tenant_id, b.customer_id, b.id, 0, 14.5995, 120.9842, "c@d", None, None,
                   PaymentMethod::Cod, Fulfilment::Delivery, OrderSource::App)
            .await else { panic!("no courier") };
        assert!(matches!(err, CheckoutError::NoCourier), "got {err:?}");
        assert_eq!(baskets.claimed.lock().unwrap().as_slice(), &[b.version], "claimed at the priced version");
        assert_eq!(*baskets.released.lock().unwrap(), 1,
                   "the customer must be able to retry the same basket");
    }

    #[tokio::test]
    async fn a_successful_checkout_keeps_the_basket_closed() {
        let tenant_id = tenant();
        let v = a_vendor(tenant_id);
        let b = a_basket(tenant_id, &v);
        let baskets = Arc::new(FakeBaskets::of(b.clone()));
        let svc = service_with(Arc::new(FakeDispatch::default()), Arc::new(FakePayments::default()),
                               v, baskets.clone());

        svc.place(tenant_id, b.customer_id, b.id, 0, 0.0, 0.0, "diner@table", None, None,
                  PaymentMethod::Cod, Fulfilment::DineIn, OrderSource::App)
            .await
            .expect("placed");
        assert_eq!(baskets.claimed.lock().unwrap().as_slice(), &[b.version], "claimed at the priced version");
        assert_eq!(*baskets.released.lock().unwrap(), 0);
    }


    // ---- Web ordering rules ----

    /// About 111.2 km of latitude to the degree.
    fn north_of(v: &Vendor, km: f64) -> f64 {
        v.lat + km / 111.195
    }

    fn web_on(mut v: Vendor) -> Vendor {
        v.public_enabled = true;
        v.web_ordering_enabled = true;
        v.web_ordering_tenant_slug = Some("acme".into());
        v
    }

    struct Attempt {
        result:  Result<PlaceOutcome, CheckoutError>,
        baskets: Arc<FakeBaskets>,
        offers:  usize,
    }

    impl Attempt {
        /// Refused with the basket still a draft and no courier asked.
        fn refused(self) -> CheckoutError {
            assert!(self.baskets.claimed.lock().unwrap().is_empty(), "the basket was claimed");
            assert_eq!(self.offers, 0, "a courier was offered");
            match self.result {
                Err(e) => e,
                Ok(_) => panic!("expected a refusal"),
            }
        }
    }

    async fn attempt(
        vendor: Vendor, lat: f64, open: i64, source: OrderSource, fulfilment: Fulfilment,
    ) -> Attempt {
        let b = a_basket(tenant(), &vendor);
        let baskets = Arc::new(FakeBaskets::of(b.clone()));
        let dispatch = Arc::new(FakeDispatch::default());
        let lng = vendor.lng;
        let svc = CheckoutService::new(
            baskets.clone(),
            Arc::new(FakeVendors(vendor)),
            dispatch.clone(),
            Arc::new(FakePayments::default()),
            Arc::new(FakeOrders(open)),
            "AED".to_string(),
            "https://app.omnideliv.test/payment/return".to_string(),
        );
        let result = svc
            .place(tenant(), b.customer_id, b.id, 0, lat, lng, "c@d", None, None,
                   PaymentMethod::Cod, fulfilment, source)
            .await;
        let offers = dispatch.cod_offered.lock().unwrap().len();
        Attempt { result, baskets, offers }
    }

    #[tokio::test]
    async fn a_web_order_needs_the_store_switched_on_and_an_app_order_does_not() {
        let v = a_vendor(tenant());
        let lat = v.lat;
        let e = attempt(v.clone(), lat, 0, OrderSource::Web, Fulfilment::Delivery).await.refused();
        assert!(matches!(e, CheckoutError::OrderingOff), "got {e:?}");

        let app = attempt(v.clone(), lat, 0, OrderSource::App, Fulfilment::Delivery).await;
        assert_eq!(app.result.expect("app order").order.source, OrderSource::App);

        let web = attempt(web_on(v), lat, 0, OrderSource::Web, Fulfilment::Delivery).await;
        assert_eq!(web.result.expect("web order").order.source, OrderSource::Web);
    }

    #[tokio::test]
    async fn an_address_beyond_the_limit_is_refused_from_either_source() {
        let v = web_on(a_vendor(tenant()));
        for source in [OrderSource::App, OrderSource::Web] {
            let e = attempt(v.clone(), north_of(&v, 10.5), 0, source, Fulfilment::Delivery)
                .await
                .refused();
            assert!(matches!(e, CheckoutError::TooFar { .. }), "got {e:?}");
            assert_eq!(
                e.to_string(),
                "That address is too far from the store. It delivers within 10 km.",
            );
            attempt(v.clone(), north_of(&v, 9.5), 0, source, Fulfilment::Delivery)
                .await
                .result
                .expect("within the limit");
        }
    }

    /// A latitude past the pole gives no distance at all.
    #[tokio::test]
    async fn an_impossible_address_is_refused() {
        let v = web_on(a_vendor(tenant()));
        for lat in [f64::NAN, f64::INFINITY, 170.0] {
            let e = attempt(v.clone(), lat, 0, OrderSource::App, Fulfilment::Delivery)
                .await
                .refused();
            assert!(matches!(e, CheckoutError::TooFar { .. }), "{lat}: got {e:?}");
        }
    }

    #[tokio::test]
    async fn distance_does_not_apply_to_a_diner_or_an_unplaced_store_on_the_app() {
        let v = a_vendor(tenant());
        attempt(v.clone(), 0.0, 9, OrderSource::Web, Fulfilment::DineIn)
            .await
            .result
            .expect("a diner is at the table");

        let mut nowhere = web_on(v);
        (nowhere.lat, nowhere.lng) = (0.0, 0.0);
        attempt(nowhere.clone(), 45.0, 0, OrderSource::App, Fulfilment::Delivery)
            .await
            .result
            .expect("no position, no limit for the app");
        let e = attempt(nowhere, 45.0, 0, OrderSource::Web, Fulfilment::Delivery).await.refused();
        assert!(matches!(e, CheckoutError::TooFar { .. }), "got {e:?}");
    }

    #[tokio::test]
    async fn a_third_open_cash_order_is_refused_on_the_web_only() {
        let v = web_on(a_vendor(tenant()));
        let lat = v.lat;
        let e = attempt(v.clone(), lat, 2, OrderSource::Web, Fulfilment::Delivery).await.refused();
        assert!(matches!(e, CheckoutError::TooManyOpenOrders), "got {e:?}");
        assert_eq!(
            e.to_string(),
            "You already have 2 orders on the way. You can order again once one arrives.",
        );
        for (open, source) in [(1, OrderSource::Web), (2, OrderSource::App)] {
            attempt(v.clone(), lat, open, source, Fulfilment::Delivery)
                .await
                .result
                .expect("allowed");
        }
    }

    /// A retry after a lost answer finds the basket ordered, even when that
    /// order is the one that reached the limit.
    #[tokio::test]
    async fn an_ordered_basket_answers_already_placed_before_the_limit() {
        let v = web_on(a_vendor(tenant()));
        let mut b = a_basket(tenant(), &v);
        b.status = BasketStatus::Confirmed;
        let svc = CheckoutService::new(
            Arc::new(FakeBaskets::of(b.clone())),
            Arc::new(FakeVendors(v.clone())),
            Arc::new(FakeDispatch::default()),
            Arc::new(FakePayments::default()),
            Arc::new(FakeOrders(2)),
            "AED".to_string(),
            "https://app.omnideliv.test/payment/return".to_string(),
        );
        let result = svc
            .place(tenant(), b.customer_id, b.id, 0, v.lat, v.lng, "c@d", None, None,
                   PaymentMethod::Cod, Fulfilment::Delivery, OrderSource::Web)
            .await;
        assert!(matches!(result, Err(CheckoutError::AlreadyPlaced)));
    }
}
