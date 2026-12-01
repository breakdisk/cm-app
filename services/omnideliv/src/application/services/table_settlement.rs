//! Dine-in money: taking the table's payment, and paying the stores for it.
//!
//! The delivery path settles through courier events: capture when a courier
//! claims, credit a store when the courier collects. A table order has no
//! courier, so neither event ever arrives. Before this module a table paid
//! online kept an authorization hold that nothing captured or voided (it simply
//! expired at the gateway: the food was free), and no served leg ever reached a
//! store's ledger, so no commission was recorded either.
//!
//! ## The two rules
//!
//! **Payment follows the acceptance barrier (ADR-0017).** Once every stall at
//! the table has answered, capture what the accepting stalls will make and void
//! the rest. Every stall refused: void the hold and cancel the order. Capturing
//! on acceptance rather than on service mirrors the delivery path, which
//! captures when a courier commits, not when the food arrives.
//!
//! A standalone restaurant has one stall, so it only ever captures in full or
//! voids. A foodcourt where some stalls refused needs a capture *below* the
//! authorization. Network International's handling of that has never been
//! verified on this platform, so it stays behind
//! `Config::dine_in_partial_capture_enabled` and is otherwise left for ops,
//! loudly.
//!
//! **A store is credited when its leg is served, and only once money exists.**
//! Online: only after the capture. Cash: straight away, as a cash-held leg,
//! because the store took the money at the table itself. A credited leg then
//! moves `served -> settled`; that move is what takes it out of the sweep.
//!
//! ## Retries
//!
//! `settle` is safe to run any number of times. The vendor action route calls
//! it straight after a transition, as a fast path; the sweep calls it every
//! minute as the backstop. Capture is idempotent in `services/payments`, the
//! payment write is guarded on the hold still being `authorized`, and a credit
//! is refused for a leg that already has one in any period.

use std::sync::Arc;

use uuid::Uuid;

use crate::application::services::order_payments::OrderPayments;
use crate::domain::entities::{
    current_period, AcceptanceState, Fulfilment, LegStatus, Order, OrderStatus, PaymentMethod,
    PaymentStatus, TelemetryEvent, VendorLedger, VendorLeg,
};
use crate::domain::entities::telemetry::event_type;
use crate::domain::repositories::{
    OrderRepository, TelemetryRepository, VendorLedgerRepository, VendorLegRepository,
};
use crate::domain::repositories::LegTransition;

/// Orders loaded per sweep page.
const SWEEP_PAGE: i64 = 200;

/// What to do with a table's authorization hold right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TablePayment {
    /// Cash, already resolved, or not a dine-in order. Nothing to do.
    Nothing,
    /// At least one stall has not answered yet.
    Wait,
    /// Every stall accepted: take the whole authorization.
    CaptureFull,
    /// Some stalls refused: take only this much (the accepted goods plus tip).
    CapturePartial(i64),
    /// Every stall refused: release the hold and cancel the order.
    VoidAll,
}

/// The pure decision, so the money rule is testable without a gateway.
pub fn decide_table_payment(order: &Order) -> TablePayment {
    if order.fulfilment != Fulfilment::DineIn
        || order.payment_method != PaymentMethod::Online
        || order.payment_status != PaymentStatus::Authorized
        || order.payment_intent_id.is_none()
    {
        return TablePayment::Nothing;
    }
    match order.acceptance_state() {
        AcceptanceState::Awaiting { .. } => TablePayment::Wait,
        AcceptanceState::Resolved { accepted: 0, .. } => TablePayment::VoidAll,
        AcceptanceState::Resolved { accepted_subtotal_cents, .. } => {
            if accepted_subtotal_cents >= order.goods_total_cents {
                TablePayment::CaptureFull
            } else {
                // The tip stays with the table that survived; it was not for
                // the stall that refused. Never more than was authorized.
                let amount = (accepted_subtotal_cents + order.tip_cents)
                    .min(order.prepaid_amount_cents);
                TablePayment::CapturePartial(amount)
            }
        }
    }
}

/// Whether a served leg of this order may be credited to its store yet.
///
/// Cash went into the store's till at the table, so there is always money.
/// Online money exists only once the hold has been captured; crediting before
/// that would make the platform owe a store for a charge that may never land.
pub fn money_is_in(order: &Order) -> bool {
    match order.payment_method {
        PaymentMethod::Cod => true,
        PaymentMethod::Online => order.payment_status == PaymentStatus::Captured,
    }
}

pub struct TableSettlementService {
    orders:    Arc<dyn OrderRepository>,
    legs:      Arc<dyn VendorLegRepository>,
    ledgers:   Arc<dyn VendorLedgerRepository>,
    payments:  Arc<dyn OrderPayments>,
    telemetry: Arc<dyn TelemetryRepository>,
    partial_capture_enabled: bool,
}

impl TableSettlementService {
    pub fn new(
        orders:    Arc<dyn OrderRepository>,
        legs:      Arc<dyn VendorLegRepository>,
        ledgers:   Arc<dyn VendorLedgerRepository>,
        payments:  Arc<dyn OrderPayments>,
        telemetry: Arc<dyn TelemetryRepository>,
        partial_capture_enabled: bool,
    ) -> Self {
        Self { orders, legs, ledgers, payments, telemetry, partial_capture_enabled }
    }

    /// One pass over every dine-in order with money still to settle, a page at
    /// a time so orders parked for a person cannot crowd out newer ones. Errors
    /// are logged per order; one bad order must not stop the rest.
    pub async fn sweep(&self) -> anyhow::Result<()> {
        let mut after = None;
        loop {
            let page = self.orders.find_dine_in_unsettled(after, SWEEP_PAGE).await?;
            for t in &page {
                if let Err(e) = self.settle(t.tenant_id, t.order_id).await {
                    tracing::error!(order_id = %t.order_id, err = %e,
                        "dine-in settlement failed — the next sweep retries");
                }
            }
            match page.last() {
                Some(last) if page.len() as i64 == SWEEP_PAGE => {
                    after = Some((last.placed_at, last.order_id));
                }
                _ => return Ok(()),
            }
        }
    }

    /// Settles whatever is settleable on this order right now. Idempotent.
    pub async fn settle(&self, tenant_id: Uuid, order_id: Uuid) -> anyhow::Result<()> {
        let Some(mut order) = self.orders.find_by_id(tenant_id, order_id).await? else {
            return Ok(());
        };
        if order.fulfilment != Fulfilment::DineIn {
            return Ok(());
        }
        // A cancelled or failed table is over: ops has voided or refunded it,
        // and crediting a stall now would pay out for an order that was
        // undone. Same filter the sweep's query applies, restated here because
        // the vendor action route reaches `settle` without that query.
        if matches!(order.status, OrderStatus::Cancelled | OrderStatus::Failed) {
            return Ok(());
        }

        if let Some(status) = self.settle_payment(&order).await? {
            // Only reached when OUR guarded update moved the row, so this is
            // the stored truth, not a guess. The copy is brought level so the
            // credit step below sees money that is now in.
            order.payment_status = status;
        }

        if !money_is_in(&order) {
            return Ok(());
        }
        for leg in order.legs.iter().filter(|l| l.status == LegStatus::Served) {
            self.credit_served_leg(&order, leg).await?;
        }
        Ok(())
    }

    /// Returns the new payment status if this call moved it.
    async fn settle_payment(&self, order: &Order) -> anyhow::Result<Option<PaymentStatus>> {
        let decision = decide_table_payment(order);
        let Some(intent_id) = order.payment_intent_id else { return Ok(None) };

        let (to, cancel, amount) = match decision {
            TablePayment::Nothing | TablePayment::Wait => return Ok(None),
            TablePayment::CaptureFull => {
                self.payments.capture(intent_id, None).await?;
                (PaymentStatus::Captured, false, order.prepaid_amount_cents)
            }
            TablePayment::CapturePartial(amount) => {
                if !self.partial_capture_enabled {
                    // Left authorized on purpose. Capturing the full amount
                    // would charge for food a stall refused to make; voiding
                    // would give away food the other stalls are cooking. Only
                    // a person can choose until partial capture is verified.
                    tracing::error!(
                        order_id = %order.id, amount_cents = amount,
                        "foodcourt table needs a partial capture and it is disabled \
                         (DINE_IN_PARTIAL_CAPTURE_ENABLED) — the hold is untouched; ops must resolve",
                    );
                    return Ok(None);
                }
                self.payments.capture(intent_id, Some(amount)).await?;
                (PaymentStatus::Captured, false, amount)
            }
            TablePayment::VoidAll => {
                self.payments.void(intent_id).await?;
                (PaymentStatus::Voided, true, 0)
            }
        };

        let moved = self.orders.settle_table_payment(order.tenant_id, order.id, to, cancel).await?;
        if !moved {
            // Someone else moved the hold first: a concurrent settler, or ops
            // cancelling the order. Whatever it is now, it is not something
            // this call established, so report nothing and let the next pass
            // read the stored status rather than trust ours.
            return Ok(None);
        }
        let kind = if to == PaymentStatus::Captured {
            event_type::PAYMENT_CAPTURED
        } else {
            event_type::PAYMENT_VOIDED
        };
        self.append(order, kind, None, serde_json::json!({
            "fulfilment": "dine_in", "amount_cents": amount, "order_cancelled": cancel,
        })).await;
        Ok(Some(to))
    }

    async fn credit_served_leg(&self, order: &Order, leg: &VendorLeg) -> anyhow::Result<()> {
        if !self.ledgers.leg_credited(order.tenant_id, leg.id).await? {
            let period = current_period();
            let mut ledger = match self.ledgers.find_open(order.tenant_id, leg.vendor_id, &period).await? {
                Some(l) => l,
                None => VendorLedger::open(order.tenant_id, leg.vendor_id, period),
            };
            match order.payment_method {
                PaymentMethod::Cod => ledger.credit_leg_cash_held(
                    leg.goods_subtotal_cents, leg.commission_cents, order.id, leg.id,
                ),
                PaymentMethod::Online => ledger.credit_leg(
                    leg.goods_subtotal_cents, leg.commission_cents, order.id, leg.id,
                ),
            }
            // Concurrent credits to the same store both land: `save` locks the
            // ledger row and recomputes the balance from the entries. A failed
            // save is retried by the sweep, and `leg_credited` keeps that honest.
            self.ledgers.save(&ledger).await?;
        }

        // Credited (now or by an earlier attempt that died before this line):
        // close the leg so the sweep stops finding it.
        match self.legs
            .transition(order.tenant_id, leg.vendor_id, leg.id, LegStatus::Settled, None, None)
            .await?
        {
            LegTransition::Applied { .. } => {
                self.append(order, event_type::LEG_SETTLED, Some(leg.vendor_id), serde_json::json!({
                    "vendor_id": leg.vendor_id, "leg_id": leg.id,
                    "payment_method": order.payment_method.as_str(),
                })).await;
            }
            LegTransition::NoOp { current } => {
                tracing::warn!(order_id = %order.id, leg_id = %leg.id, status = current.as_str(),
                    "served leg moved before it could be settled — credited, not closed");
            }
        }
        Ok(())
    }

    /// Best-effort: a lost timeline row must not undo money that moved.
    async fn append(&self, order: &Order, kind: &str, actor: Option<Uuid>, payload: serde_json::Value) {
        let e = TelemetryEvent::new(order.tenant_id, order.id, kind, None, actor, payload);
        if let Err(err) = self.telemetry.append(&e).await {
            tracing::error!(order_id = %order.id, err = %err, event_type = kind, "telemetry append failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::application::services::order_payments::AuthorizedIntent;
    use crate::domain::entities::{EntryKind, OrderStatus};
    use crate::domain::repositories::{LedgerPeriod, TransitionResponse, VendorLegRow};

    // ── fixtures ────────────────────────────────────────────────────────────

    fn leg(subtotal: i64) -> VendorLeg {
        VendorLeg::settle(Uuid::new_v4(), Uuid::new_v4(), subtotal, 1500)
    }

    fn table(legs: Vec<VendorLeg>, tip: i64, method: PaymentMethod) -> Order {
        let mut o = Order::place(
            Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            legs, 0, tip, 0, 0.0, 0.0,
        )
        .for_dine_in();
        if method == PaymentMethod::Online {
            let total = o.grand_total_cents;
            o = o.with_payment(PaymentMethod::Online, total);
            o.payment_authorized(Uuid::new_v4()).expect("pending -> authorized");
        }
        o
    }

    fn set(o: &mut Order, i: usize, s: LegStatus) {
        o.legs[i].status = s;
    }

    // ── fakes ───────────────────────────────────────────────────────────────

    #[derive(Default)]
    struct Orders {
        order:   Mutex<Option<Order>>,
        settled: Mutex<Vec<(PaymentStatus, bool)>>,
        /// Simulates another writer moving the hold between our load and our
        /// guarded write: the UPDATE matches no row.
        lose_race: Mutex<bool>,
    }
    #[async_trait::async_trait]
    impl OrderRepository for Orders {
        async fn save(&self, _o: &Order) -> anyhow::Result<()> {
            panic!("table settlement must never write a whole order")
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
        async fn settle_table_payment(
            &self, _t: Uuid, _id: Uuid, to: PaymentStatus, cancel: bool,
        ) -> anyhow::Result<bool> {
            // Mirrors the guarded UPDATE: only an authorized hold moves.
            if *self.lose_race.lock().unwrap() {
                return Ok(false);
            }
            let mut guard = self.order.lock().unwrap();
            let o = guard.as_mut().expect("order");
            if o.payment_status != PaymentStatus::Authorized {
                return Ok(false);
            }
            o.payment_status = to;
            if cancel {
                o.status = OrderStatus::Cancelled;
            }
            self.settled.lock().unwrap().push((to, cancel));
            Ok(true)
        }
    }

    #[derive(Default)]
    struct Legs {
        moved: Mutex<Vec<(Uuid, LegStatus)>>,
    }
    #[async_trait::async_trait]
    impl VendorLegRepository for Legs {
        async fn find_awaiting_acceptance(
            &self,
        ) -> anyhow::Result<Vec<crate::domain::repositories::AwaitingLeg>> { Ok(vec![]) }
        async fn mark_escalated(&self, _t: Uuid, _l: Uuid) -> anyhow::Result<()> { Ok(()) }
        async fn transition(
            &self, _t: Uuid, _v: Uuid, leg_id: Uuid, to: LegStatus,
            _r: Option<i32>, _rr: Option<&str>,
        ) -> anyhow::Result<LegTransition> {
            self.moved.lock().unwrap().push((leg_id, to));
            Ok(LegTransition::Applied { to, order_id: Uuid::nil(), goods_subtotal_cents: 0 })
        }
        async fn list_open(&self, _t: Uuid, _v: Uuid) -> anyhow::Result<Vec<VendorLegRow>> {
            Ok(vec![])
        }
        async fn find_idempotent_response(
            &self, _t: Uuid, _v: Uuid, _k: &str,
        ) -> anyhow::Result<Option<TransitionResponse>> { Ok(None) }
        async fn record_idempotent_response(
            &self, _t: Uuid, _v: Uuid, _k: &str, _l: Uuid, _a: &str, _r: &TransitionResponse,
        ) -> anyhow::Result<()> { Ok(()) }
    }

    /// Keeps every saved ledger, so `leg_credited` answers from what was
    /// actually written — the same question the SQL asks.
    #[derive(Default)]
    struct Ledgers {
        saved: Mutex<Vec<VendorLedger>>,
    }
    #[async_trait::async_trait]
    impl VendorLedgerRepository for Ledgers {
        async fn find_open(&self, _t: Uuid, v: Uuid, p: &str) -> anyhow::Result<Option<VendorLedger>> {
            Ok(self.saved.lock().unwrap().iter().rev()
                .find(|l| l.vendor_id == v && l.period == p).cloned())
        }
        async fn list_recent(&self, _t: Uuid, _v: Uuid, _l: i64) -> anyhow::Result<Vec<LedgerPeriod>> {
            Ok(vec![])
        }
        async fn save(&self, l: &VendorLedger) -> anyhow::Result<()> {
            self.saved.lock().unwrap().push(l.clone());
            Ok(())
        }
        async fn leg_credited(&self, _t: Uuid, leg_id: Uuid) -> anyhow::Result<bool> {
            Ok(self.saved.lock().unwrap().iter().any(|l| {
                l.entries.iter().any(|e| e.leg_id == Some(leg_id) && e.kind == EntryKind::GoodsCredit)
            }))
        }
    }

    #[derive(Default)]
    struct Payments {
        captures: Mutex<Vec<Option<i64>>>,
        voids:    Mutex<usize>,
    }
    #[async_trait::async_trait]
    impl OrderPayments for Payments {
        async fn authorize(
            &self, _t: Uuid, _o: Uuid, _a: i64, _c: &str, _r: &str,
        ) -> anyhow::Result<AuthorizedIntent> {
            unreachable!("settlement never opens a hold")
        }
        async fn capture(&self, _i: Uuid, amount: Option<i64>) -> anyhow::Result<()> {
            self.captures.lock().unwrap().push(amount);
            Ok(())
        }
        async fn void(&self, _i: Uuid) -> anyhow::Result<()> {
            *self.voids.lock().unwrap() += 1;
            Ok(())
        }
        async fn refund(&self, _i: Uuid, _a: Option<i64>, _r: &str) -> anyhow::Result<()> {
            unreachable!("settlement never refunds")
        }
    }

    struct NoTelemetry;
    #[async_trait::async_trait]
    impl TelemetryRepository for NoTelemetry {
        async fn append(&self, _e: &TelemetryEvent) -> anyhow::Result<()> { Ok(()) }
        async fn timeline(&self, _t: Uuid, _o: Uuid) -> anyhow::Result<Vec<TelemetryEvent>> {
            Ok(vec![])
        }
    }

    struct Rig {
        orders: Arc<Orders>, legs: Arc<Legs>, ledgers: Arc<Ledgers>, payments: Arc<Payments>,
        svc: TableSettlementService,
    }

    fn rig(order: Order, partial: bool) -> Rig {
        let orders = Arc::new(Orders::default());
        *orders.order.lock().unwrap() = Some(order);
        let legs = Arc::new(Legs::default());
        let ledgers = Arc::new(Ledgers::default());
        let payments = Arc::new(Payments::default());
        let svc = TableSettlementService::new(
            orders.clone(), legs.clone(), ledgers.clone(), payments.clone(),
            Arc::new(NoTelemetry), partial,
        );
        Rig { orders, legs, ledgers, payments, svc }
    }

    fn ids(o: &Order) -> (Uuid, Uuid) { (o.tenant_id, o.id) }

    // ── the pure decision ───────────────────────────────────────────────────

    #[test]
    fn a_table_waits_until_every_stall_has_answered() {
        let mut o = table(vec![leg(10_000), leg(5_000)], 0, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Accepted);
        assert_eq!(decide_table_payment(&o), TablePayment::Wait);
    }

    #[test]
    fn a_standalone_table_that_was_accepted_is_captured_in_full() {
        let mut o = table(vec![leg(10_000)], 500, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Accepted);
        assert_eq!(decide_table_payment(&o), TablePayment::CaptureFull);
    }

    #[test]
    fn a_table_every_stall_refused_is_voided() {
        let mut o = table(vec![leg(10_000), leg(5_000)], 0, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Rejected);
        set(&mut o, 1, LegStatus::Rejected);
        assert_eq!(decide_table_payment(&o), TablePayment::VoidAll);
    }

    #[test]
    fn a_foodcourt_with_one_refusal_captures_only_what_is_being_made() {
        let mut o = table(vec![leg(10_000), leg(5_000)], 700, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Accepted);
        set(&mut o, 1, LegStatus::Rejected);
        assert_eq!(decide_table_payment(&o), TablePayment::CapturePartial(10_700),
                   "the accepted stall plus the tip, never the refused stall");
    }

    #[test]
    fn cash_and_delivery_orders_have_no_table_payment_to_settle() {
        let mut cash = table(vec![leg(10_000)], 0, PaymentMethod::Cod);
        set(&mut cash, 0, LegStatus::Accepted);
        assert_eq!(decide_table_payment(&cash), TablePayment::Nothing);

        let mut delivery = Order::place(
            Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![leg(10_000)], 3_000, 0, 2_000, 14.6, 121.0,
        ).with_payment(PaymentMethod::Online, 13_000);
        delivery.payment_authorized(Uuid::new_v4()).expect("authorized");
        set(&mut delivery, 0, LegStatus::Accepted);
        assert_eq!(decide_table_payment(&delivery), TablePayment::Nothing,
                   "delivery captures on courier claim, never here");
    }

    // ── the service ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn an_accepted_online_table_is_captured_once_and_a_retry_changes_nothing() {
        let mut o = table(vec![leg(10_000)], 0, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Accepted);
        let (t, id) = ids(&o);
        let r = rig(o, false);

        r.svc.settle(t, id).await.expect("settle");
        r.svc.settle(t, id).await.expect("retry");

        assert_eq!(*r.payments.captures.lock().unwrap(), vec![None], "captured in full, once");
        assert_eq!(*r.orders.settled.lock().unwrap(), vec![(PaymentStatus::Captured, false)]);
        assert!(r.ledgers.saved.lock().unwrap().is_empty(), "nothing served yet, nothing credited");
    }

    #[tokio::test]
    async fn a_served_online_leg_is_credited_after_capture_and_closed() {
        let mut o = table(vec![leg(10_000)], 0, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Served);
        let leg_id = o.legs[0].id;
        let (t, id) = ids(&o);
        let r = rig(o, false);

        r.svc.settle(t, id).await.expect("settle");

        let saved = r.ledgers.saved.lock().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].balance_cents, 10_000 - 1_500, "goods less commission, owed to the store");
        assert_eq!(*r.legs.moved.lock().unwrap(), vec![(leg_id, LegStatus::Settled)]);
    }

    #[tokio::test]
    async fn a_served_cash_leg_leaves_the_store_owing_commission() {
        let mut o = table(vec![leg(10_000)], 0, PaymentMethod::Cod);
        set(&mut o, 0, LegStatus::Served);
        let (t, id) = ids(&o);
        let r = rig(o, false);

        r.svc.settle(t, id).await.expect("settle");

        assert!(r.payments.captures.lock().unwrap().is_empty(), "cash never touches the gateway");
        let saved = r.ledgers.saved.lock().unwrap();
        assert_eq!(saved[0].balance_cents, -1_500, "the till has the goods; commission is owed");
    }

    #[tokio::test]
    async fn a_leg_already_credited_is_never_credited_twice() {
        let mut o = table(vec![leg(10_000)], 0, PaymentMethod::Cod);
        set(&mut o, 0, LegStatus::Served);
        let (t, id) = ids(&o);
        let r = rig(o, false);

        // The first attempt credited, then died before closing the leg; the
        // copy the sweep reloads still says `served`.
        r.svc.settle(t, id).await.expect("first");
        r.svc.settle(t, id).await.expect("retry");

        assert_eq!(r.ledgers.saved.lock().unwrap().len(), 1, "one credit, however many retries");
        assert_eq!(r.legs.moved.lock().unwrap().len(), 2, "but closing the leg is retried");
    }

    #[tokio::test]
    async fn a_served_leg_is_not_credited_while_the_hold_is_uncaptured() {
        // A foodcourt with one refusal and partial capture switched off: the
        // hold stays, and so must the credit — there is no money yet.
        let mut o = table(vec![leg(10_000), leg(5_000)], 0, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Served);
        set(&mut o, 1, LegStatus::Rejected);
        let (t, id) = ids(&o);
        let r = rig(o, false);

        r.svc.settle(t, id).await.expect("settle");

        assert!(r.payments.captures.lock().unwrap().is_empty(), "no partial capture while disabled");
        assert!(r.orders.settled.lock().unwrap().is_empty());
        assert!(r.ledgers.saved.lock().unwrap().is_empty(), "no credit before capture");
    }

    #[tokio::test]
    async fn with_partial_capture_on_a_foodcourt_charges_only_the_accepting_stalls() {
        let mut o = table(vec![leg(10_000), leg(5_000)], 0, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Served);
        set(&mut o, 1, LegStatus::Rejected);
        let (t, id) = ids(&o);
        let r = rig(o, true);

        r.svc.settle(t, id).await.expect("settle");

        assert_eq!(*r.payments.captures.lock().unwrap(), vec![Some(10_000)]);
        assert_eq!(r.ledgers.saved.lock().unwrap().len(), 1, "only the served stall is credited");
    }

    /// Serves `find_dine_in_unsettled` from a list, keyset-paged exactly like
    /// the SQL, and counts which orders the sweep went on to load.
    struct PagedOrders {
        all:    Vec<crate::domain::repositories::UnsettledTable>,
        loaded: Mutex<Vec<Uuid>>,
    }
    #[async_trait::async_trait]
    impl OrderRepository for PagedOrders {
        async fn save(&self, _o: &Order) -> anyhow::Result<()> { unreachable!() }
        async fn find_by_id(&self, _t: Uuid, id: Uuid) -> anyhow::Result<Option<Order>> {
            self.loaded.lock().unwrap().push(id);
            Ok(None)
        }
        async fn find_awaiting_courier(&self) -> anyhow::Result<Vec<Order>> { Ok(vec![]) }
        async fn list_summaries_for_customer(
            &self, _t: Uuid, _c: Uuid, _l: i64,
        ) -> anyhow::Result<Vec<crate::domain::repositories::OrderSummary>> { Ok(vec![]) }
        async fn mark_escalated(&self, _t: Uuid, _id: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn list_escalated(
            &self, _t: Uuid,
        ) -> anyhow::Result<Vec<crate::domain::repositories::EscalatedOrder>> { Ok(vec![]) }
        async fn find_dine_in_unsettled(
            &self, after: Option<(chrono::DateTime<chrono::Utc>, Uuid)>, limit: i64,
        ) -> anyhow::Result<Vec<crate::domain::repositories::UnsettledTable>> {
            Ok(self.all.iter()
                .filter(|t| after.is_none_or(|(at, id)| (t.placed_at, t.order_id) > (at, id)))
                .take(limit as usize)
                .copied()
                .collect())
        }
    }

    #[tokio::test]
    async fn a_sweep_reaches_every_table_past_the_first_page() {
        // More orders than one page, as if the oldest page were all parked
        // foodcourt tables. The newest must still be reached.
        let base = chrono::Utc::now();
        let mut all: Vec<_> = (0..(SWEEP_PAGE * 2 + 7))
            .map(|i| crate::domain::repositories::UnsettledTable {
                tenant_id: Uuid::new_v4(),
                order_id:  Uuid::new_v4(),
                placed_at: base + chrono::Duration::seconds(i),
            })
            .collect();
        all.sort_by_key(|t| (t.placed_at, t.order_id));
        let expected: Vec<Uuid> = all.iter().map(|t| t.order_id).collect();
        let orders = Arc::new(PagedOrders { all, loaded: Mutex::new(vec![]) });
        let svc = TableSettlementService::new(
            orders.clone(), Arc::new(Legs::default()), Arc::new(Ledgers::default()),
            Arc::new(Payments::default()), Arc::new(NoTelemetry), false,
        );

        svc.sweep().await.expect("sweep");

        assert_eq!(*orders.loaded.lock().unwrap(), expected, "every order, once, in order");
    }

    #[tokio::test]
    async fn a_cancelled_cash_table_credits_no_stall() {
        // Ops cancelled the order after the food was served. Cash needs no
        // capture, so without the status check this would still credit.
        let mut o = table(vec![leg(10_000)], 0, PaymentMethod::Cod);
        set(&mut o, 0, LegStatus::Served);
        o.status = OrderStatus::Cancelled;
        let (t, id) = ids(&o);
        let r = rig(o, false);

        r.svc.settle(t, id).await.expect("settle");

        assert!(r.ledgers.saved.lock().unwrap().is_empty(), "an undone order pays nobody");
        assert!(r.legs.moved.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn losing_the_payment_race_credits_nothing_on_this_pass() {
        // Capture went through but another writer moved the hold first. This
        // call did not establish `captured`, so it must not credit on the
        // strength of its own stale copy.
        let mut o = table(vec![leg(10_000)], 0, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Served);
        let (t, id) = ids(&o);
        let r = rig(o, false);
        *r.orders.lose_race.lock().unwrap() = true;

        r.svc.settle(t, id).await.expect("settle");

        assert!(r.ledgers.saved.lock().unwrap().is_empty(), "the next pass reads the stored status");
    }

    #[tokio::test]
    async fn a_table_every_stall_refused_is_voided_and_cancelled() {
        let mut o = table(vec![leg(10_000)], 0, PaymentMethod::Online);
        set(&mut o, 0, LegStatus::Rejected);
        let (t, id) = ids(&o);
        let r = rig(o, false);

        r.svc.settle(t, id).await.expect("settle");

        assert_eq!(*r.payments.voids.lock().unwrap(), 1);
        assert_eq!(*r.orders.settled.lock().unwrap(), vec![(PaymentStatus::Voided, true)]);
    }
}
