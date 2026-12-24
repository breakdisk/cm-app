//! Stuck-order recovery.
//!
//! An order that took payment and never found a courier must not sit silently.
//! A sweep decides what each one needs; the decision is a pure function of the
//! order's state and two timestamps, so the policy is testable without a
//! database and without a clock.

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};

use crate::application::services::order_payments::OrderPayments;
use crate::application::services::order_refunds::{request_refund, settle_payment, RefundPolicy};
use crate::application::services::{authorization_followup, offer_withdrawal, CourierDispatch};
use crate::infrastructure::messaging::{
    NoopOrderEvents, NoopVendorLegEvents, OrderEvents, VendorLegEvents,
};
use crate::domain::entities::{
    telemetry::event_type, Order, OrderStatus, PaymentMethod, PaymentStatus, TelemetryEvent,
};
use crate::domain::repositories::{OrderRepository, TelemetryRepository};

/// How long to keep re-offering before handing it to a human.
const RETRY_WINDOW_MINUTES: i64 = 5;
/// Below this, the offer may simply not have been seen yet.
const GRACE_MINUTES: i64 = 2;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Recovery {
    /// Not stuck.
    None,
    /// Stuck but still fresh — give the offer time to land.
    Wait,
    /// Re-offer to a wider radius.
    Retry,
    /// Out of time. Alert ops and tell the customer.
    Escalate,
}

/// What a given order needs, as of `now`.
///
/// `now` is a parameter rather than an internal `Utc::now()` so the boundaries
/// can be tested exactly. A function that reads the clock itself can only be
/// tested by constructing timestamps relative to the real clock, which cannot
/// pin the boundary and goes flaky near it.
pub fn decide(status: OrderStatus, placed_at: DateTime<Utc>, now: DateTime<Utc>) -> Recovery {
    if status != OrderStatus::AwaitingCourier && status != OrderStatus::Placed {
        return Recovery::None;
    }

    let age = now - placed_at;
    if age < Duration::minutes(GRACE_MINUTES) {
        Recovery::Wait
    } else if age < Duration::minutes(RETRY_WINDOW_MINUTES) {
        Recovery::Retry
    } else {
        Recovery::Escalate
    }
}

/// The periodic sweep.
///
/// Deliberately separate from the consumer: a stuck order is defined by an
/// event that never arrived, so nothing event-driven can notice it. Only a
/// timer can.
pub struct RecoveryService {
    orders:    Arc<dyn OrderRepository>,
    telemetry: Arc<dyn TelemetryRepository>,
    dispatch:  Arc<dyn CourierDispatch>,
    payments:  Arc<dyn OrderPayments>,
    /// How long an `Online` order may sit `Authorized` with no courier before
    /// its hold is voided and the order cancelled. NI's own docs describe
    /// voids as same-day only, so this must stay well inside a day — tens of
    /// minutes, not hours — but it is a policy knob, not a magic literal:
    /// see `Config::online_no_courier_timeout_mins`.
    online_no_courier_timeout_mins: i64,
    /// Tells the customer an order was cancelled. Defaults to a no-op so a
    /// caller that has no broker (and every test) need not supply one.
    events:    Arc<dyn OrderEvents>,
    /// Tells stores of a paid order the payment consumer did not finish.
    vendor_events: Arc<dyn VendorLegEvents>,
    refund_policy: RefundPolicy,
}

/// A retry reaches further than the first offer. Widening is the only lever
/// available before giving up: the pay is already fixed on the order, so the
/// alternative to a bigger circle is a human.
const RETRY_RADIUS_KM: f64 = 12.0;

/// Ops may widen a re-offer, but not without limit: 30 km is already past any
/// sensible last-mile catchment, and a typo'd 3000 would fan the job out to
/// every courier on the platform.
pub const REOFFER_MIN_RADIUS_KM: f64 = 1.0;
pub const REOFFER_MAX_RADIUS_KM: f64 = 30.0;

/// The radius an ops re-offer actually uses: the caller's value clamped to
/// 1-30 km, `RETRY_RADIUS_KM` when absent or not a number.
pub fn clamp_reoffer_radius(requested: Option<f64>) -> f64 {
    match requested {
        Some(r) if r.is_finite() => r.clamp(REOFFER_MIN_RADIUS_KM, REOFFER_MAX_RADIUS_KM),
        _ => RETRY_RADIUS_KM,
    }
}

/// Offer a stuck order to couriers again. The one place a re-offer is built, so
/// the sweep's Retry arm and the ops re-offer endpoint cannot drift apart.
///
/// Re-offering is safe to repeat. field-ops keys the credit on `external_ref`
/// -- the order -- not the assignment, so a courier cannot be paid twice for the
/// same job however many times it is offered. Offers to couriers who already
/// hold one are refused by the single-live-claim index.
pub async fn offer_to_couriers(
    dispatch:  &dyn CourierDispatch,
    order:     &Order,
    lat:       f64,
    lng:       f64,
    radius_km: f64,
) -> anyhow::Result<Vec<uuid::Uuid>> {
    // Every store refused, or everything is already collected: no job to offer.
    if order.outstanding_pickups().is_empty() {
        return Ok(Vec::new());
    }
    dispatch
        .offer(order.tenant_id, order.id, lat, lng, radius_km,
               order.courier_trip_cents, order.tip_cents,
               // What is still owed at the door, not the order's value.
               order.cod_amount_cents(),
               // A retried order is one nobody took, so it needs a card more
               // than a fresh one does -- but this service holds no vendor
               // names. Give what the order itself knows: how many pickups and
               // how many are already collected. Omitting the names is honest;
               // omitting the card entirely would make the retry the blindest
               // offer on the platform.
               Some(serde_json::json!({
                   "v": 1,
                   "stops": order.outstanding_pickups().len() + 1,
                   "pickups": order.outstanding_pickups().len(),
                   "vendors": [],
                   "verticals": [],
                   "temperature": [],
                   "retry": true,
               })),
               // Only what is left: legs already collected are not asked for again.
               order.outstanding_pickups())
        .await
}

/// An order can end while its offer is being made; those offers are taken back.
async fn withdraw_if_ended(
    orders:    &dyn OrderRepository,
    dispatch:  &dyn CourierDispatch,
    tenant_id: uuid::Uuid,
    order_id:  uuid::Uuid,
) {
    match orders.find_by_id(tenant_id, order_id).await {
        Ok(Some(o)) if o.is_closed() => {
            offer_withdrawal::withdraw_or_queue(orders, dispatch, tenant_id, order_id).await;
        }
        Ok(_) => {}
        Err(err) => tracing::error!(err = %err, %order_id, "could not re-check a re-offered order"),
    }
}

/// Why an ops re-offer was refused.
#[derive(Debug)]
pub enum ReofferError {
    /// Unknown id, or another tenant's order -- indistinguishable on purpose.
    NotFound,
    /// The order is not waiting for a courier (claimed, delivered, cancelled,
    /// or an online order whose payment has not been authorized).
    NotAwaitingCourier,
    /// Orders placed before migration 0013 have no destination to offer to.
    NoDeliveryPoint,
    /// Dispatch (field-ops) or the database failed.
    Upstream(anyhow::Error),
}

#[derive(Debug, PartialEq)]
pub struct ReofferOutcome {
    pub offered_to: usize,
    pub radius_km:  f64,
}

/// Ops re-offer: offer the order again at `radius_km` and record it on the
/// timeline. `escalated_at` is deliberately left set: `decide()` keys on
/// `placed_at`, so clearing it would make the very next sweep tick re-alert
/// before any courier could reasonably accept. The order stays in the ops queue
/// until it leaves `placed`/`awaiting_courier` (claimed or cancelled).
pub async fn reoffer_order(
    orders:    &dyn OrderRepository,
    telemetry: &dyn TelemetryRepository,
    dispatch:  &dyn CourierDispatch,
    tenant_id: uuid::Uuid,
    order_id:  uuid::Uuid,
    actor_id:  Option<uuid::Uuid>,
    radius_km: Option<f64>,
) -> Result<ReofferOutcome, ReofferError> {
    let radius_km = clamp_reoffer_radius(radius_km);

    // Tenant-scoped read: another tenant's id is a 404, not a 403.
    let order = orders.find_by_id(tenant_id, order_id).await
        .map_err(ReofferError::Upstream)?
        .ok_or(ReofferError::NotFound)?;

    let awaiting = matches!(order.status, OrderStatus::AwaitingCourier | OrderStatus::Placed);
    // An unpaid online order has had no courier offered on purpose.
    let payable = order.payment_method != PaymentMethod::Online
        || order.payment_status == PaymentStatus::Authorized;
    if !awaiting || !payable || order.outstanding_pickups().is_empty() {
        return Err(ReofferError::NotAwaitingCourier);
    }

    let (Some(lat), Some(lng)) = (order.delivery_lat, order.delivery_lng) else {
        return Err(ReofferError::NoDeliveryPoint);
    };

    let ids = offer_to_couriers(dispatch, &order, lat, lng, radius_km).await
        .map_err(ReofferError::Upstream)?;
    if !ids.is_empty() {
        withdraw_if_ended(orders, dispatch, tenant_id, order_id).await;
    }

    let e = TelemetryEvent::new(
        tenant_id, order_id, event_type::COURIER_REOFFERED, None, actor_id,
        serde_json::json!({
            "offered_to": ids.len(),
            "radius_km":  radius_km,
            "minutes_waiting": (Utc::now() - order.placed_at).num_minutes(),
            "by": "ops",
        }),
    );
    if let Err(err) = telemetry.append(&e).await {
        tracing::error!(err = %err, order_id = %order_id, "ops re-offer telemetry failed");
    }

    Ok(ReofferOutcome { offered_to: ids.len(), radius_km })
}

impl RecoveryService {
    pub fn new(
        orders: Arc<dyn OrderRepository>,
        telemetry: Arc<dyn TelemetryRepository>,
        dispatch: Arc<dyn CourierDispatch>,
        payments: Arc<dyn OrderPayments>,
        online_no_courier_timeout_mins: i64,
    ) -> Self {
        Self {
            orders, telemetry, dispatch, payments, online_no_courier_timeout_mins,
            events: Arc::new(NoopOrderEvents),
            vendor_events: Arc::new(NoopVendorLegEvents),
            refund_policy: RefundPolicy::default(),
        }
    }

    /// Where `order.cancelled` goes when the no-courier timeout cancels an order.
    #[must_use]
    pub fn with_events(mut self, events: Arc<dyn OrderEvents>) -> Self {
        self.events = events;
        self
    }

    #[must_use]
    pub fn with_vendor_events(mut self, events: Arc<dyn VendorLegEvents>) -> Self {
        self.vendor_events = events;
        self
    }

    #[must_use]
    pub fn with_refund_policy(mut self, policy: RefundPolicy) -> Self {
        self.refund_policy = policy;
        self
    }

    /// Retries every release or refund that is owed and not yet confirmed:
    /// failed or cancelled orders whose payment is still `Authorized` (the void
    /// never landed), `Captured` (the request never succeeded) or `RefundPending` (payments accepted it but we never saw
    /// `payment.intent.refunded`).
    ///
    /// Safe to repeat without limit. Payments treats a repeated refund request as
    /// a success and re-publishes its event, which is exactly what recovers a
    /// lost one; `order.refunded` itself is only ever published by the consumer,
    /// once. One bad order never stops the rest.
    async fn retry_refunds(&self) {
        let owed = match self.orders.find_refund_outstanding().await {
            Ok(o) => o,
            Err(e) => {
                tracing::error!(err = %e, "could not list orders owed a refund");
                return;
            }
        };

        for mut order in owed {
            let order_id = order.id;
            let was = order.payment_status;
            let reason = match order.failure_reason.as_deref() {
                Some(r) => format!("failed_delivery: {r}"),
                None => "order_cancelled".to_string(),
            };

            // A hold still open on an ended order is voided, not refunded.
            let released = if was == PaymentStatus::Authorized {
                settle_payment(
                    &mut order, &*self.payments, &*self.telemetry, self.refund_policy, &reason,
                ).await
            } else {
                request_refund(
                    &mut order, &*self.payments, &*self.telemetry, self.refund_policy, &reason,
                ).await
            };
            if let Err(e) = released {
                tracing::error!(%order_id, err = %e, "refund retry failed — will retry next sweep tick");
                continue;
            }

            if order.payment_status != was {
                if let Err(e) = self.orders.save(&order).await {
                    tracing::error!(%order_id, err = %e,
                        "refund requested but the order could not be saved — will retry next sweep tick");
                    continue;
                }
                tracing::warn!(%order_id, "refund request retried successfully");
            }
        }
    }

    /// One pass. Returns how many orders were escalated, so the caller can log
    /// a number that means something rather than "sweep ran".
    pub async fn sweep(&self) -> anyhow::Result<usize> {
        // First, so an order every restaurant refused is cancelled rather than
        // re-offered or escalated below as if it were only short of a courier.
        let refused = crate::application::services::refused_delivery::Deps {
            orders: &*self.orders, payments: &*self.payments, events: &*self.events,
            telemetry: &*self.telemetry, dispatch: Some(&*self.dispatch),
        };
        if let Err(e) = crate::application::services::refused_delivery::sweep(&refused).await {
            tracing::error!(err = %e, "refused-delivery sweep failed — the next tick retries");
        }

        let now = Utc::now();
        // Before the list below is read, so it sees what this records.
        self.complete_authorizations(now).await;
        let stuck = self.orders.find_awaiting_courier().await?;
        let mut escalated = 0;

        for order in stuck {
            // `Online` orders follow an entirely different clock and a
            // different terminal action (void the hold, don't just log) than
            // the COD retry/escalate ladder below — see `handle_online`.
            if order.payment_method == PaymentMethod::Online {
                self.handle_online(order, now).await;
                continue;
            }

            match decide(order.status, order.placed_at, now) {
                Recovery::None | Recovery::Wait => {}

                Recovery::Retry => {
                    // The list carries no legs, and the offer needs them: what is
                    // still to collect, and the cash due after a refusal.
                    let order = match self.orders.find_by_id(order.tenant_id, order.id).await {
                        Ok(Some(o)) => o,
                        Ok(None) => continue,
                        Err(err) => {
                            tracing::error!(err = %err, order_id = %order.id,
                                "could not load a stuck order");
                            continue;
                        }
                    };
                    // It may have moved since the list was read.
                    if decide(order.status, order.placed_at, now) != Recovery::Retry {
                        continue;
                    }
                    // Orders placed before migration 0013 have no destination.
                    // Re-offering to a guessed point would send a courier to the
                    // wrong address, which is worse than waiting for the
                    // escalation a human can resolve from the basket.
                    let (Some(lat), Some(lng)) = (order.delivery_lat, order.delivery_lng) else {
                        tracing::warn!(order_id = %order.id,
                            "stuck order has no delivery point; leaving it to escalate");
                        continue;
                    };

                    // Re-offering is safe to repeat. field-ops keys the credit
                    // on `external_ref` — the order — not the assignment, so a
                    // courier cannot be paid twice for the same job however many
                    // times it is offered. Offers to couriers who already hold
                    // one are refused by the single-live-claim index.
                    match offer_to_couriers(self.dispatch.as_ref(), &order, lat, lng, RETRY_RADIUS_KM)
                        .await
                    {
                        Ok(ids) if ids.is_empty() => {
                            tracing::warn!(order_id = %order.id, radius_km = RETRY_RADIUS_KM,
                                "re-offer reached no couriers");
                        }
                        Ok(ids) => {
                            withdraw_if_ended(&*self.orders, &*self.dispatch, order.tenant_id, order.id).await;
                            tracing::info!(order_id = %order.id, offered = ids.len(),
                                radius_km = RETRY_RADIUS_KM, "re-offered a stuck order");

                            let e = TelemetryEvent::new(
                                order.tenant_id, order.id, event_type::COURIER_REOFFERED,
                                None, None,
                                serde_json::json!({
                                    "offered_to": ids.len(),
                                    "radius_km":  RETRY_RADIUS_KM,
                                    "minutes_waiting": (now - order.placed_at).num_minutes(),
                                }),
                            );
                            if let Err(err) = self.telemetry.append(&e).await {
                                tracing::error!(err = %err, order_id = %order.id,
                                    "re-offer telemetry failed");
                            }
                        }
                        Err(err) => {
                            // Logged, not fatal: one unreachable dispatch must
                            // not stop the sweep looking at every later order,
                            // and the next pass will try again.
                            tracing::error!(err = %err, order_id = %order.id, "re-offer failed");
                        }
                    }
                }

                Recovery::Escalate => {
                    // Act once. Without this guard the arm re-fired every 60 s
                    // forever: a log line and a telemetry row per tick per
                    // order, and no way for ops to act on it.
                    if order.escalated_at.is_some() {
                        continue;
                    }
                    match self.orders.mark_escalated(order.tenant_id, order.id).await {
                        Ok(true) => {}
                        // Another pod or an earlier tick already raised it.
                        Ok(false) => continue,
                        // Alerting twice is the safe direction; going silent is
                        // not. Raise it this tick and let the next tick retry
                        // the stamp. The sweep itself must not abort.
                        Err(err) => tracing::error!(err = %err, order_id = %order.id,
                            "failed to stamp escalated_at; alerting anyway"),
                    }

                    escalated += 1;
                    // No "paid" here: this arm only sees non-Online orders,
                    // which are cash-on-delivery or pre-payment, so nothing
                    // may have been taken. `payment_method` says which.
                    tracing::error!(
                        order_id = %order.id,
                        payment_method = order.payment_method.as_str(),
                        payment_status = order.payment_status.as_str(),
                        grand_total_cents = order.grand_total_cents,
                        "order has no courier past the retry window — needs a human",
                    );

                    // The customer's timeline is the record that someone knew.
                    // Appended best-effort: failing the sweep on a telemetry
                    // error would stop every later order being looked at.
                    let e = TelemetryEvent::new(
                        order.tenant_id,
                        order.id,
                        event_type::ORDER_ESCALATED,
                        None,
                        None,
                        serde_json::json!({
                            "reason": "no courier accepted within the retry window",
                            "minutes_waiting": (now - order.placed_at).num_minutes(),
                        }),
                    );
                    if let Err(err) = self.telemetry.append(&e).await {
                        tracing::error!(err = %err, order_id = %order.id, "escalation telemetry failed");
                    }
                }
            }
        }

        self.retry_refunds().await;
        offer_withdrawal::retry_pending(&*self.orders, &*self.dispatch).await;

        Ok(escalated)
    }

    /// Finishes what the payment consumer could not: a paid, `placed` order
    /// whose stores were not told or whose courier offer failed. A hold younger
    /// than the grace window may still be in the consumer's hands, and one past
    /// the no-courier timeout is about to be released.
    async fn complete_authorizations(&self, now: DateTime<Utc>) {
        let owed = match self.orders.find_authorization_owed().await {
            Ok(o) => o,
            Err(e) => {
                tracing::error!(err = %e, "could not list authorized orders still to be offered");
                return;
            }
        };
        let deps = authorization_followup::Deps {
            orders: &*self.orders, telemetry: &*self.telemetry, dispatch: &*self.dispatch,
            vendor_events: &self.vendor_events,
        };
        for (tenant_id, order_id) in owed {
            let order = match self.orders.find_by_id(tenant_id, order_id).await {
                Ok(Some(o)) => o,
                Ok(None) => continue,
                Err(e) => {
                    tracing::error!(%order_id, err = %e, "could not load an authorized order");
                    continue;
                }
            };
            let age = now - order.payment_authorized_at.unwrap_or(order.placed_at);
            if age < Duration::minutes(GRACE_MINUTES)
                || age >= Duration::minutes(self.online_no_courier_timeout_mins)
            {
                continue;
            }
            if let Err(e) = authorization_followup::complete(&deps, &order).await {
                tracing::error!(%order_id, err = %e,
                    "could not offer a paid order — will retry next sweep tick");
            }
        }
    }

    /// The no-courier timeout for a prepaid order: if nobody has accepted the
    /// job within `online_no_courier_timeout_mins` of the authorization
    /// landing, release the hold and cancel the order rather than continuing
    /// to wait indefinitely — the customer must never be charged for a
    /// delivery nobody made.
    ///
    /// Deliberately its own ladder, not a fold into `decide`'s COD-oriented
    /// Retry/Escalate states: `placed_at` predates authorization by however
    /// long the customer spent on the hosted checkout page (up to the
    /// intent's own TTL), so `payment_authorized_at` — not `placed_at` — is
    /// the clock this counts from.
    async fn handle_online(&self, order: Order, now: DateTime<Utc>) {
        match order.payment_status {
            // Still on the hosted checkout page, or the `payment.intent.authorized`
            // webhook hasn't landed yet — no courier has been offered, so there
            // is nothing here for a courier-retry ladder to act on.
            // `services/payments`' own sweep resolves an abandoned checkout
            // session (30-minute intent TTL) by publishing `payment.intent.failed`,
            // which `infrastructure::messaging::payment_consumer` turns into a
            // cancellation.
            PaymentStatus::Pending => {}
            // Already resolved by an earlier sweep tick or by a courier
            // accepting in the meantime — nothing to do.
            PaymentStatus::Captured
            | PaymentStatus::Voided
            | PaymentStatus::Failed
            | PaymentStatus::RefundPending
            | PaymentStatus::Refunded => {}
            PaymentStatus::Authorized => {
                let authorized_at = order.payment_authorized_at.unwrap_or(order.placed_at);
                let age = now - authorized_at;
                if age >= Duration::minutes(self.online_no_courier_timeout_mins) {
                    self.void_and_cancel(order).await;
                // Still `placed` this long after the hold: the first offer
                // reached nobody.
                } else if order.status == OrderStatus::Placed
                    && age >= Duration::minutes(GRACE_MINUTES)
                {
                    self.reoffer_paid(order.tenant_id, order.id, now).await;
                }
            }
        }
    }

    /// Offers a paid card order again, on the cash ladder's rhythm: every tick
    /// after the grace, until an offer reaches someone or the window closes.
    async fn reoffer_paid(&self, tenant_id: uuid::Uuid, order_id: uuid::Uuid, now: DateTime<Utc>) {
        // Rechecks the stored row, and keeps a second sweep out.
        match self.orders
            .claim_reoffer(tenant_id, order_id, GRACE_MINUTES, self.online_no_courier_timeout_mins)
            .await
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => {
                tracing::error!(err = %err, %order_id, "could not take a re-offer");
                return;
            }
        }
        // With its legs: they are the pickups the offer names.
        let order = match self.orders.find_by_id(tenant_id, order_id).await {
            Ok(Some(o)) => o,
            Ok(None) => return,
            Err(err) => {
                tracing::error!(err = %err, %order_id, "could not load an order to re-offer");
                return;
            }
        };
        let (Some(lat), Some(lng)) = (order.delivery_lat, order.delivery_lng) else { return };

        let ids = match offer_to_couriers(&*self.dispatch, &order, lat, lng, RETRY_RADIUS_KM).await {
            Ok(ids) if ids.is_empty() => {
                tracing::warn!(%order_id, "re-offer of a paid order reached no couriers");
                return;
            }
            Ok(ids) => ids,
            Err(err) => {
                tracing::error!(err = %err, %order_id, "re-offer of a paid order failed");
                return;
            }
        };
        match self.orders.record_offer(tenant_id, order_id, ids.first().copied()).await {
            Ok(false) => {}
            Ok(true) => {
                offer_withdrawal::withdraw_or_queue(
                    &*self.orders, &*self.dispatch, tenant_id, order_id,
                ).await;
            }
            Err(err) => tracing::error!(err = %err, %order_id, "could not record the re-offer"),
        }
        let e = TelemetryEvent::new(
            tenant_id, order_id, event_type::COURIER_REOFFERED, None, None,
            serde_json::json!({
                "offered_to": ids.len(),
                "radius_km":  RETRY_RADIUS_KM,
                "minutes_waiting": (now - order.placed_at).num_minutes(),
            }),
        );
        if let Err(err) = self.telemetry.append(&e).await {
            tracing::error!(err = %err, %order_id, "re-offer telemetry failed");
        }
    }

    /// Releases the authorization hold and cancels the order. Logged loudly
    /// and left retryable on failure — a failed void leaves funds still
    /// ring-fenced on the customer's card, which is the money-safety-critical
    /// direction (see `payments::PaymentIntentService::void_intent`'s own doc
    /// comment, which this mirrors): the next sweep tick tries again, because
    /// `payment_status` is only advanced past `Authorized` on success.
    async fn void_and_cancel(&self, mut order: Order) {
        let order_id = order.id;
        let Some(intent_id) = order.payment_intent_id else {
            tracing::error!(order_id = %order_id,
                "order authorized with no payment_intent_id — cannot void");
            return;
        };

        if let Err(e) = self.payments.void(intent_id).await {
            tracing::error!(order_id = %order_id, intent_id = %intent_id, err = %e,
                "void_intent failed — funds may still be ring-fenced on the customer's card; \
                 will retry next sweep tick");
            return;
        }

        offer_withdrawal::withdraw_or_queue(
            &*self.orders, &*self.dispatch, order.tenant_id, order_id,
        ).await;

        if let Err(e) = order.payment_voided() {
            tracing::error!(err = %e, order_id = %order_id,
                "gateway void succeeded but the order's payment_status transition was refused");
        }
        // Infallible from every non-Delivered status, and this order cannot
        // be Delivered — a captured, not merely authorized, order is required
        // to ever reach Collecting in the first place.
        let _ = order.cancel();

        if let Err(e) = self.orders.save(&order).await {
            tracing::error!(order_id = %order_id, err = %e,
                "voided and cancelled in memory but failed to persist — will retry next sweep tick");
            return;
        }

        tracing::warn!(order_id = %order_id, intent_id = %intent_id,
            "no courier accepted an authorized order within the timeout — voided and cancelled");

        // The order is cancelled and saved: the customer is told, best effort.
        if let Err(e) = self.events
            .order_cancelled(&order, "no courier accepted within the timeout")
            .await
        {
            tracing::error!(err = %e, order_id = %order_id, "order.cancelled publish failed");
        }

        let e = TelemetryEvent::new(
            order.tenant_id, order_id, event_type::PAYMENT_VOIDED, None, None,
            serde_json::json!({
                "intent_id": intent_id,
                "minutes_waiting": (Utc::now() - order.payment_authorized_at.unwrap_or(order.placed_at)).num_minutes(),
            }),
        );
        if let Err(err) = self.telemetry.append(&e).await {
            tracing::error!(err = %err, order_id = %order_id, "void telemetry failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(mins_ago: i64) -> (DateTime<Utc>, DateTime<Utc>) {
        let now = Utc::now();
        (now - Duration::minutes(mins_ago), now)
    }

    #[test]
    fn a_fresh_order_is_left_alone() {
        let (placed, now) = at(1);
        assert_eq!(decide(OrderStatus::AwaitingCourier, placed, now), Recovery::Wait);
    }

    #[test]
    fn an_order_without_a_courier_is_retried_within_the_window() {
        let (placed, now) = at(3);
        assert_eq!(decide(OrderStatus::AwaitingCourier, placed, now), Recovery::Retry);
    }

    /// Past the window, stop retrying and put it in front of a human. Money is
    /// already committed; silent retry forever is the failure mode that turns
    /// into a support call the customer makes first.
    #[test]
    fn past_the_window_it_escalates() {
        let (placed, now) = at(6);
        assert_eq!(decide(OrderStatus::AwaitingCourier, placed, now), Recovery::Escalate);
    }

    #[test]
    fn an_order_that_found_a_courier_needs_nothing() {
        let (placed, now) = at(30);
        assert_eq!(decide(OrderStatus::Collecting, placed, now), Recovery::None);
        assert_eq!(decide(OrderStatus::Delivered, placed, now), Recovery::None);
        assert_eq!(decide(OrderStatus::Cancelled, placed, now), Recovery::None);
    }

    /// An order still in `Placed` is as stuck as one in `AwaitingCourier` — the
    /// offer may have failed before the status ever advanced, and that order
    /// has taken payment too.
    #[test]
    fn a_placed_order_is_also_swept() {
        let (placed, now) = at(6);
        assert_eq!(decide(OrderStatus::Placed, placed, now), Recovery::Escalate);
    }

    /// The boundaries exactly. Testable only because `now` is a parameter: with
    /// an internal clock these would be racy and would be written as ranges,
    /// which is how an off-by-one in a retry window survives.
    #[test]
    fn the_boundaries_are_exact() {
        let now = Utc::now();
        let s = OrderStatus::AwaitingCourier;

        assert_eq!(decide(s, now - Duration::seconds(119), now), Recovery::Wait);
        assert_eq!(decide(s, now - Duration::minutes(2), now), Recovery::Retry,
                   "the grace window is exclusive at its upper edge");
        assert_eq!(decide(s, now - Duration::seconds(299), now), Recovery::Retry);
        assert_eq!(decide(s, now - Duration::minutes(5), now), Recovery::Escalate,
                   "the retry window is exclusive at its upper edge");
    }

    /// Clock skew between services can put `placed_at` slightly in the future.
    /// That must read as fresh, not wrap into an escalation.
    #[test]
    fn an_order_from_the_future_is_treated_as_fresh() {
        let now = Utc::now();
        let placed = now + Duration::seconds(30);
        assert_eq!(decide(OrderStatus::AwaitingCourier, placed, now), Recovery::Wait);
    }
}

#[cfg(test)]
mod sweep_tests {
    use super::*;
    use uuid::Uuid;
    use crate::application::services::order_payments::AuthorizedIntent;
    use crate::application::services::FIRST_OFFER_RADIUS_KM;
    use crate::domain::entities::{Order, TelemetryEvent};
    use std::sync::Mutex;

    /// The timeout used across this module's online-order tests — a stand-in
    /// for `Config::online_no_courier_timeout_mins`, kept small so the tests
    /// stay fast without a mockable clock.
    const TEST_TIMEOUT_MINS: i64 = 30;

    #[derive(Default)]
    struct Orders(Mutex<Vec<Order>>, bool, Mutex<Vec<(Uuid, Uuid)>>, Mutex<Option<OrderStatus>>,
                  /// Re-offers claimed, to show what the sweep asks for.
                  Mutex<Vec<Uuid>>);
    impl Orders {
        fn seeded(orders: Vec<Order>) -> Self { Self(Mutex::new(orders), false, Mutex::default(), Mutex::default(), Mutex::default()) }
        /// A double whose `mark_escalated` always errors.
        fn with_failing_stamp(orders: Vec<Order>) -> Self { Self(Mutex::new(orders), true, Mutex::default(), Mutex::default(), Mutex::default()) }
        fn set_status(&self, id: Uuid, status: OrderStatus) {
            self.0.lock().unwrap().iter_mut().filter(|o| o.id == id).for_each(|o| o.status = status);
        }
        fn get(&self, id: Uuid) -> Order {
            self.0.lock().unwrap().iter().find(|o| o.id == id).cloned().unwrap()
        }
    }
    #[async_trait::async_trait]
    impl OrderRepository for Orders {
        async fn save(&self, o: &Order) -> anyhow::Result<()> {
            let mut list = self.0.lock().unwrap();
            if let Some(existing) = list.iter_mut().find(|e| e.id == o.id) {
                *existing = o.clone();
            } else {
                list.push(o.clone());
            }
            Ok(())
        }
        async fn find_by_id(&self, tenant: Uuid, id: Uuid) -> anyhow::Result<Option<Order>> {
            let mut found = self.0.lock().unwrap().iter().find(|o| o.id == id && o.tenant_id == tenant).cloned();
            // A status that moved after the sweep's list was read.
            if let (Some(o), Some(moved)) = (found.as_mut(), *self.3.lock().unwrap()) {
                o.status = moved;
            }
            Ok(found)
        }
        async fn claim_reoffer(&self, _t: Uuid, id: Uuid, _g: i64, _w: i64) -> anyhow::Result<bool> {
            self.4.lock().unwrap().push(id);
            Ok(true)
        }
        async fn record_offer(&self, _t: Uuid, id: Uuid, task: Option<Uuid>) -> anyhow::Result<bool> {
            let mut list = self.0.lock().unwrap();
            let Some(o) = list.iter_mut().find(|o| o.id == id) else { return Ok(false) };
            if o.status == OrderStatus::Placed && task.is_some() {
                o.status = OrderStatus::AwaitingCourier;
            }
            Ok(matches!(o.status, OrderStatus::Cancelled | OrderStatus::Failed))
        }
        async fn find_awaiting_courier(&self) -> anyhow::Result<Vec<Order>> {
            // Like the real query: no legs.
            Ok(self.0.lock().unwrap().iter().cloned().map(|mut o| { o.legs.clear(); o }).collect())
        }
        async fn set_offer_withdrawal_pending(&self, tenant: Uuid, id: Uuid, pending: bool) -> anyhow::Result<()> {
            let mut list = self.2.lock().unwrap();
            list.retain(|x| x.1 != id);
            if pending { list.push((tenant, id)) }
            Ok(())
        }
        async fn find_offer_withdrawals_pending(&self) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
            Ok(self.2.lock().unwrap().clone())
        }
        async fn find_refund_outstanding(&self) -> anyhow::Result<Vec<Order>> {
            Ok(self.0.lock().unwrap().iter()
                .filter(|o| matches!(o.status, OrderStatus::Failed | OrderStatus::Cancelled)
                    && matches!(o.payment_status, PaymentStatus::Authorized
                        | PaymentStatus::Captured | PaymentStatus::RefundPending))
                .cloned()
                .collect())
        }
        async fn list_summaries_for_customer(&self, _: Uuid, _: Uuid, _: i64)
            -> anyhow::Result<Vec<crate::domain::repositories::OrderSummary>> { Ok(vec![]) }
        async fn mark_escalated(&self, tenant: Uuid, id: Uuid) -> anyhow::Result<bool> {
            if self.1 { anyhow::bail!("db down") }
            let mut list = self.0.lock().unwrap();
            match list.iter_mut().find(|o| o.id == id && o.tenant_id == tenant) {
                Some(o) if o.escalated_at.is_none() => { o.escalated_at = Some(Utc::now()); Ok(true) }
                _ => Ok(false),
            }
        }
        async fn list_escalated(&self, _: Uuid)
            -> anyhow::Result<Vec<crate::domain::repositories::EscalatedOrder>> { Ok(vec![]) }
    }

    #[derive(Default)]
    struct Telemetry(Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl TelemetryRepository for Telemetry {
        async fn append(&self, e: &TelemetryEvent) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(e.event_type.clone());
            Ok(())
        }
        async fn timeline(&self, _: Uuid, _: Uuid) -> anyhow::Result<Vec<TelemetryEvent>> { Ok(vec![]) }
    }

    #[derive(Default)]
    struct Dispatch {
        calls: Mutex<Vec<(Uuid, f64, f64, f64)>>,
        cod:   Mutex<Vec<i64>>,
        fail:  bool,
        /// The order moves to this while the offer is being made.
        during_offer: Mutex<Option<(Arc<Orders>, OrderStatus)>>,
        withdrawn: Mutex<Vec<Uuid>>,
        withdraw_fails: std::sync::atomic::AtomicBool,
        /// The pickups each re-offer named.
        refs: std::sync::Mutex<Vec<Vec<Uuid>>>,
        /// What each re-offer told the courier about the job.
        cards: std::sync::Mutex<Vec<Option<serde_json::Value>>>,
    }
    #[async_trait::async_trait]
    impl CourierDispatch for Dispatch {
        #[allow(clippy::too_many_arguments)]
        async fn offer(&self, _t: Uuid, order_id: Uuid, lat: f64, lng: f64, radius_km: f64,
                       _trip: i64, _tip: i64, cod: i64,
                       card: Option<serde_json::Value>, refs: Vec<Uuid>) -> anyhow::Result<Vec<Uuid>> {
            self.refs.lock().unwrap().push(refs);
            self.calls.lock().unwrap().push((order_id, lat, lng, radius_km));
            self.cod.lock().unwrap().push(cod);
            self.cards.lock().unwrap().push(card);
            if let Some((orders, status)) = self.during_offer.lock().unwrap().as_ref() {
                orders.set_status(order_id, *status);
            }
            if self.fail { anyhow::bail!("field-ops unreachable") }
            Ok(vec![Uuid::new_v4()])
        }
        async fn withdraw(&self, _t: Uuid, order_id: Uuid) -> anyhow::Result<u64> {
            if self.withdraw_fails.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("field-ops unreachable")
            }
            self.withdrawn.lock().unwrap().push(order_id);
            Ok(1)
        }
    }

    #[derive(Default)]
    struct Payments {
        void_calls: Mutex<Vec<Uuid>>,
        refund_calls: Mutex<Vec<(Uuid, Option<i64>)>>,
        refund_fails: std::sync::atomic::AtomicBool,
    }
    #[async_trait::async_trait]
    impl OrderPayments for Payments {
        async fn authorize(&self, _t: Uuid, _o: Uuid, _a: i64, _c: &str, _r: &str)
            -> anyhow::Result<AuthorizedIntent> {
            unreachable!("the recovery sweep never opens a new authorization")
        }
        async fn capture(&self, _intent_id: Uuid, _amount_cents: Option<i64>) -> anyhow::Result<()> {
            unreachable!("the recovery sweep never captures")
        }
        async fn void(&self, intent_id: Uuid) -> anyhow::Result<()> {
            self.void_calls.lock().unwrap().push(intent_id);
            Ok(())
        }
        async fn refund(&self, intent_id: Uuid, amount_cents: Option<i64>, _reason: &str) -> anyhow::Result<()> {
            self.refund_calls.lock().unwrap().push((intent_id, amount_cents));
            if self.refund_fails.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("payments unreachable");
            }
            Ok(())
        }
    }

    /// Records `order.cancelled` publishes.
    #[derive(Default)]
    struct Cancelled(Mutex<Vec<Uuid>>);
    #[async_trait::async_trait]
    impl OrderEvents for Cancelled {
        async fn order_placed(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_delivered(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_cancelled(&self, o: &Order, _: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(o.id);
            Ok(())
        }
        async fn order_failed(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_refunded(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn basket_proposed(&self, _: Uuid, _: Uuid, _: Uuid, _: usize) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_leg_picked_up(&self, _: Uuid, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_payout_accrued(&self, _: Uuid, _: Uuid, _: &str, _: i64) -> anyhow::Result<()> { Ok(()) }
    }

    fn a_leg(tenant: Uuid) -> crate::domain::entities::VendorLeg {
        crate::domain::entities::VendorLeg::settle(tenant, Uuid::new_v4(), 1_000, 1_500)
    }

    /// Old enough to be retried, not old enough to escalate.
    fn stuck_order(with_point: bool) -> Order {
        let mut o = Order::place(
            Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![], 4_900, 0, 3_500, 14.5995, 120.9842,
        );
        o.status = OrderStatus::AwaitingCourier;
        o.legs = vec![a_leg(o.tenant_id)];
        o.placed_at = Utc::now() - Duration::minutes(GRACE_MINUTES + 1);
        if !with_point {
            o.delivery_lat = None;
            o.delivery_lng = None;
        }
        o
    }

    /// An `Online` order, authorized `mins_since_authorized` minutes ago, with
    /// nobody having accepted the job yet.
    fn authorized_online_order(mins_since_authorized: i64) -> (Order, Uuid) {
        let mut o = Order::place(
            Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![], 4_900, 0, 3_500, 14.5995, 120.9842,
        );
        let prepaid = o.grand_total_cents;
        o = o.with_payment(PaymentMethod::Online, prepaid);
        let intent_id = Uuid::new_v4();
        o.payment_authorized(intent_id).unwrap();
        o.legs = vec![a_leg(o.tenant_id)];
        o.payment_authorized_at = Some(Utc::now() - Duration::minutes(mins_since_authorized));
        o.status = OrderStatus::AwaitingCourier;
        (o, intent_id)
    }

    async fn sweep_with(order: Order, fail: bool)
        -> (Arc<Dispatch>, Arc<Telemetry>, usize) {
        let dispatch = Arc::new(Dispatch { fail, ..Default::default() });
        let telemetry = Arc::new(Telemetry::default());
        let payments = Arc::new(Payments::default());
        let svc = RecoveryService::new(
            Arc::new(Orders::seeded(vec![order])), telemetry.clone(), dispatch.clone(),
            payments, TEST_TIMEOUT_MINS,
        );
        let escalated = svc.sweep().await.unwrap();
        (dispatch, telemetry, escalated)
    }

    #[tokio::test]
    async fn a_stuck_order_is_re_offered_at_a_wider_radius() {
        let mut o = stuck_order(true);
        let leg = || crate::domain::entities::VendorLeg::settle(o.tenant_id, Uuid::new_v4(), 1_000, 1_500);
        let (waiting, mut collected) = (leg(), leg());
        collected.status = crate::domain::entities::LegStatus::PickedUp;
        let stuck_pickups = vec![waiting.vendor_id];
        o.legs = vec![waiting, collected];
        let id = o.id;
        let (dispatch, telemetry, escalated) = sweep_with(o, false).await;

        let calls = dispatch.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "the stuck order must be re-offered");
        assert_eq!(calls[0].0, id);
        assert_eq!((calls[0].1, calls[0].2), (14.5995, 120.9842),
                   "re-offered to the order's own destination");
        assert!(calls[0].3 > FIRST_OFFER_RADIUS_KM,
                "a retry must reach further than the first offer, got {}", calls[0].3);

        assert!(telemetry.0.lock().unwrap().iter().any(|e| e == event_type::COURIER_REOFFERED),
                "the timeline must record that we tried again");
        assert_eq!(dispatch.cod.lock().unwrap()[0], 4_900,
                   "a re-offer must still declare the cash to collect — a courier                     who takes the retry and collects nothing leaves the order unpaid");
        assert_eq!(dispatch.refs.lock().unwrap()[0], stuck_pickups,
                   "a re-offer names what is still to be collected");
        assert_eq!(escalated, 0, "a retried order is not an escalation");
    }

    #[tokio::test]
    async fn a_re_offer_after_a_refusal_asks_only_for_what_is_still_sold() {
        let mut o = stuck_order(true);
        let tenant = o.tenant_id;
        let leg = || crate::domain::entities::VendorLeg::settle(tenant, Uuid::new_v4(), 1_000, 1_500);
        o.legs = vec![leg(), leg()];
        o.grand_total_cents += 2_000;
        o.legs[1].status = crate::domain::entities::LegStatus::Rejected;

        let (dispatch, _, _) = sweep_with(o, false).await;

        assert_eq!(*dispatch.cod.lock().unwrap(), vec![5_900]);
    }

    #[tokio::test]
    async fn an_order_that_moved_after_the_list_was_read_is_not_re_offered() {
        for moved in [OrderStatus::Cancelled, OrderStatus::Collecting] {
            let orders = Arc::new(Orders::seeded(vec![stuck_order(true)]));
            *orders.3.lock().unwrap() = Some(moved);
            let dispatch = Arc::new(Dispatch::default());
            let svc = RecoveryService::new(
                orders, Arc::new(Telemetry::default()), dispatch.clone(),
                Arc::new(Payments::default()), TEST_TIMEOUT_MINS,
            );
            svc.sweep().await.unwrap();
            assert!(dispatch.calls.lock().unwrap().is_empty(), "{moved:?}");
        }
    }

    #[tokio::test]
    async fn nothing_left_to_collect_is_never_offered_by_anyone() {
        use crate::domain::entities::LegStatus;
        for status in [LegStatus::Rejected, LegStatus::PickedUp] {
            let mut o = stuck_order(true);
            o.legs[0].status = status;
            let dispatch = Dispatch::default();
            let ids = offer_to_couriers(&dispatch, &o, 14.6, 121.0, 12.0).await.unwrap();
            assert!(ids.is_empty() && dispatch.calls.lock().unwrap().is_empty(), "{status:?}");

            let (id, tenant) = (o.id, o.tenant_id);
            let out = reoffer(&Orders::seeded(vec![o]), &Telemetry::default(), &dispatch, tenant, id, None).await;
            assert!(matches!(out, Err(ReofferError::NotAwaitingCourier)), "{status:?}");
        }
    }

    #[tokio::test]
    async fn offers_made_for_an_order_that_ended_meanwhile_are_withdrawn() {
        for (status, withdrawn) in [(OrderStatus::Cancelled, 1), (OrderStatus::Collecting, 0)] {
            let o = stuck_order(true);
            let (id, tenant) = (o.id, o.tenant_id);
            let orders = Arc::new(Orders::seeded(vec![o]));
            let dispatch = Arc::new(Dispatch::default());
            *dispatch.during_offer.lock().unwrap() = Some((orders.clone(), status));
            let svc = RecoveryService::new(
                orders.clone(), Arc::new(Telemetry::default()), dispatch.clone(),
                Arc::new(Payments::default()), TEST_TIMEOUT_MINS,
            );
            svc.sweep().await.unwrap();
            assert_eq!(dispatch.withdrawn.lock().unwrap().len(), withdrawn, "sweep, {status:?}");

            orders.set_status(id, OrderStatus::AwaitingCourier);
            reoffer(&orders, &Telemetry::default(), &dispatch, tenant, id, None).await.unwrap();
            assert_eq!(dispatch.withdrawn.lock().unwrap().len(), withdrawn * 2, "ops, {status:?}");
        }
    }

    /// A paid card order whose first offer reached nobody stays `placed`.
    #[tokio::test]
    async fn a_paid_order_nobody_was_offered_is_offered_again_inside_the_window() {
        for (mins, offers) in [(1, 0), (3, 1), (TEST_TIMEOUT_MINS - 1, 1), (TEST_TIMEOUT_MINS + 1, 0)] {
            let (mut o, _) = authorized_online_order(mins);
            o.status = OrderStatus::Placed;
            let id = o.id;
            let orders = Arc::new(Orders::seeded(vec![o]));
            let dispatch = Arc::new(Dispatch::default());
            let svc = RecoveryService::new(
                orders.clone(), Arc::new(Telemetry::default()), dispatch.clone(),
                Arc::new(Payments::default()), TEST_TIMEOUT_MINS,
            );
            svc.sweep().await.unwrap();
            svc.sweep().await.unwrap();

            // Once offered it is `awaiting_courier`, and is not offered again.
            assert_eq!(dispatch.calls.lock().unwrap().len(), offers, "{mins} minutes");
            assert_eq!(orders.4.lock().unwrap().len(), offers, "{mins} minutes");
            if offers == 1 {
                assert_eq!(*dispatch.cod.lock().unwrap(), vec![0]);
                assert_eq!(orders.get(id).status, OrderStatus::AwaitingCourier);
            }
        }
    }

    /// Online orders leave the sweep before its Retry arm, so the prepaid
    /// amount is set on a non-online order here: the arm must read the amount
    /// still owed, however it came to be paid.
    #[tokio::test]
    async fn a_prepaid_order_is_re_offered_by_the_sweep_with_no_cash_to_collect() {
        let mut o = stuck_order(true);
        o.prepaid_amount_cents = o.grand_total_cents;

        let (dispatch, _, _) = sweep_with(o, false).await;

        assert_eq!(*dispatch.cod.lock().unwrap(), vec![0]);
    }

    #[tokio::test]
    async fn an_ops_reoffer_of_a_prepaid_order_asks_for_no_cash() {
        let (o, _) = authorized_online_order(1);
        let (id, tenant) = (o.id, o.tenant_id);
        let orders = Orders::seeded(vec![o]);
        let (telemetry, dispatch) = (Telemetry::default(), Dispatch::default());

        reoffer(&orders, &telemetry, &dispatch, tenant, id, None).await.unwrap();

        assert_eq!(*dispatch.cod.lock().unwrap(), vec![0]);
    }

    #[tokio::test]
    async fn an_ops_reoffer_of_a_cod_order_asks_for_the_full_total() {
        let o = stuck_order(true);
        let (id, tenant, total) = (o.id, o.tenant_id, o.grand_total_cents);
        let orders = Orders::seeded(vec![o]);
        let (telemetry, dispatch) = (Telemetry::default(), Dispatch::default());

        reoffer(&orders, &telemetry, &dispatch, tenant, id, None).await.unwrap();

        assert_eq!(*dispatch.cod.lock().unwrap(), vec![total]);
    }

    /// Orders placed before migration 0013 have no destination. Re-offering to
    /// a guessed point would send a courier to the wrong address.
    #[tokio::test]
    async fn an_order_with_no_delivery_point_is_never_re_offered() {
        let (dispatch, _, _) = sweep_with(stuck_order(false), false).await;
        assert!(dispatch.calls.lock().unwrap().is_empty(),
                "no destination means no re-offer, at any radius");
    }

    /// One unreachable dispatch must not stop the sweep — the next pass retries.
    #[tokio::test]
    async fn a_failed_re_offer_does_not_fail_the_sweep() {
        let (dispatch, telemetry, escalated) = sweep_with(stuck_order(true), true).await;

        assert_eq!(dispatch.calls.lock().unwrap().len(), 1, "it was attempted");
        assert_eq!(escalated, 0);
        assert!(!telemetry.0.lock().unwrap().iter().any(|e| e == event_type::COURIER_REOFFERED),
                "a failed re-offer must not be recorded as a successful one");
    }

    /// The test the whole no-courier-timeout feature exists for: an
    /// authorized order nobody accepted, well past the window, must have its
    /// hold voided exactly once and the order cancelled — never charging the
    /// customer for a delivery nobody made.
    #[tokio::test]
    async fn an_online_order_past_the_no_courier_timeout_is_voided_and_cancelled() {
        let (order, intent_id) = authorized_online_order(TEST_TIMEOUT_MINS + 1);
        let order_id = order.id;
        let dispatch = Arc::new(Dispatch::default());
        let telemetry = Arc::new(Telemetry::default());
        let payments = Arc::new(Payments::default());
        let orders = Arc::new(Orders::seeded(vec![order]));

        let svc = RecoveryService::new(
            orders.clone(), telemetry.clone(), dispatch.clone(), payments.clone(), TEST_TIMEOUT_MINS,
        );
        svc.sweep().await.unwrap();

        assert_eq!(payments.void_calls.lock().unwrap().as_slice(), &[intent_id],
                   "the hold must be voided exactly once");
        assert!(dispatch.calls.lock().unwrap().is_empty(),
                "an online order never goes through the COD retry ladder");

        let saved = orders.0.lock().unwrap().iter().find(|o| o.id == order_id).cloned().unwrap();
        assert_eq!(saved.payment_status, PaymentStatus::Voided);
        assert_eq!(saved.status, OrderStatus::Cancelled);
    }

    #[tokio::test]
    async fn a_timed_out_order_has_its_offers_withdrawn_and_a_failure_is_retried() {
        let (order, _) = authorized_online_order(TEST_TIMEOUT_MINS + 1);
        let id = order.id;
        let dispatch = Arc::new(Dispatch::default());
        dispatch.withdraw_fails.store(true, std::sync::atomic::Ordering::SeqCst);
        let orders = Arc::new(Orders::seeded(vec![order]));
        let svc = RecoveryService::new(
            orders.clone(), Arc::new(Telemetry::default()), dispatch.clone(),
            Arc::new(Payments::default()), TEST_TIMEOUT_MINS,
        );

        svc.sweep().await.unwrap();
        assert_eq!(orders.get(id).status, OrderStatus::Cancelled, "the void and cancel stand");
        assert_eq!(orders.2.lock().unwrap().len(), 1);

        dispatch.withdraw_fails.store(false, std::sync::atomic::Ordering::SeqCst);
        svc.sweep().await.unwrap();
        assert_eq!(dispatch.withdrawn.lock().unwrap().as_slice(), &[id]);
        assert!(orders.2.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_ended_order_still_holding_an_authorization_is_voided() {
        let (mut order, intent_id) = authorized_online_order(0);
        order.status = OrderStatus::Cancelled;
        let id = order.id;
        let orders = Arc::new(Orders::seeded(vec![order]));
        let payments = Arc::new(Payments::default());
        let svc = RecoveryService::new(
            orders.clone(), Arc::new(Telemetry::default()), Arc::new(Dispatch::default()),
            payments.clone(), TEST_TIMEOUT_MINS,
        );
        // The fake lists every order as awaiting a courier; the status keeps
        // this one out of the no-courier timeout.
        svc.sweep().await.unwrap();

        assert_eq!(payments.void_calls.lock().unwrap().as_slice(), &[intent_id]);
        assert_eq!(orders.get(id).payment_status, PaymentStatus::Voided);
    }

    /// Still inside the window — must not void yet, and must not fall through
    /// to the COD retry ladder either.
    #[tokio::test]
    async fn an_online_order_still_inside_the_window_is_left_alone() {
        let (order, _intent_id) = authorized_online_order(TEST_TIMEOUT_MINS - 5);
        let (dispatch, _telemetry, _escalated) = sweep_with(order, false).await;

        assert!(dispatch.calls.lock().unwrap().is_empty());
    }

    /// A voided order must never be re-voided by a later sweep tick — the
    /// gateway call must fire at most once across the order's whole lifetime.
    #[tokio::test]
    async fn a_second_sweep_tick_does_not_re_void_an_already_voided_order() {
        let (order, intent_id) = authorized_online_order(TEST_TIMEOUT_MINS + 1);
        let order_id = order.id;
        let dispatch = Arc::new(Dispatch::default());
        let telemetry = Arc::new(Telemetry::default());
        let payments = Arc::new(Payments::default());
        let orders = Arc::new(Orders::seeded(vec![order]));
        let svc = RecoveryService::new(
            orders.clone(), telemetry.clone(), dispatch.clone(), payments.clone(), TEST_TIMEOUT_MINS,
        );

        svc.sweep().await.unwrap();
        svc.sweep().await.unwrap();

        assert_eq!(payments.void_calls.lock().unwrap().as_slice(), &[intent_id],
                   "a second tick must not void a second time");
        let saved = orders.0.lock().unwrap().iter().find(|o| o.id == order_id).cloned().unwrap();
        assert_eq!(saved.payment_status, PaymentStatus::Voided);
    }

    /// A `Pending` online order — still on the hosted checkout page, or
    /// waiting for the `payment.intent.authorized` webhook — has never had a
    /// courier offered. The COD retry ladder must not touch it, and there is
    /// nothing to void yet either.
    #[tokio::test]
    async fn a_pending_online_order_is_untouched_by_the_sweep() {
        let mut o = Order::place(
            Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![], 4_900, 0, 3_500, 14.5995, 120.9842,
        );
        let prepaid = o.grand_total_cents;
        o = o.with_payment(PaymentMethod::Online, prepaid);
        // Still `Placed` — checkout never calls `courier_offered` on this
        // branch — and old enough that a COD order in the same state would
        // already be escalating.
        o.placed_at = Utc::now() - Duration::minutes(GRACE_MINUTES + 10);

        let (dispatch, telemetry, escalated) = sweep_with(o, false).await;

        assert!(dispatch.calls.lock().unwrap().is_empty(), "no courier offer has happened yet");
        assert!(!telemetry.0.lock().unwrap().iter().any(|e| e == event_type::ORDER_ESCALATED),
                "a pending online order is not a stuck COD order");
        assert_eq!(escalated, 0);
    }

    /// An escalation-aged COD order.
    fn escalating_order() -> Order {
        let mut o = stuck_order(true);
        o.placed_at = Utc::now() - Duration::minutes(RETRY_WINDOW_MINUTES + 5);
        o
    }

    fn service_over(orders: Arc<Orders>, telemetry: Arc<Telemetry>, dispatch: Arc<Dispatch>)
        -> RecoveryService
    {
        RecoveryService::new(orders, telemetry, dispatch, Arc::new(Payments::default()),
                             TEST_TIMEOUT_MINS)
    }

    fn escalation_rows(t: &Telemetry) -> usize {
        t.0.lock().unwrap().iter().filter(|e| *e == event_type::ORDER_ESCALATED).count()
    }

    /// The regression: the arm used to fire on every tick forever.
    #[tokio::test]
    async fn an_order_is_escalated_once_across_repeated_sweeps() {
        let o = escalating_order();
        let id = o.id;
        let orders = Arc::new(Orders::seeded(vec![o]));
        let telemetry = Arc::new(Telemetry::default());
        let svc = service_over(orders.clone(), telemetry.clone(), Arc::new(Dispatch::default()));

        assert_eq!(svc.sweep().await.unwrap(), 1, "first tick escalates");
        assert_eq!(svc.sweep().await.unwrap(), 0, "second tick must stay quiet");
        assert_eq!(svc.sweep().await.unwrap(), 0);

        assert_eq!(escalation_rows(&telemetry), 1);
        assert!(orders.get(id).escalated_at.is_some(), "the stamp is persisted");
    }

    /// A failed stamp must neither abort the sweep nor swallow the alert: the
    /// order after it is still looked at.
    #[tokio::test]
    async fn a_stamp_failure_does_not_abort_the_sweep() {
        let first = escalating_order();
        let second = escalating_order();
        let orders = Arc::new(Orders::with_failing_stamp(vec![first, second]));
        let telemetry = Arc::new(Telemetry::default());
        let svc = service_over(orders, telemetry.clone(), Arc::new(Dispatch::default()));

        let n = svc.sweep().await.expect("a stamp error must not fail the sweep");

        assert_eq!(n, 2, "both orders are still raised");
        assert_eq!(escalation_rows(&telemetry), 2);
    }

    #[tokio::test]
    async fn an_already_escalated_order_is_skipped() {
        let mut o = escalating_order();
        o.escalated_at = Some(Utc::now());
        let (_, telemetry, escalated) = sweep_with(o, false).await;
        assert_eq!(escalated, 0);
        assert_eq!(escalation_rows(&telemetry), 0);
    }

    #[test]
    fn the_reoffer_radius_defaults_and_clamps() {
        assert_eq!(clamp_reoffer_radius(None), 12.0);
        assert_eq!(clamp_reoffer_radius(Some(f64::NAN)), 12.0);
        assert_eq!(clamp_reoffer_radius(Some(0.0)), 1.0);
        assert_eq!(clamp_reoffer_radius(Some(-5.0)), 1.0);
        assert_eq!(clamp_reoffer_radius(Some(7.5)), 7.5);
        assert_eq!(clamp_reoffer_radius(Some(3000.0)), 30.0);
        assert_eq!(clamp_reoffer_radius(Some(f64::INFINITY)), 12.0);
    }

    async fn reoffer(orders: &Orders, telemetry: &Telemetry, dispatch: &Dispatch,
                     tenant: Uuid, id: Uuid, radius: Option<f64>)
        -> Result<ReofferOutcome, ReofferError>
    {
        reoffer_order(orders, telemetry, dispatch, tenant, id, None, radius).await
    }

    #[tokio::test]
    async fn reoffer_uses_the_clamped_radius_and_leaves_the_stamp() {
        let mut o = escalating_order();
        o.escalated_at = Some(Utc::now());
        let (id, tenant) = (o.id, o.tenant_id);
        let orders = Orders::seeded(vec![o]);
        let (telemetry, dispatch) = (Telemetry::default(), Dispatch::default());

        let out = reoffer(&orders, &telemetry, &dispatch, tenant, id, Some(500.0)).await.unwrap();

        assert_eq!(out, ReofferOutcome { offered_to: 1, radius_km: 30.0 });
        assert_eq!(dispatch.calls.lock().unwrap()[0].3, 30.0);
        assert!(orders.get(id).escalated_at.is_some(),
                "a re-offer must not clear the stamp: the order stays in the queue");
        assert!(telemetry.0.lock().unwrap().iter().any(|e| e == event_type::COURIER_REOFFERED));

        let out = reoffer(&orders, &telemetry, &dispatch, tenant, id, None).await.unwrap();
        assert_eq!(out.radius_km, 12.0, "default radius");
    }

    #[tokio::test]
    async fn reoffer_is_tenant_scoped() {
        let o = escalating_order();
        let id = o.id;
        let orders = Orders::seeded(vec![o]);
        let (telemetry, dispatch) = (Telemetry::default(), Dispatch::default());

        let r = reoffer(&orders, &telemetry, &dispatch, Uuid::new_v4(), id, None).await;

        assert!(matches!(r, Err(ReofferError::NotFound)), "another tenant's order is a 404");
        assert!(dispatch.calls.lock().unwrap().is_empty(), "and nothing was offered");
        assert!(matches!(
            reoffer(&orders, &telemetry, &dispatch, Uuid::new_v4(), Uuid::new_v4(), None).await,
            Err(ReofferError::NotFound)));
    }

    #[tokio::test]
    async fn reoffer_refuses_an_order_not_awaiting_a_courier() {
        let mut o = escalating_order();
        o.status = OrderStatus::Collecting;
        let (id, tenant) = (o.id, o.tenant_id);
        let orders = Orders::seeded(vec![o]);
        let (telemetry, dispatch) = (Telemetry::default(), Dispatch::default());

        let r = reoffer(&orders, &telemetry, &dispatch, tenant, id, None).await;

        assert!(matches!(r, Err(ReofferError::NotAwaitingCourier)));
        assert!(dispatch.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reoffer_refuses_an_unpaid_online_order() {
        let mut o = escalating_order();
        let prepaid = o.grand_total_cents;
        o = o.with_payment(PaymentMethod::Online, prepaid);
        let (id, tenant) = (o.id, o.tenant_id);
        let orders = Orders::seeded(vec![o]);
        let (telemetry, dispatch) = (Telemetry::default(), Dispatch::default());

        let r = reoffer(&orders, &telemetry, &dispatch, tenant, id, None).await;

        assert!(matches!(r, Err(ReofferError::NotAwaitingCourier)));
    }

    #[tokio::test]
    async fn reoffer_that_reaches_nobody_keeps_the_order_in_the_queue() {
        let mut o = escalating_order();
        o.escalated_at = Some(Utc::now());
        let (id, tenant) = (o.id, o.tenant_id);
        let orders = Orders::seeded(vec![o]);
        let telemetry = Telemetry::default();
        struct Nobody;
        #[async_trait::async_trait]
        impl CourierDispatch for Nobody {
            async fn offer(&self, _: Uuid, _: Uuid, _: f64, _: f64, _: f64, _: i64, _: i64,
                           _: i64, _: Option<serde_json::Value>, _refs: Vec<Uuid>) -> anyhow::Result<Vec<Uuid>> {
                Ok(vec![])
            }
        }

        let out = reoffer_order(&orders, &telemetry, &Nobody, tenant, id, None, None).await.unwrap();

        assert_eq!(out.offered_to, 0);
        assert!(orders.get(id).escalated_at.is_some());
    }

    /// The point of not clearing: the sweep right after an ops re-offer must
    /// not re-alert, because `decide()` keys on `placed_at` and would
    /// otherwise put the order straight back on the next tick.
    #[tokio::test]
    async fn a_sweep_after_a_reoffer_does_not_re_alert() {
        let o = escalating_order();
        let (id, tenant) = (o.id, o.tenant_id);
        let orders = Arc::new(Orders::seeded(vec![o]));
        let telemetry = Arc::new(Telemetry::default());
        let dispatch = Arc::new(Dispatch::default());
        let svc = service_over(orders.clone(), telemetry.clone(), dispatch.clone());

        assert_eq!(svc.sweep().await.unwrap(), 1);
        reoffer(&orders, &telemetry, &dispatch, tenant, id, None).await.unwrap();
        assert_eq!(svc.sweep().await.unwrap(), 0, "no re-alert after the re-offer");

        assert_eq!(escalation_rows(&telemetry), 1);
        assert!(orders.get(id).escalated_at.is_some());
    }

    // ── refund retry ─────────────────────────────────────────────────────────

    /// A failed order whose refund request never landed: payment still captured.
    fn failed_captured_order() -> (Order, Uuid) {
        let (mut o, intent_id) = authorized_online_order(1);
        o.courier_claimed(Uuid::new_v4(), None).unwrap();
        o.payment_captured().unwrap();
        o.fail("customer_unreachable").unwrap();
        (o, intent_id)
    }

    fn sweeper(orders: Arc<Orders>, payments: Arc<Payments>) -> RecoveryService {
        RecoveryService::new(
            orders, Arc::new(Telemetry::default()), Arc::new(Dispatch::default()), payments, TEST_TIMEOUT_MINS,
        )
    }

    fn stored(orders: &Orders, id: Uuid) -> Order {
        orders.0.lock().unwrap().iter().find(|o| o.id == id).cloned().unwrap()
    }

    /// The sweep half of the refund-trap fix: the courier consumer could not reach
    /// payments, left the order `failed`/`captured`, and the sweep finishes it.
    #[tokio::test]
    async fn the_sweep_retries_a_refund_that_never_landed() {
        let (order, intent_id) = failed_captured_order();
        let id = order.id;
        let orders = Arc::new(Orders::seeded(vec![order]));
        let payments = Arc::new(Payments::default());

        sweeper(orders.clone(), payments.clone()).sweep().await.unwrap();

        let calls = payments.refund_calls.lock().unwrap().clone();
        assert_eq!(calls, vec![(intent_id, None)], "the full amount, asked once");
        assert_eq!(stored(&orders, id).payment_status, PaymentStatus::RefundPending);
        assert_eq!(stored(&orders, id).status, OrderStatus::Failed);
    }

    /// Payments still down: nothing is lost, the order stays `captured` for the
    /// next tick, and the sweep does not error.
    #[tokio::test]
    async fn a_refund_retry_that_fails_stays_retryable() {
        let (order, _) = failed_captured_order();
        let id = order.id;
        let orders = Arc::new(Orders::seeded(vec![order]));
        let payments = Arc::new(Payments::default());
        payments.refund_fails.store(true, std::sync::atomic::Ordering::SeqCst);
        let svc = sweeper(orders.clone(), payments.clone());

        svc.sweep().await.expect("a payments outage must not fail the sweep");
        assert_eq!(stored(&orders, id).payment_status, PaymentStatus::Captured);

        payments.refund_fails.store(false, std::sync::atomic::Ordering::SeqCst);
        svc.sweep().await.unwrap();
        assert_eq!(stored(&orders, id).payment_status, PaymentStatus::RefundPending);
    }

    /// `RefundPending` is re-asked too: that is how a lost
    /// `payment.intent.refunded` is recovered, since payments re-publishes it on a
    /// repeated request. It does not change the order.
    #[tokio::test]
    async fn a_refund_still_pending_is_re_asked_so_a_lost_event_is_recovered() {
        let (mut order, _) = failed_captured_order();
        order.payment_refund_requested().unwrap();
        let id = order.id;
        let orders = Arc::new(Orders::seeded(vec![order]));
        let payments = Arc::new(Payments::default());

        sweeper(orders.clone(), payments.clone()).sweep().await.unwrap();

        assert_eq!(payments.refund_calls.lock().unwrap().len(), 1);
        assert_eq!(stored(&orders, id).payment_status, PaymentStatus::RefundPending);
    }

    /// An ops cancel after capture shares the same retry.
    #[tokio::test]
    async fn the_sweep_also_retries_a_cancelled_captured_order() {
        let (mut order, _) = failed_captured_order();
        order.status = OrderStatus::Cancelled;
        order.failure_reason = None;
        let id = order.id;
        let orders = Arc::new(Orders::seeded(vec![order]));
        let payments = Arc::new(Payments::default());

        sweeper(orders.clone(), payments.clone()).sweep().await.unwrap();

        assert_eq!(stored(&orders, id).payment_status, PaymentStatus::RefundPending);
    }

    /// Once refunded there is nothing left to ask, however many ticks pass.
    #[tokio::test]
    async fn a_refunded_order_is_never_asked_again() {
        let (mut order, _) = failed_captured_order();
        order.payment_refund_requested().unwrap();
        order.payment_refunded(100).unwrap();
        let orders = Arc::new(Orders::seeded(vec![order]));
        let payments = Arc::new(Payments::default());

        let svc = sweeper(orders, payments.clone());
        svc.sweep().await.unwrap();
        svc.sweep().await.unwrap();

        assert!(payments.refund_calls.lock().unwrap().is_empty());
    }

    /// The no-courier void tells the customer, through the same event the ops
    /// cancel route uses.
    #[tokio::test]
    async fn the_no_courier_void_publishes_order_cancelled() {
        let (order, _) = authorized_online_order(TEST_TIMEOUT_MINS + 1);
        let id = order.id;
        let orders = Arc::new(Orders::seeded(vec![order]));
        let events = Arc::new(Cancelled::default());
        let svc = sweeper(orders, Arc::new(Payments::default())).with_events(events.clone());

        svc.sweep().await.unwrap();
        svc.sweep().await.unwrap();

        assert_eq!(events.0.lock().unwrap().as_slice(), &[id], "published exactly once");
    }
}
