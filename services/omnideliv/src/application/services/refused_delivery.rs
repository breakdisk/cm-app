//! A delivery order that every restaurant refused.
//!
//! Dine-in already handles this case: `table_settlement` voids the hold and
//! cancels the table once every stall has said no. Delivery had nothing. The
//! order stayed `placed`, its courier offer stayed live, and an online order
//! was **captured in full** the moment a courier claimed the job, for food
//! nobody was making. Option A of `docs/omnideliv/all-refused-delivery-order.md`
//! is the fix:
//!
//! * online, hold `authorized`: void the hold, cancel the order;
//! * cash on delivery: cancel the order;
//! * either way: withdraw the open courier offers, tell the customer.
//!
//! A courier who has already claimed a cash order is released with it; a
//! claimed card order is left to ops, its money already taken.
//!
//! A mixed basket (some restaurants accepted) is not touched. It keeps today's
//! full capture on claim until partial capture for delivery is decided.
//!
//! ## Where it runs
//!
//! * The vendor reject route, straight after the refusal (fast path).
//! * The recovery sweep, every minute (backstop).
//! * The courier `Assigned` consumer, when a claim lands on an order that was
//!   refused in the meantime: no capture, and the order is cancelled instead.
//!
//! All three converge on `resolve`, which is safe to run any number of times:
//! the gateway void is idempotent and the order write is guarded on the order
//! still being open, so only the call that actually moved it publishes.
//!
//! The customer is told nothing about *why* a restaurant refused. The reason a
//! vendor typed (`rejected_reason`) never leaves the vendor and ops surfaces.

use crate::application::services::offer_withdrawal;
use uuid::Uuid;

use crate::application::services::order_payments::OrderPayments;
use crate::application::services::CourierDispatch;
use crate::domain::entities::telemetry::event_type;
use crate::domain::entities::{
    Fulfilment, Order, OrderStatus, PaymentMethod, PaymentStatus, TelemetryEvent,
};
use crate::domain::repositories::{OrderRepository, TelemetryRepository};
use crate::infrastructure::messaging::OrderEvents;

/// Orders the sweep looks at per tick. Refusals are rare; this only bounds a
/// pathological backlog.
const SWEEP_LIMIT: i64 = 200;

/// The audit reason on `order.cancelled` and the timeline. Not customer copy,
/// and it never carries what a vendor typed.
pub const REASON: &str = "every_restaurant_refused";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedDelivery {
    /// Not a refused delivery order, or nothing this path may do to it.
    Nothing,
    /// Cash on delivery: no money moved, so cancelling is enough.
    Cancel,
    /// Online with the hold still `authorized`: release it, then cancel.
    VoidAndCancel,
}

/// The pure decision, so the money rule is testable without a gateway.
pub fn decide_refused_delivery(order: &Order) -> RefusedDelivery {
    if order.fulfilment != Fulfilment::Delivery {
        return RefusedDelivery::Nothing;
    }
    // A claimed card order has had its money captured: unwinding that is a
    // refund, which is ops' call, not a sweep's. A claimed cash order has taken
    // nothing, so it ends here and the courier is released.
    match order.status {
        OrderStatus::Placed | OrderStatus::AwaitingCourier => {}
        OrderStatus::Collecting if order.payment_method == PaymentMethod::Cod => {}
        _ => return RefusedDelivery::Nothing,
    }
    if !order.every_leg_declined() {
        return RefusedDelivery::Nothing;
    }
    match (order.payment_method, order.payment_status) {
        (PaymentMethod::Cod, _) => RefusedDelivery::Cancel,
        (PaymentMethod::Online, PaymentStatus::Authorized) => RefusedDelivery::VoidAndCancel,
        // `pending`: the card page is still open and no kitchen was told yet,
        // so nothing could have refused through the normal path; payments'
        // own expiry cancels it. Anything else is already resolved.
        (PaymentMethod::Online, _) => RefusedDelivery::Nothing,
    }
}

/// What `resolve` needs. Borrowed, so each caller passes the handles it
/// already holds and none has to be rebuilt around a new service.
pub struct Deps<'a> {
    pub orders:    &'a dyn OrderRepository,
    pub payments:  &'a dyn OrderPayments,
    pub events:    &'a dyn OrderEvents,
    pub telemetry: &'a dyn TelemetryRepository,
    /// Withdraws the offers and releases a courier who claimed. `None` only
    /// where a caller has no dispatch handle.
    pub dispatch:  Option<&'a dyn CourierDispatch>,
}

/// Cancels `order` (voiding its hold first, if it has one) when every
/// restaurant refused. Returns whether this call cancelled it.
///
/// An error means nothing was cancelled by this call and the caller (or the
/// next sweep) may simply try again. A failed void leaves the hold in place,
/// which is the safe direction: the customer was never charged.
pub async fn resolve(deps: &Deps<'_>, order: &Order) -> anyhow::Result<bool> {
    let decision = decide_refused_delivery(order);
    let voided = match decision {
        RefusedDelivery::Nothing => return Ok(false),
        RefusedDelivery::Cancel => false,
        RefusedDelivery::VoidAndCancel => {
            let Some(intent_id) = order.payment_intent_id else {
                anyhow::bail!("order {} is authorized with no payment_intent_id — cannot void", order.id);
            };
            deps.payments.void(intent_id).await?;
            true
        }
    };

    let moved = deps.orders.cancel_refused_delivery(order.tenant_id, order.id, voided).await?;
    if !moved {
        // Someone else got there first: another resolver, ops, or a courier
        // claim. Whatever the order is now, this call did not make it so.
        return Ok(false);
    }

    tracing::warn!(order_id = %order.id, voided, "every restaurant refused — order cancelled");

    if let Some(dispatch) = deps.dispatch {
        // Releases a courier who already claimed, too. One who claims before
        // this lands is handled by the `Assigned` arm.
        offer_withdrawal::withdraw_or_queue(deps.orders, dispatch, order.tenant_id, order.id).await;
    }

    // The stored row is cancelled; the copy we publish should say so.
    let mut cancelled = order.clone();
    cancelled.status = OrderStatus::Cancelled;
    if voided {
        cancelled.payment_status = PaymentStatus::Voided;
    }
    if let Err(e) = deps.events.order_cancelled(&cancelled, REASON).await {
        tracing::error!(order_id = %order.id, err = %e, "order.cancelled publish failed");
    }

    if voided {
        append(deps, order, event_type::PAYMENT_VOIDED, serde_json::json!({ "reason": REASON })).await;
    }
    append(deps, order, event_type::ORDER_CANCELLED, serde_json::json!({ "reason": REASON })).await;
    Ok(true)
}

/// Loads the order and resolves it. For callers holding only ids.
pub async fn resolve_by_id(deps: &Deps<'_>, tenant_id: Uuid, order_id: Uuid) -> anyhow::Result<bool> {
    match deps.orders.find_by_id(tenant_id, order_id).await? {
        Some(order) => resolve(deps, &order).await,
        None => Ok(false),
    }
}

/// One pass over every refused delivery order. Errors are logged per order;
/// one bad order must not stop the rest. Returns how many were cancelled.
pub async fn sweep(deps: &Deps<'_>) -> anyhow::Result<usize> {
    let mut cancelled = 0;
    for (tenant_id, order_id) in deps.orders.find_delivery_all_refused(SWEEP_LIMIT).await? {
        match resolve_by_id(deps, tenant_id, order_id).await {
            Ok(true) => cancelled += 1,
            Ok(false) => {}
            Err(e) => tracing::error!(%order_id, err = %e,
                "refused delivery order not resolved — the next sweep retries"),
        }
    }
    Ok(cancelled)
}

/// Best-effort: a lost timeline row must not undo a cancel that happened.
async fn append(deps: &Deps<'_>, order: &Order, kind: &str, payload: serde_json::Value) {
    let e = TelemetryEvent::new(order.tenant_id, order.id, kind, None, None, payload);
    if let Err(err) = deps.telemetry.append(&e).await {
        tracing::error!(order_id = %order.id, err = %err, event_type = kind, "telemetry append failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::application::services::order_payments::AuthorizedIntent;
    use crate::domain::entities::{LegStatus, VendorLeg};

    // ── fixtures ────────────────────────────────────────────────────────────

    fn leg(subtotal: i64) -> VendorLeg {
        VendorLeg::settle(Uuid::new_v4(), Uuid::new_v4(), subtotal, 1500)
    }

    fn delivery(n_legs: usize, method: PaymentMethod) -> Order {
        let legs = (0..n_legs).map(|_| leg(10_000)).collect();
        let mut o = Order::place(
            Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            legs, 4_900, 0, 4_000, 14.6, 121.0,
        );
        if method == PaymentMethod::Online {
            let total = o.grand_total_cents;
            o = o.with_payment(PaymentMethod::Online, total);
            o.payment_authorized(Uuid::new_v4()).expect("pending -> authorized");
        }
        o
    }

    fn refuse_all(o: &mut Order) {
        for l in &mut o.legs {
            l.status = LegStatus::Rejected;
        }
    }

    // ── fakes ───────────────────────────────────────────────────────────────

    #[derive(Default)]
    struct Orders {
        order:     Mutex<Option<Order>>,
        cancelled: Mutex<Vec<bool>>,
        /// Another writer moved the order between our load and our write.
        lose_race: Mutex<bool>,
    }
    #[async_trait::async_trait]
    impl OrderRepository for Orders {
        async fn save(&self, _o: &Order) -> anyhow::Result<()> {
            panic!("the refusal path must never write a whole order")
        }
        async fn find_by_id(&self, _t: Uuid, _id: Uuid) -> anyhow::Result<Option<Order>> {
            Ok(self.order.lock().unwrap().clone())
        }
        async fn find_awaiting_courier(&self) -> anyhow::Result<Vec<Order>> { Ok(vec![]) }
        async fn list_summaries_for_customer(
            &self, _t: Uuid, _c: Uuid, _l: i64,
        ) -> anyhow::Result<Vec<crate::domain::repositories::OrderSummary>> { Ok(vec![]) }
        async fn mark_escalated(&self, _t: Uuid, _id: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn list_escalated(
            &self, _t: Uuid,
        ) -> anyhow::Result<Vec<crate::domain::repositories::EscalatedOrder>> { Ok(vec![]) }
        async fn find_delivery_all_refused(&self, _l: i64) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
            Ok(self.order.lock().unwrap().iter()
                .filter(|o| decide_refused_delivery(o) != RefusedDelivery::Nothing)
                .map(|o| (o.tenant_id, o.id)).collect())
        }
        async fn cancel_refused_delivery(
            &self, _t: Uuid, _id: Uuid, voided: bool,
        ) -> anyhow::Result<bool> {
            if *self.lose_race.lock().unwrap() {
                return Ok(false);
            }
            // Mirrors the guarded UPDATE.
            let mut guard = self.order.lock().unwrap();
            let o = guard.as_mut().expect("order");
            let claimed_cash = o.status == OrderStatus::Collecting
                && o.payment_method == PaymentMethod::Cod;
            if !matches!(o.status, OrderStatus::Placed | OrderStatus::AwaitingCourier) && !claimed_cash {
                return Ok(false);
            }
            if voided && o.payment_status != PaymentStatus::Authorized {
                return Ok(false);
            }
            o.status = OrderStatus::Cancelled;
            if voided {
                o.payment_status = PaymentStatus::Voided;
            }
            self.cancelled.lock().unwrap().push(voided);
            Ok(true)
        }
    }

    #[derive(Default)]
    struct Payments {
        voids:    Mutex<usize>,
        captures: Mutex<usize>,
        fail_void: Mutex<bool>,
    }
    #[async_trait::async_trait]
    impl OrderPayments for Payments {
        async fn authorize(
            &self, _t: Uuid, _o: Uuid, _a: i64, _c: &str, _r: &str,
        ) -> anyhow::Result<AuthorizedIntent> {
            unreachable!("never opens a hold")
        }
        async fn capture(&self, _i: Uuid, _a: Option<i64>) -> anyhow::Result<()> {
            *self.captures.lock().unwrap() += 1;
            Ok(())
        }
        async fn void(&self, _i: Uuid) -> anyhow::Result<()> {
            if *self.fail_void.lock().unwrap() {
                anyhow::bail!("gateway down");
            }
            *self.voids.lock().unwrap() += 1;
            Ok(())
        }
        async fn refund(&self, _i: Uuid, _a: Option<i64>, _r: &str) -> anyhow::Result<()> {
            unreachable!("never refunds")
        }
    }

    #[derive(Default)]
    struct Events(Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl OrderEvents for Events {
        async fn order_placed(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_delivered(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_cancelled(&self, _o: &Order, r: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(r.to_string());
            Ok(())
        }
        async fn order_failed(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_refunded(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn basket_proposed(&self, _: Uuid, _: Uuid, _: Uuid, _: usize) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_leg_picked_up(&self, _: Uuid, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_payout_accrued(&self, _: Uuid, _: Uuid, _: &str, _: i64) -> anyhow::Result<()> { Ok(()) }
    }

    #[derive(Default)]
    struct Timeline(Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl TelemetryRepository for Timeline {
        async fn append(&self, e: &TelemetryEvent) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(e.event_type.clone());
            Ok(())
        }
        async fn timeline(&self, _t: Uuid, _o: Uuid) -> anyhow::Result<Vec<TelemetryEvent>> {
            Ok(vec![])
        }
    }

    #[derive(Default)]
    struct Dispatch(Mutex<Vec<Uuid>>);
    #[async_trait::async_trait]
    impl CourierDispatch for Dispatch {
        async fn offer(
            &self, _t: Uuid, _o: Uuid, _la: f64, _ln: f64, _r: f64, _tr: i64, _ti: i64,
            _c: i64, _card: Option<serde_json::Value>, _refs: Vec<Uuid>
        ) -> anyhow::Result<Vec<Uuid>> {
            unreachable!("never offers")
        }
        async fn withdraw(&self, _t: Uuid, order_id: Uuid) -> anyhow::Result<u64> {
            self.0.lock().unwrap().push(order_id);
            Ok(3)
        }
    }

    #[derive(Default)]
    struct Rig {
        orders: Orders, payments: Payments, events: Events, timeline: Timeline, dispatch: Dispatch,
    }
    impl Rig {
        fn with(order: Order) -> Self {
            let r = Rig::default();
            *r.orders.order.lock().unwrap() = Some(order);
            r
        }
        fn deps(&self) -> Deps<'_> {
            Deps {
                orders: &self.orders, payments: &self.payments, events: &self.events,
                telemetry: &self.timeline, dispatch: Some(&self.dispatch),
            }
        }
        fn order(&self) -> Order { self.orders.order.lock().unwrap().clone().expect("order") }
    }

    // ── the pure decision ───────────────────────────────────────────────────

    #[test]
    fn a_cash_order_every_restaurant_refused_is_cancelled() {
        let mut o = delivery(2, PaymentMethod::Cod);
        refuse_all(&mut o);
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::Cancel);
    }

    #[test]
    fn an_online_order_every_restaurant_refused_is_voided_and_cancelled() {
        let mut o = delivery(1, PaymentMethod::Online);
        refuse_all(&mut o);
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::VoidAndCancel);
    }

    #[test]
    fn a_failed_leg_counts_as_declined() {
        let mut o = delivery(2, PaymentMethod::Cod);
        o.legs[0].status = LegStatus::Rejected;
        o.legs[1].status = LegStatus::Failed;
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::Cancel);
    }

    #[test]
    fn a_mixed_basket_is_left_alone() {
        let mut o = delivery(2, PaymentMethod::Online);
        o.legs[0].status = LegStatus::Rejected;
        o.legs[1].status = LegStatus::Accepted;
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::Nothing);
    }

    #[test]
    fn a_restaurant_that_has_not_answered_yet_keeps_the_order_open() {
        let mut o = delivery(2, PaymentMethod::Cod);
        o.legs[0].status = LegStatus::Rejected;
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::Nothing);
    }

    #[test]
    fn an_order_with_no_legs_was_never_refused() {
        let o = delivery(0, PaymentMethod::Cod);
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::Nothing);
    }

    #[test]
    fn an_unpaid_online_order_is_left_to_payments_expiry() {
        let legs = vec![leg(10_000)];
        let mut o = Order::place(
            Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            legs, 4_900, 0, 4_000, 14.6, 121.0,
        );
        let total = o.grand_total_cents;
        o = o.with_payment(PaymentMethod::Online, total);
        refuse_all(&mut o);
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::Nothing);
    }

    #[test]
    fn a_claimed_cash_order_every_store_refused_is_cancelled() {
        let mut o = delivery(1, PaymentMethod::Cod);
        refuse_all(&mut o);
        o.status = OrderStatus::Collecting;
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::Cancel);
    }

    /// Money was taken at the claim: unwinding it stays with ops.
    #[test]
    fn a_claimed_card_order_is_ops_business() {
        let mut o = delivery(1, PaymentMethod::Online);
        o.payment_captured().unwrap();
        refuse_all(&mut o);
        o.status = OrderStatus::Collecting;
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::Nothing);
    }

    #[tokio::test]
    async fn a_claimed_cash_order_is_cancelled_withdrawn_and_announced_once() {
        let mut o = delivery(2, PaymentMethod::Cod);
        refuse_all(&mut o);
        o.status = OrderStatus::Collecting;
        let rig = Rig::with(o.clone());

        assert!(resolve_by_id(&rig.deps(), o.tenant_id, o.id).await.unwrap());
        assert!(!resolve_by_id(&rig.deps(), o.tenant_id, o.id).await.unwrap());

        assert_eq!(rig.order().status, OrderStatus::Cancelled);
        assert_eq!(rig.dispatch.0.lock().unwrap().as_slice(), &[o.id]);
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &[REASON.to_string()]);
        assert_eq!(*rig.payments.voids.lock().unwrap(), 0);
    }

    #[test]
    fn a_table_is_table_settlements_business() {
        let mut o = delivery(1, PaymentMethod::Cod).for_dine_in();
        refuse_all(&mut o);
        assert_eq!(decide_refused_delivery(&o), RefusedDelivery::Nothing);
    }

    // ── resolve ─────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn an_online_order_is_voided_cancelled_withdrawn_and_announced() {
        let mut o = delivery(2, PaymentMethod::Online);
        refuse_all(&mut o);
        let rig = Rig::with(o.clone());

        assert!(resolve(&rig.deps(), &o).await.unwrap());

        assert_eq!(*rig.payments.voids.lock().unwrap(), 1);
        assert_eq!(*rig.payments.captures.lock().unwrap(), 0, "never charged");
        let saved = rig.order();
        assert_eq!(saved.status, OrderStatus::Cancelled);
        assert_eq!(saved.payment_status, PaymentStatus::Voided);
        assert_eq!(rig.dispatch.0.lock().unwrap().as_slice(), &[o.id]);
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &[REASON.to_string()]);
        assert_eq!(
            rig.timeline.0.lock().unwrap().as_slice(),
            &[event_type::PAYMENT_VOIDED.to_string(), event_type::ORDER_CANCELLED.to_string()],
        );
    }

    #[tokio::test]
    async fn a_cash_order_is_cancelled_without_touching_the_gateway() {
        let mut o = delivery(1, PaymentMethod::Cod);
        refuse_all(&mut o);
        let rig = Rig::with(o.clone());

        assert!(resolve(&rig.deps(), &o).await.unwrap());

        assert_eq!(*rig.payments.voids.lock().unwrap(), 0);
        assert_eq!(rig.order().status, OrderStatus::Cancelled);
        assert_eq!(rig.orders.cancelled.lock().unwrap().as_slice(), &[false]);
        assert_eq!(rig.timeline.0.lock().unwrap().as_slice(), &[event_type::ORDER_CANCELLED.to_string()]);
    }

    #[tokio::test]
    async fn a_failed_void_cancels_nothing_so_the_next_pass_retries() {
        let mut o = delivery(1, PaymentMethod::Online);
        refuse_all(&mut o);
        let rig = Rig::with(o.clone());
        *rig.payments.fail_void.lock().unwrap() = true;

        assert!(resolve(&rig.deps(), &o).await.is_err());

        assert_eq!(rig.order().status, OrderStatus::Placed);
        assert!(rig.events.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn losing_the_race_publishes_nothing() {
        let mut o = delivery(1, PaymentMethod::Cod);
        refuse_all(&mut o);
        let rig = Rig::with(o.clone());
        *rig.orders.lose_race.lock().unwrap() = true;

        assert!(!resolve(&rig.deps(), &o).await.unwrap());

        assert!(rig.events.0.lock().unwrap().is_empty());
        assert!(rig.timeline.0.lock().unwrap().is_empty());
        assert!(rig.dispatch.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn running_twice_cancels_once() {
        let mut o = delivery(1, PaymentMethod::Cod);
        refuse_all(&mut o);
        let rig = Rig::with(o.clone());

        assert!(resolve_by_id(&rig.deps(), o.tenant_id, o.id).await.unwrap());
        assert!(!resolve_by_id(&rig.deps(), o.tenant_id, o.id).await.unwrap());
        assert_eq!(rig.events.0.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_sweep_cancels_what_the_fast_path_missed() {
        let mut o = delivery(2, PaymentMethod::Online);
        refuse_all(&mut o);
        let rig = Rig::with(o);

        assert_eq!(sweep(&rig.deps()).await.unwrap(), 1);
        assert_eq!(rig.order().status, OrderStatus::Cancelled);
        assert_eq!(sweep(&rig.deps()).await.unwrap(), 0, "nothing left on the next tick");
    }

    #[tokio::test]
    async fn the_sweep_leaves_a_mixed_basket_alone() {
        let mut o = delivery(2, PaymentMethod::Online);
        o.legs[0].status = LegStatus::Rejected;
        o.legs[1].status = LegStatus::Accepted;
        let rig = Rig::with(o);

        assert_eq!(sweep(&rig.deps()).await.unwrap(), 0);
        assert_eq!(*rig.payments.voids.lock().unwrap(), 0);
    }
}
