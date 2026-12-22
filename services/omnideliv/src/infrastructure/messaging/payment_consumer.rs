//! Consumes `payment.intent.authorized` / `payment.intent.failed`
//! (`purpose == "omnideliv_order"` only — other purposes belong to other
//! consumers on other services, e.g. order-intake's `shipping_fee` purpose
//! sharing these same two topics; see
//! `services/order-intake/src/infrastructure/messaging/payment_consumer.rs`,
//! whose shape this mirrors).
//!
//! This is the deferred half of `CheckoutService::place`'s `Online` branch.
//! `place` opens an authorization hold and returns a checkout URL WITHOUT
//! ever calling `dispatch.offer` — `offer` only reports who a job was
//! *offered to*, not who accepted, and for a fresh online order nobody has
//! even been asked yet. Offering the job is this consumer's job, triggered
//! only once the hold is confirmed real:
//!
//! * On **authorized**: replay the exact offer card `place` built and stashed
//!   on `Order::pending_offer_card`, offer the job to couriers, and mark the
//!   order `AwaitingCourier` — the same state a COD order reaches immediately
//!   at checkout, just later.
//! * On **failed** (a declined webhook, or `services/payments`' own sweep
//!   expiring an uncompleted checkout session — both publish this identical
//!   event, see `PaymentIntentFailed`'s doc comment in `libs/events`): cancel
//!   the order. No courier was ever offered, so there is nothing to undo on
//!   that side, and the customer was never charged.
//!
//! * On **refunded** (a failed delivery or ops cancel after capture, confirmed by
//!   payments): move the order's payment to `Refunded`, record the amount, and
//!   tell the customer.
//!
//! An authorization that lands on an order already cancelled or failed is
//! released at once; the recovery sweep retries a release that fails.
//!
//! Every handler is idempotent against Kafka's at-least-once redelivery.

use std::sync::Arc;

use anyhow::Context;
use logisticos_events::{
    envelope::Event,
    payloads::{PaymentIntentAuthorized, PaymentIntentFailed, PaymentIntentRefunded},
    topics,
};
use uuid::Uuid;

use crate::application::services::order_payments::OrderPayments;
use crate::application::services::order_refunds::{settle_payment, RefundPolicy};
use crate::application::services::{CourierDispatch, FIRST_OFFER_RADIUS_KM};
use crate::domain::entities::telemetry::event_type;
use crate::domain::entities::{Order, OrderStatus, PaymentStatus, TelemetryEvent};
use crate::domain::repositories::{OrderRepository, TelemetryRepository};

/// Purpose tag `CheckoutService::place`'s `Online` branch stamps on every
/// intent it opens (via `OmniPaymentsClient::authorize`) — the only kind of
/// payment intent OmniDeliv ever creates, and therefore the only kind this
/// consumer acts on.
const OMNIDELIV_ORDER_PURPOSE: &str = "omnideliv_order";

/// Dispatches on topic, deserializes into the strongly-typed envelope for
/// that topic, and filters to `purpose == "omnideliv_order"` before acting —
/// any other purpose (order-intake's `shipping_fee`, or a future one) is a
/// silent no-op here, not an error.
#[allow(clippy::too_many_arguments)]
pub async fn handle(
    topic: &str,
    json: serde_json::Value,
    orders: &Arc<dyn OrderRepository>,
    telemetry: &Arc<dyn TelemetryRepository>,
    dispatch: &Arc<dyn CourierDispatch>,
    vendor_events: &Arc<dyn super::VendorLegEvents>,
    order_events: &Arc<dyn super::OrderEvents>,
    payments: &Arc<dyn OrderPayments>,
) -> anyhow::Result<()> {
    match topic {
        topics::PAYMENT_INTENT_AUTHORIZED => {
            let evt: Event<PaymentIntentAuthorized> = serde_json::from_value(json)
                .context("failed to deserialize payment.intent.authorized event")?;
            if evt.data.purpose != OMNIDELIV_ORDER_PURPOSE {
                return Ok(());
            }
            handle_authorized(
                evt.tenant_id, evt.data.reference_id, evt.data.intent_id,
                orders, telemetry, dispatch, vendor_events, payments,
            ).await
        }
        topics::PAYMENT_INTENT_FAILED => {
            let evt: Event<PaymentIntentFailed> = serde_json::from_value(json)
                .context("failed to deserialize payment.intent.failed event")?;
            if evt.data.purpose != OMNIDELIV_ORDER_PURPOSE {
                return Ok(());
            }
            handle_failed(evt.tenant_id, evt.data.reference_id, &evt.data.reason, orders, telemetry).await
        }
        topics::PAYMENT_INTENT_REFUNDED => {
            let evt: Event<PaymentIntentRefunded> = serde_json::from_value(json)
                .context("failed to deserialize payment.intent.refunded event")?;
            if evt.data.purpose != OMNIDELIV_ORDER_PURPOSE {
                return Ok(());
            }
            handle_refunded(
                evt.tenant_id, evt.data.reference_id, evt.data.intent_id,
                evt.data.total_refunded_cents, orders, telemetry, order_events,
            ).await
        }
        _ => Ok(()),
    }
}

/// Payments confirmed the customer's refund. `RefundPending` (or `Captured`, if
/// this event overtook our own save of the request) becomes `Refunded`, the
/// amount is recorded, the timeline notes it, and the customer is told.
///
/// Idempotent: an order already `Refunded` is a duplicate delivery and is left
/// alone — in particular the customer is not messaged twice. Payments
/// deliberately re-publishes this event when a refund request is repeated, so
/// duplicates are expected, not exceptional.
async fn handle_refunded(
    tenant_id: Uuid,
    order_id: Uuid,
    intent_id: Uuid,
    refunded_cents: i64,
    orders: &Arc<dyn OrderRepository>,
    telemetry: &Arc<dyn TelemetryRepository>,
    order_events: &Arc<dyn super::OrderEvents>,
) -> anyhow::Result<()> {
    let Some(mut order) = orders.find_by_id(tenant_id, order_id).await? else {
        tracing::warn!(%order_id, "payment.intent.refunded for an unknown order");
        return Ok(());
    };

    if order.payment_status == PaymentStatus::Refunded {
        return Ok(());
    }
    // A refund of some other intent is not this order's refund.
    if order.payment_intent_id != Some(intent_id) {
        tracing::warn!(%order_id, %intent_id, "payment.intent.refunded names a different intent — ignoring");
        return Ok(());
    }
    // Anything but Captured/RefundPending means money this order never took (or
    // already returned another way). Erroring would redeliver a message that
    // can never succeed.
    if let Err(e) = order.payment_refunded(refunded_cents) {
        tracing::warn!(%order_id, err = %e, status = ?order.payment_status,
            "payment.intent.refunded for an order whose payment is not refundable — ignoring");
        return Ok(());
    }
    orders.save(&order).await?;

    let e = TelemetryEvent::new(
        tenant_id, order_id, event_type::PAYMENT_REFUNDED, None, None,
        serde_json::json!({ "intent_id": intent_id, "refunded_cents": refunded_cents }),
    );
    if let Err(err) = telemetry.append(&e).await {
        tracing::error!(err = %err, %order_id, "refund telemetry failed");
    }

    // After the save: the refund is a fact either way, and losing the
    // notification is the smaller loss.
    if let Err(err) = order_events.order_refunded(&order).await {
        tracing::error!(err = %err, %order_id, "order.refunded publish failed");
    }
    Ok(())
}

/// Funds are ring-fenced — offer the job. Idempotent: an order already past
/// `Placed` (already offered by an earlier delivery of this same event, or
/// resolved some other way since) is a no-op on the offer, though the
/// (already-idempotent) `payment_authorized` transition still runs so a
/// stale `payment_intent_id`/`payment_authorized_at` is never left behind.
#[allow(clippy::too_many_arguments)]
async fn handle_authorized(
    tenant_id: Uuid,
    order_id: Uuid,
    intent_id: Uuid,
    orders: &Arc<dyn OrderRepository>,
    telemetry: &Arc<dyn TelemetryRepository>,
    dispatch: &Arc<dyn CourierDispatch>,
    vendor_events: &Arc<dyn super::VendorLegEvents>,
    payments: &Arc<dyn OrderPayments>,
) -> anyhow::Result<()> {
    let Some(mut order) = orders.find_by_id(tenant_id, order_id).await? else {
        // Not an error: the order may have been purged, or this is a replay
        // of an old partition. Logged so a systematic mismatch is visible.
        tracing::warn!(%order_id, "payment.intent.authorized for an unknown order");
        return Ok(());
    };

    if matches!(order.status, OrderStatus::Cancelled | OrderStatus::Failed) {
        return release_ended(order, intent_id, orders, telemetry, payments).await;
    }

    let already_offered = order.status != OrderStatus::Placed;

    order.payment_authorized(intent_id).map_err(|e| anyhow::anyhow!("{e}"))?;

    if already_offered {
        orders.save(&order).await?;
        return Ok(());
    }

    // A dine-in order is paid online but never dispatched: the food crosses a
    // room. It has no delivery point by construction, so it must skip the
    // courier offer entirely rather than fall into the "no delivery point"
    // error path below — which returned early and therefore never reached the
    // notification loop, leaving a paid table order the kitchen was never told
    // about.
    let offered: Vec<uuid::Uuid> = if order.fulfilment.needs_a_courier() {
        let (Some(lat), Some(lng)) = (order.delivery_lat, order.delivery_lng) else {
            // Cannot happen for a delivery order placed through this feature —
            // `place` always sets both — but an order is never worth
            // crash-looping the consumer over. Leave it `Placed`; the recovery
            // sweep's no-courier timeout will eventually void it.
            tracing::error!(%order_id, "authorized delivery order has no delivery point — cannot offer a courier");
            orders.save(&order).await?;
            return Ok(());
        };

        let offered = dispatch
            .offer(
                tenant_id, order.id, lat, lng, FIRST_OFFER_RADIUS_KM,
                order.courier_trip_cents, order.tip_cents, order.cod_amount_cents(),
                order.pending_offer_card.clone(), order.outstanding_pickups(),
            )
            .await?;

        if offered.is_empty() {
            // Not fatal: this converges with the ordinary "offered but nobody
            // accepted" case, and the recovery sweep's no-courier timeout voids
            // either one the same way.
            tracing::warn!(%order_id, "payment authorized but no courier could be offered");
        } else {
            order.courier_task_id = offered.first().copied();
            if let Err(e) = order.courier_offered() {
                tracing::error!(err = %e, %order_id, "could not mark the order awaiting a courier");
            }
        }
        offered
    } else {
        tracing::info!(%order_id, "dine-in order paid — no courier to offer, telling the kitchen");
        Vec::new()
    };

    orders.save(&order).await?;

    // Now the stores are told, and not before. Until the hold landed, this
    // order was a checkout page the customer might still abandon; a kitchen
    // told to start cooking then would be cooking for nothing.
    //
    // Reached only on the first delivery of this event — an order already past
    // `Placed` returned above — so a redelivery does not re-notify a store that
    // is already cooking.
    for leg in &order.legs {
        if let Err(err) = vendor_events.leg_received(&super::LegRef::of(leg)).await {
            tracing::warn!(err = %err, %order_id, vendor_id = %leg.vendor_id,
                "vendor.leg.received publish failed — the queue is still correct");
        }
    }

    let e = TelemetryEvent::new(
        tenant_id, order_id, event_type::PAYMENT_AUTHORIZED, None, None,
        serde_json::json!({ "intent_id": intent_id, "offered_to": offered.len() }),
    );
    if let Err(err) = telemetry.append(&e).await {
        tracing::error!(err = %err, %order_id, "payment-authorized telemetry failed");
    }

    Ok(())
}

/// The order ended before its hold landed: release it.
async fn release_ended(
    mut order: Order,
    intent_id: Uuid,
    orders: &Arc<dyn OrderRepository>,
    telemetry: &Arc<dyn TelemetryRepository>,
    payments: &Arc<dyn OrderPayments>,
) -> anyhow::Result<()> {
    match order.payment_status {
        // Recorded before the release, so the sweep can find it if that fails.
        PaymentStatus::Pending => {
            order.payment_authorized(intent_id).map_err(|e| anyhow::anyhow!("{e}"))?;
            orders.save(&order).await?;
        }
        PaymentStatus::Authorized => {}
        status => {
            tracing::info!(order_id = %order.id, ?status,
                "authorization for an ended order whose payment already resolved");
            return Ok(());
        }
    }

    settle_payment(
        &mut order, &**payments, &**telemetry, RefundPolicy::default(),
        "order_ended_before_authorization",
    ).await?;
    orders.save(&order).await
}

/// The hold never landed (declined) or expired unused — cancel the order.
/// Idempotent: an order whose payment already resolved (captured, voided, or
/// already failed by an earlier delivery of this same event) is a no-op.
async fn handle_failed(
    tenant_id: Uuid,
    order_id: Uuid,
    reason: &str,
    orders: &Arc<dyn OrderRepository>,
    telemetry: &Arc<dyn TelemetryRepository>,
) -> anyhow::Result<()> {
    let Some(mut order) = orders.find_by_id(tenant_id, order_id).await? else {
        tracing::warn!(%order_id, "payment.intent.failed for an unknown order");
        return Ok(());
    };

    // `services/payments`' own `sweep_expired` never expires an intent past
    // `authorized` (see its `list_expired` query), so in practice this only
    // ever fires against `Pending` — the `Authorized` arm here is defensive,
    // not an expected path. Anything already `Captured`/`Voided`/`Failed`
    // must never be re-cancelled off a stale or duplicate event.
    if !matches!(order.payment_status, PaymentStatus::Pending | PaymentStatus::Authorized) {
        tracing::info!(%order_id, status = ?order.payment_status,
            "payment.intent.failed — payment already resolved, idempotent skip");
        return Ok(());
    }

    order.payment_failed().map_err(|e| anyhow::anyhow!("{e}"))?;
    if let Err(e) = order.cancel() {
        // Only reachable if the order somehow reached `Delivered` while
        // payment was still `Pending`/`Authorized` — cannot happen on this
        // rail (capture always precedes `Collecting`), but cancellation
        // failing must not stop the payment_status write below.
        tracing::warn!(err = %e, %order_id, "could not cancel order after payment failure");
    }
    orders.save(&order).await?;

    let e = TelemetryEvent::new(
        tenant_id, order_id, event_type::ORDER_CANCELLED, None, None,
        serde_json::json!({ "reason": reason }),
    );
    if let Err(err) = telemetry.append(&e).await {
        tracing::error!(err = %err, %order_id, "cancellation telemetry failed");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::domain::entities::{PaymentMethod, VendorLeg};

    #[derive(Default)]
    struct Payments { voids: Mutex<Vec<Uuid>>, fails: std::sync::atomic::AtomicBool }
    #[async_trait::async_trait]
    impl OrderPayments for Payments {
        async fn authorize(&self, _: Uuid, _: Uuid, _: i64, _: &str, _: &str)
            -> anyhow::Result<crate::application::services::order_payments::AuthorizedIntent> { unreachable!() }
        async fn capture(&self, _: Uuid, _: Option<i64>) -> anyhow::Result<()> { unreachable!() }
        async fn void(&self, intent_id: Uuid) -> anyhow::Result<()> {
            if self.fails.load(std::sync::atomic::Ordering::SeqCst) { anyhow::bail!("payments unreachable") }
            self.voids.lock().unwrap().push(intent_id);
            Ok(())
        }
        async fn refund(&self, _: Uuid, _: Option<i64>, _: &str) -> anyhow::Result<()> { unreachable!() }
    }

    fn no_payments() -> Arc<dyn OrderPayments> {
        Arc::new(Payments::default())
    }

    /// Delivers `payment.intent.authorized` for `order` `times` times.
    async fn authorize_ended(order: Order, payments: Arc<Payments>, times: usize)
        -> (Vec<anyhow::Result<()>>, Order, usize, Uuid) {
        let (order_id, intent) = (order.id, Uuid::new_v4());
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let telemetry: Arc<dyn TelemetryRepository> = Arc::new(Telemetry::default());
        let dispatch = Arc::new(Dispatch::default());
        let dispatch_trait: Arc<dyn CourierDispatch> = dispatch.clone();
        let vendor_events: Arc<dyn super::super::VendorLegEvents> =
            Arc::new(super::super::NoopVendorLegEvents);
        let payments: Arc<dyn OrderPayments> = payments;
        let mut results = Vec::new();
        for _ in 0..times {
            results.push(handle(
                topics::PAYMENT_INTENT_AUTHORIZED, authorized_event(order_id, intent),
                &orders, &telemetry, &dispatch_trait, &vendor_events, &noop_events(), &payments,
            ).await);
        }
        let saved = orders.find_by_id(TENANT, order_id).await.unwrap().unwrap();
        let offers = dispatch.calls.lock().unwrap().len();
        (results, saved, offers, intent)
    }

    #[tokio::test]
    async fn a_hold_that_lands_on_an_ended_order_is_released_once() {
        let mut cancelled = online_order();
        cancelled.cancel().unwrap();
        let mut failed = online_order();
        failed.fail("no vendor").unwrap();
        let mut table = online_order().for_dine_in();
        table.cancel().unwrap();

        for order in [cancelled, failed, table] {
            let status = order.status;
            let payments = Arc::new(Payments::default());
            let (results, saved, offers, intent) = authorize_ended(order, payments.clone(), 2).await;

            assert!(results.iter().all(Result::is_ok), "{results:?}");
            assert_eq!(payments.voids.lock().unwrap().as_slice(), &[intent]);
            assert_eq!((saved.status, saved.payment_status), (status, PaymentStatus::Voided));
            assert_eq!(offers, 0);
        }
    }

    #[tokio::test]
    async fn a_failed_release_is_recorded_for_the_sweep() {
        let mut order = online_order();
        order.cancel().unwrap();
        let payments = Arc::new(Payments::default());
        payments.fails.store(true, std::sync::atomic::Ordering::SeqCst);

        let (results, saved, _, intent) = authorize_ended(order, payments, 1).await;

        assert!(results[0].is_err());
        assert_eq!(saved.payment_status, PaymentStatus::Authorized);
        assert_eq!(saved.payment_intent_id, Some(intent));
    }

    fn noop_events() -> Arc<dyn super::super::OrderEvents> {
        Arc::new(super::super::NoopOrderEvents)
    }

    /// Counts `order.refunded` publishes.
    #[derive(Default)]
    struct RefundedEvents(Mutex<u32>);
    #[async_trait::async_trait]
    impl super::super::OrderEvents for RefundedEvents {
        async fn order_placed(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_delivered(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_cancelled(&self, _o: &Order, _r: &str) -> anyhow::Result<()> { Ok(()) }
        async fn order_failed(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_refunded(&self, _o: &Order) -> anyhow::Result<()> {
            *self.0.lock().unwrap() += 1;
            Ok(())
        }
        async fn basket_proposed(&self, _: Uuid, _: Uuid, _: Uuid, _: usize) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_leg_picked_up(&self, _: Uuid, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_payout_accrued(&self, _: Uuid, _: Uuid, _: &str, _: i64) -> anyhow::Result<()> { Ok(()) }
    }

    #[derive(Default)]
    struct Orders(Mutex<Vec<Order>>);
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
        async fn find_by_id(&self, _t: Uuid, id: Uuid) -> anyhow::Result<Option<Order>> {
            Ok(self.0.lock().unwrap().iter().find(|o| o.id == id).cloned())
        }
        async fn find_awaiting_courier(&self) -> anyhow::Result<Vec<Order>> { Ok(vec![]) }
        async fn mark_escalated(&self, _: Uuid, _: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn list_escalated(&self, _: Uuid) -> anyhow::Result<Vec<crate::domain::repositories::EscalatedOrder>> { Ok(vec![]) }
        async fn list_summaries_for_customer(&self, _t: Uuid, _c: Uuid, _l: i64)
            -> anyhow::Result<Vec<crate::domain::repositories::OrderSummary>> { Ok(vec![]) }
    }

    #[derive(Default)]
    struct Telemetry(Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl TelemetryRepository for Telemetry {
        async fn append(&self, e: &TelemetryEvent) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(e.event_type.clone());
            Ok(())
        }
        async fn timeline(&self, _t: Uuid, _o: Uuid) -> anyhow::Result<Vec<TelemetryEvent>> { Ok(vec![]) }
    }

    #[derive(Default)]
    struct Dispatch {
        calls: Mutex<Vec<i64>>, // cod_amount_cents per call
        refs: Mutex<Vec<Vec<Uuid>>>,
        respond_empty: bool,
    }
    #[async_trait::async_trait]
    impl CourierDispatch for Dispatch {
        #[allow(clippy::too_many_arguments)]
        async fn offer(
            &self, _t: Uuid, _o: Uuid, _lat: f64, _lng: f64, _r: f64,
            _trip: i64, _tip: i64, cod: i64, _card: Option<serde_json::Value>, refs: Vec<Uuid>
        ) -> anyhow::Result<Vec<Uuid>> {
            self.refs.lock().unwrap().push(refs);
            self.calls.lock().unwrap().push(cod);
            if self.respond_empty { Ok(vec![]) } else { Ok(vec![Uuid::new_v4()]) }
        }
    }

    const TENANT: Uuid = Uuid::from_u128(1);

    fn online_order() -> Order {
        let leg = VendorLeg::settle(TENANT, Uuid::new_v4(), 34_000, 1500);
        let order = Order::place(
            TENANT, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![leg], 7_900, 4_000, 5_800, 14.5995, 120.9842,
        );
        let prepaid = order.grand_total_cents;
        order
            .with_payment(PaymentMethod::Online, prepaid)
            .with_pending_offer_card(Some(serde_json::json!({"v": 1})))
    }

    fn authorized_event(order_id: Uuid, intent_id: Uuid) -> serde_json::Value {
        serde_json::to_value(Event::new(
            "logisticos/payments",
            "payment.intent.authorized",
            TENANT,
            PaymentIntentAuthorized {
                intent_id,
                purpose: "omnideliv_order".into(),
                reference_type: "order".into(),
                reference_id: order_id,
                amount_cents: 45_900,
                currency: "AED".into(),
            },
        )).unwrap()
    }

    fn failed_event(order_id: Uuid, reason: &str) -> serde_json::Value {
        serde_json::to_value(Event::new(
            "logisticos/payments",
            "payment.intent.failed",
            TENANT,
            PaymentIntentFailed {
                intent_id: Uuid::new_v4(),
                purpose: "omnideliv_order".into(),
                reference_type: "order".into(),
                reference_id: order_id,
                reason: reason.to_string(),
            },
        )).unwrap()
    }

    /// The moment this whole consumer exists for: authorization landing is
    /// what finally offers the job to couriers.
    #[tokio::test]
    async fn authorized_offers_the_courier_and_marks_the_order_awaiting_one() {
        let order = online_order();
        let order_id = order.id;
        let vendor_id = order.legs[0].vendor_id;
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let telemetry: Arc<dyn TelemetryRepository> = Arc::new(Telemetry::default());
        let dispatch = Arc::new(Dispatch::default());
        let dispatch_trait: Arc<dyn CourierDispatch> = dispatch.clone();
        // These assert on the order, the offer and the telemetry. What a
        // store was told is asserted in vendor_events' own tests.
        let vendor_events: Arc<dyn super::super::VendorLegEvents> =
            Arc::new(super::super::NoopVendorLegEvents);

        let intent = Uuid::new_v4();
        handle(topics::PAYMENT_INTENT_AUTHORIZED, authorized_event(order_id, intent),
               &orders, &telemetry, &dispatch_trait, &vendor_events, &noop_events(), &no_payments()).await.unwrap();

        assert_eq!(dispatch.calls.lock().unwrap().len(), 1, "the courier must be offered exactly once");
        assert_eq!(dispatch.refs.lock().unwrap().as_slice(), &[vec![vendor_id]]);
        let saved = orders.find_by_id(TENANT, order_id).await.unwrap().unwrap();
        assert_eq!(saved.payment_status, PaymentStatus::Authorized);
        assert_eq!(saved.payment_intent_id, Some(intent));
        assert_eq!(saved.status, OrderStatus::AwaitingCourier);
    }

    /// Kafka redelivers at least once — a second authorized event for an
    /// order already offered must not re-offer it.
    #[tokio::test]
    async fn a_redelivered_authorization_does_not_re_offer() {
        let order = online_order();
        let order_id = order.id;
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let telemetry: Arc<dyn TelemetryRepository> = Arc::new(Telemetry::default());
        let dispatch = Arc::new(Dispatch::default());
        let dispatch_trait: Arc<dyn CourierDispatch> = dispatch.clone();
        // These assert on the order, the offer and the telemetry. What a
        // store was told is asserted in vendor_events' own tests.
        let vendor_events: Arc<dyn super::super::VendorLegEvents> =
            Arc::new(super::super::NoopVendorLegEvents);

        let intent = Uuid::new_v4();
        handle(topics::PAYMENT_INTENT_AUTHORIZED, authorized_event(order_id, intent),
               &orders, &telemetry, &dispatch_trait, &vendor_events, &noop_events(), &no_payments()).await.unwrap();
        handle(topics::PAYMENT_INTENT_AUTHORIZED, authorized_event(order_id, intent),
               &orders, &telemetry, &dispatch_trait, &vendor_events, &noop_events(), &no_payments()).await.unwrap();

        assert_eq!(dispatch.calls.lock().unwrap().len(), 1, "a redelivery must not offer a second time");
    }

    /// A failed/expired payment must cancel the order and must never reach
    /// the dispatcher.
    #[tokio::test]
    async fn failed_cancels_the_order_without_ever_offering_a_courier() {
        let order = online_order();
        let order_id = order.id;
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let telemetry: Arc<dyn TelemetryRepository> = Arc::new(Telemetry::default());
        let dispatch = Arc::new(Dispatch::default());
        let dispatch_trait: Arc<dyn CourierDispatch> = dispatch.clone();
        // These assert on the order, the offer and the telemetry. What a
        // store was told is asserted in vendor_events' own tests.
        let vendor_events: Arc<dyn super::super::VendorLegEvents> =
            Arc::new(super::super::NoopVendorLegEvents);

        handle(topics::PAYMENT_INTENT_FAILED, failed_event(order_id, "card_declined"),
               &orders, &telemetry, &dispatch_trait, &vendor_events, &noop_events(), &no_payments()).await.unwrap();

        assert!(dispatch.calls.lock().unwrap().is_empty(), "a failed payment must never offer a courier");
        let saved = orders.find_by_id(TENANT, order_id).await.unwrap().unwrap();
        assert_eq!(saved.status, OrderStatus::Cancelled);
        assert_eq!(saved.payment_status, PaymentStatus::Failed);
    }

    /// Events for a purpose OmniDeliv never mints (order-intake's
    /// `shipping_fee`, sharing the same topic) must be silently ignored.
    #[tokio::test]
    async fn a_different_purpose_is_not_omnideliv_business() {
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders::default());
        let telemetry: Arc<dyn TelemetryRepository> = Arc::new(Telemetry::default());
        let dispatch = Arc::new(Dispatch::default());
        let dispatch_trait: Arc<dyn CourierDispatch> = dispatch.clone();
        // These assert on the order, the offer and the telemetry. What a
        // store was told is asserted in vendor_events' own tests.
        let vendor_events: Arc<dyn super::super::VendorLegEvents> =
            Arc::new(super::super::NoopVendorLegEvents);

        let evt = serde_json::to_value(Event::new(
            "logisticos/payments", "payment.intent.authorized", TENANT,
            PaymentIntentAuthorized {
                intent_id: Uuid::new_v4(), purpose: "shipping_fee".into(),
                reference_type: "shipment".into(), reference_id: Uuid::new_v4(),
                amount_cents: 1_000, currency: "AED".into(),
            },
        )).unwrap();

        handle(topics::PAYMENT_INTENT_AUTHORIZED, evt, &orders, &telemetry, &dispatch_trait, &vendor_events, &noop_events(), &no_payments())
            .await.unwrap();

        assert!(dispatch.calls.lock().unwrap().is_empty());
    }

    // ── payment.intent.refunded ──────────────────────────────────────────────

    /// A failed order whose refund has been asked of payments.
    fn refund_pending_order() -> (Order, Uuid) {
        let mut order = online_order();
        let intent = Uuid::new_v4();
        order.payment_authorized(intent).unwrap();
        order.courier_claimed(Uuid::new_v4(), None).unwrap();
        order.payment_captured().unwrap();
        order.fail("customer_unreachable").unwrap();
        order.payment_refund_requested().unwrap();
        (order, intent)
    }

    fn refunded_event(order_id: Uuid, intent_id: Uuid, purpose: &str, cents: i64) -> serde_json::Value {
        serde_json::to_value(Event::new(
            "logisticos/payments", "payment.intent.refunded", TENANT,
            PaymentIntentRefunded {
                intent_id, tenant_id: TENANT, purpose: purpose.into(),
                reference_type: "order".into(), reference_id: order_id,
                refunded_cents: cents, total_refunded_cents: cents,
                currency: "AED".into(), gateway_ref: Some("ni-1".into()),
            },
        )).unwrap()
    }

    async fn deliver_refunded(
        orders: &Arc<dyn OrderRepository>, events: &Arc<dyn super::super::OrderEvents>, evt: serde_json::Value,
    ) {
        let telemetry: Arc<dyn TelemetryRepository> = Arc::new(Telemetry::default());
        let dispatch: Arc<dyn CourierDispatch> = Arc::new(Dispatch::default());
        let vendor_events: Arc<dyn super::super::VendorLegEvents> = Arc::new(super::super::NoopVendorLegEvents);
        handle(topics::PAYMENT_INTENT_REFUNDED, evt, orders, &telemetry, &dispatch, &vendor_events, events, &no_payments())
            .await.unwrap();
    }

    #[tokio::test]
    async fn refunded_completes_a_pending_refund_records_the_amount_and_tells_the_customer() {
        let (order, intent) = refund_pending_order();
        let order_id = order.id;
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let rec = Arc::new(RefundedEvents::default());
        let events: Arc<dyn super::super::OrderEvents> = rec.clone();

        deliver_refunded(&orders, &events, refunded_event(order_id, intent, "omnideliv_order", 45_900)).await;

        let saved = orders.find_by_id(TENANT, order_id).await.unwrap().unwrap();
        assert_eq!(saved.payment_status, PaymentStatus::Refunded);
        assert_eq!(saved.refunded_cents, Some(45_900));
        assert_eq!(saved.status, OrderStatus::Failed, "the order itself stays failed");
        assert_eq!(*rec.0.lock().unwrap(), 1);
    }

    /// Payments re-publishes this event whenever a refund request repeats, so a
    /// duplicate is normal. The customer must hear about it once.
    #[tokio::test]
    async fn a_duplicate_refunded_event_does_not_notify_twice() {
        let (order, intent) = refund_pending_order();
        let order_id = order.id;
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let rec = Arc::new(RefundedEvents::default());
        let events: Arc<dyn super::super::OrderEvents> = rec.clone();

        let evt = refunded_event(order_id, intent, "omnideliv_order", 45_900);
        deliver_refunded(&orders, &events, evt.clone()).await;
        deliver_refunded(&orders, &events, evt).await;

        assert_eq!(*rec.0.lock().unwrap(), 1);
        let saved = orders.find_by_id(TENANT, order_id).await.unwrap().unwrap();
        assert_eq!(saved.refunded_cents, Some(45_900));
    }

    /// The event can overtake our own save of `RefundPending`.
    #[tokio::test]
    async fn refunded_is_accepted_for_an_order_still_marked_captured() {
        let (mut order, intent) = refund_pending_order();
        order.payment_status = PaymentStatus::Captured;
        let order_id = order.id;
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let events = noop_events();

        deliver_refunded(&orders, &events, refunded_event(order_id, intent, "omnideliv_order", 1_000)).await;

        let saved = orders.find_by_id(TENANT, order_id).await.unwrap().unwrap();
        assert_eq!(saved.payment_status, PaymentStatus::Refunded);
    }

    #[tokio::test]
    async fn another_purposes_refund_is_not_ours() {
        let (order, intent) = refund_pending_order();
        let order_id = order.id;
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let events = noop_events();

        deliver_refunded(&orders, &events, refunded_event(order_id, intent, "shipping_fee", 1_000)).await;

        let saved = orders.find_by_id(TENANT, order_id).await.unwrap().unwrap();
        assert_eq!(saved.payment_status, PaymentStatus::RefundPending);
    }

    #[tokio::test]
    async fn a_refund_of_a_different_intent_does_not_settle_this_order() {
        let (order, _intent) = refund_pending_order();
        let order_id = order.id;
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let events = noop_events();

        deliver_refunded(&orders, &events, refunded_event(order_id, Uuid::new_v4(), "omnideliv_order", 1_000)).await;

        let saved = orders.find_by_id(TENANT, order_id).await.unwrap().unwrap();
        assert_eq!(saved.payment_status, PaymentStatus::RefundPending);
    }

    /// A refund event for an order that never took payment is dropped, not an
    /// error: erroring would redeliver a message that can never succeed.
    #[tokio::test]
    async fn a_refund_for_an_order_that_was_never_captured_is_ignored() {
        let mut order = online_order();
        let intent = Uuid::new_v4();
        order.payment_authorized(intent).unwrap();
        let order_id = order.id;
        let orders: Arc<dyn OrderRepository> = Arc::new(Orders(Mutex::new(vec![order])));
        let events = noop_events();

        deliver_refunded(&orders, &events, refunded_event(order_id, intent, "omnideliv_order", 1_000)).await;

        let saved = orders.find_by_id(TENANT, order_id).await.unwrap().unwrap();
        assert_eq!(saved.payment_status, PaymentStatus::Authorized);
    }
}
