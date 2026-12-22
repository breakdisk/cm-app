//! Ops resolution of an order that will not be delivered.
//!
//! `POST /v1/omnideliv/admin/orders/:id/cancel { "reason": string }`
//!
//! What it does depends on how far the money got:
//!
//! | order / payment               | result                                        |
//! |-------------------------------|-----------------------------------------------|
//! | `Pending` (nothing paid, COD) | cancelled                                      |
//! | `Authorized` (hold only)      | hold voided, then cancelled                    |
//! | `Captured`, courier-held       | `409`: report and resolve via field-ops        |
//! | already `Cancelled`           | `200`, and a still-owed refund is re-requested |
//! | `Delivered` or `Failed`       | `409`                                          |
//!
//! `Failed` is refused because ops already decided it, through the courier
//! exception path, and its refund is in motion there.
//!
//! The admin gate is `vendors.rs`'s: the `VENDORS_MANAGE` permission.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use logisticos_auth::middleware::AuthClaims;
use logisticos_auth::rbac::permissions::VENDORS_MANAGE;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::http::AppState;
use crate::application::services::order_payments::OrderPayments;
use crate::application::services::order_refunds::{settle_payment, RefundPolicy};
use crate::application::services::{offer_withdrawal, CourierDispatch};
use crate::domain::entities::telemetry::event_type;
use crate::domain::entities::{OrderStatus, PaymentMethod, PaymentStatus, TelemetryEvent};
use crate::domain::repositories::{OrderRepository, TelemetryRepository};
use crate::infrastructure::messaging::OrderEvents;

/// Same ceiling the field-ops resolve note uses.
const MAX_REASON_CHARS: usize = 500;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/v1/omnideliv/admin/orders/:id/cancel", post(cancel))
}

#[derive(Debug, Deserialize)]
pub struct CancelRequest {
    pub reason: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct CancelResponse {
    pub order_id:         Uuid,
    pub status:           &'static str,
    pub payment_status:   &'static str,
    /// `true` once payments has accepted a refund (or confirmed it). `false`
    /// for an order that never took money, and also for a captured one whose
    /// request failed — which the recovery sweep keeps retrying.
    pub refund_requested: bool,
}

/// Why a cancel did not happen. Separate from `StatusCode` so the rule is
/// testable without HTTP.
#[derive(Debug)]
pub enum CancelError {
    NotFound,
    /// The order's state forbids it: delivered, or failed.
    Conflict(String),
    /// A void that did not go through. Nothing was changed, so the caller can
    /// simply retry.
    Payments(anyhow::Error),
    Internal(anyhow::Error),
}

pub struct Resolver<'a> {
    pub orders:    &'a dyn OrderRepository,
    pub telemetry: &'a dyn TelemetryRepository,
    pub payments:  &'a dyn OrderPayments,
    pub events:    &'a dyn OrderEvents,
    pub policy:    RefundPolicy,
    pub dispatch:  &'a dyn CourierDispatch,
}

impl Resolver<'_> {
    /// The cancel rules. Idempotent: a repeat on an already-cancelled order
    /// changes nothing except retrying a refund that is still owed, and never
    /// publishes a second `order.cancelled`.
    pub async fn cancel(
        &self,
        tenant_id: Uuid,
        order_id: Uuid,
        reason: &str,
    ) -> Result<CancelResponse, CancelError> {
        let mut order = self.orders.find_by_id(tenant_id, order_id).await
            .map_err(CancelError::Internal)?
            .ok_or(CancelError::NotFound)?;

        // A courier holds this job. Cancelling here would refund the customer
        // while field-ops still lets that courier finish, be paid and debit
        // COD — and the `delivered` that follows is refused on a cancelled
        // order. Ending a held job is the exception flow's decision, which
        // closes the assignment and the order together.
        if matches!(order.status, OrderStatus::Collecting | OrderStatus::Delivering) {
            return Err(CancelError::Conflict(
                "a courier holds this order; resolve it through \
                 POST /v1/field-ops/admin/exceptions/:id/resolve with resolution=failed. \
                 If the courier has not reported a problem, first raise one with \
                 POST /v1/field-ops/admin/jobs/:external_ref/report".into(),
            ));
        }

        let newly_cancelled = order.status != OrderStatus::Cancelled;
        order.cancel().map_err(|e| CancelError::Conflict(e.to_string()))?;

        // Money first, because a void that fails must leave the order untouched.
        // An order cancelled with a still-authorized hold is one nothing ever
        // voids: the sweep only looks at orders awaiting a courier.
        let holds_authorization = order.payment_method == PaymentMethod::Online
            && order.payment_status == PaymentStatus::Authorized;

        let settled = settle_payment(
            &mut order, self.payments, self.telemetry, self.policy,
            &format!("order_cancelled: {reason}"),
        ).await;

        if let Err(e) = settled {
            if holds_authorization {
                return Err(CancelError::Payments(e));
            }
            // A captured payment whose refund request failed: the cancel itself
            // stands and the sweep retries the refund until it lands.
            tracing::error!(%order_id, err = %e,
                "order cancelled but the refund request failed — the recovery sweep will retry");
        }

        // The cancel is decided once the money step is past, so no courier
        // should be able to claim from here. On a repeat too: it is harmless.
        offer_withdrawal::withdraw_or_queue(self.orders, self.dispatch, tenant_id, order_id).await;

        self.orders.save(&order).await.map_err(CancelError::Internal)?;

        if newly_cancelled {
            let e = TelemetryEvent::new(
                tenant_id, order_id, event_type::ORDER_CANCELLED, None, None,
                serde_json::json!({ "reason": reason, "by": "ops" }),
            );
            if let Err(err) = self.telemetry.append(&e).await {
                tracing::error!(err = %err, %order_id, "cancellation telemetry failed");
            }
            if let Err(err) = self.events.order_cancelled(&order, reason).await {
                tracing::error!(err = %err, %order_id, "order.cancelled publish failed");
            }
        }

        Ok(CancelResponse {
            order_id,
            status: order.status.as_str(),
            payment_status: order.payment_status.as_str(),
            refund_requested: matches!(
                order.payment_status,
                PaymentStatus::RefundPending | PaymentStatus::Refunded
            ),
        })
    }
}

async fn cancel(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(order_id): Path<Uuid>,
    Json(body): Json<CancelRequest>,
) -> Result<Json<CancelResponse>, (StatusCode, String)> {
    if !claims.has_permission(VENDORS_MANAGE) {
        return Err((StatusCode::FORBIDDEN, "forbidden".into()));
    }
    let reason = body.reason.trim();
    if reason.is_empty() || reason.chars().count() > MAX_REASON_CHARS {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("reason is required and at most {MAX_REASON_CHARS} characters"),
        ));
    }

    let resolver = Resolver {
        orders:    &*st.orders,
        telemetry: &*st.telemetry,
        payments:  &*st.payments,
        events:    &*st.order_events,
        policy:    st.refund_policy,
        dispatch:  &*st.dispatch,
    };

    match resolver.cancel(claims.tenant_id, order_id, reason).await {
        Ok(r) => Ok(Json(r)),
        Err(CancelError::NotFound) => Err((StatusCode::NOT_FOUND, "order not found".into())),
        Err(CancelError::Conflict(m)) => Err((StatusCode::CONFLICT, m)),
        Err(CancelError::Payments(e)) => {
            tracing::error!(%order_id, err = %e, "ops cancel: the void did not go through");
            Err((StatusCode::BAD_GATEWAY, "payments did not release the hold — nothing was changed, retry".into()))
        }
        Err(CancelError::Internal(e)) => {
            tracing::error!(%order_id, err = %e, "ops cancel failed");
            Err((StatusCode::INTERNAL_SERVER_ERROR, "internal error".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use crate::application::services::order_payments::AuthorizedIntent;
    use crate::domain::entities::{Order, VendorLeg};

    const TENANT: Uuid = Uuid::from_u128(1);

    #[derive(Default)]
    struct Orders(Mutex<Vec<Order>>, Mutex<Vec<Uuid>>);
    #[async_trait::async_trait]
    impl OrderRepository for Orders {
        async fn save(&self, o: &Order) -> anyhow::Result<()> {
            let mut list = self.0.lock().unwrap();
            match list.iter_mut().find(|e| e.id == o.id) {
                Some(existing) => *existing = o.clone(),
                None => list.push(o.clone()),
            }
            Ok(())
        }
        async fn find_by_id(&self, t: Uuid, id: Uuid) -> anyhow::Result<Option<Order>> {
            Ok(self.0.lock().unwrap().iter().find(|o| o.id == id && o.tenant_id == t).cloned())
        }
        async fn find_awaiting_courier(&self) -> anyhow::Result<Vec<Order>> { Ok(vec![]) }
        async fn set_offer_withdrawal_pending(&self, _: Uuid, id: Uuid, pending: bool) -> anyhow::Result<()> {
            let mut list = self.1.lock().unwrap();
            list.retain(|x| *x != id);
            if pending { list.push(id) }
            Ok(())
        }
        async fn list_summaries_for_customer(&self, _: Uuid, _: Uuid, _: i64)
            -> anyhow::Result<Vec<crate::domain::repositories::OrderSummary>> { Ok(vec![]) }
        async fn mark_escalated(&self, _: Uuid, _: Uuid) -> anyhow::Result<bool> { Ok(false) }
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
    struct Events(Mutex<Vec<String>>);
    #[async_trait::async_trait]
    impl OrderEvents for Events {
        async fn order_placed(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_delivered(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_cancelled(&self, _: &Order, r: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(r.to_string());
            Ok(())
        }
        async fn order_failed(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_refunded(&self, _: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn basket_proposed(&self, _: Uuid, _: Uuid, _: Uuid, _: usize) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_leg_picked_up(&self, _: Uuid, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_payout_accrued(&self, _: Uuid, _: Uuid, _: &str, _: i64) -> anyhow::Result<()> { Ok(()) }
    }

    #[derive(Default)]
    struct Payments {
        voids:   Mutex<u32>,
        refunds: Mutex<u32>,
        void_fails:   bool,
        refund_fails: bool,
    }
    #[async_trait::async_trait]
    impl OrderPayments for Payments {
        async fn authorize(&self, _: Uuid, _: Uuid, _: i64, _: &str, _: &str)
            -> anyhow::Result<AuthorizedIntent> { unreachable!() }
        async fn capture(&self, _: Uuid, _: Option<i64>) -> anyhow::Result<()> { unreachable!() }
        async fn void(&self, _: Uuid) -> anyhow::Result<()> {
            *self.voids.lock().unwrap() += 1;
            if self.void_fails { anyhow::bail!("payments unreachable") }
            Ok(())
        }
        async fn refund(&self, _: Uuid, _: Option<i64>, _: &str) -> anyhow::Result<()> {
            *self.refunds.lock().unwrap() += 1;
            if self.refund_fails { anyhow::bail!("payments unreachable") }
            Ok(())
        }
    }

    #[derive(Default)]
    struct Dispatch { withdrawn: Mutex<Vec<Uuid>>, fails: bool }
    #[async_trait::async_trait]
    impl CourierDispatch for Dispatch {
        async fn offer(&self, _: Uuid, _: Uuid, _: f64, _: f64, _: f64, _: i64, _: i64, _: i64,
                       _: Option<serde_json::Value>, _refs: Vec<Uuid>) -> anyhow::Result<Vec<Uuid>> { unreachable!() }
        async fn withdraw(&self, _: Uuid, order_id: Uuid) -> anyhow::Result<u64> {
            if self.fails { anyhow::bail!("field-ops unreachable") }
            self.withdrawn.lock().unwrap().push(order_id);
            Ok(1)
        }
    }

    fn base_order() -> Order {
        let leg = VendorLeg::settle(TENANT, Uuid::new_v4(), 34_000, 1_500);
        Order::place(TENANT, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
                     vec![leg], 7_900, 4_000, 5_800, 14.5995, 120.9842)
    }

    fn authorized_order() -> Order {
        let mut o = base_order();
        let prepaid = o.grand_total_cents;
        o = o.with_payment(PaymentMethod::Online, prepaid);
        o.payment_authorized(Uuid::new_v4()).unwrap();
        o
    }

    fn captured_order() -> Order {
        let mut o = authorized_order();
        o.courier_claimed(Uuid::new_v4(), None).unwrap();
        o.payment_captured().unwrap();
        o
    }

    struct Rig {
        orders: Orders, telemetry: Telemetry, events: Events, payments: Payments, dispatch: Dispatch,
    }
    impl Rig {
        fn new(order: Order, payments: Payments) -> (Self, Uuid) {
            let id = order.id;
            (Self {
                orders: Orders(Mutex::new(vec![order]), Mutex::default()),
                telemetry: Telemetry::default(), events: Events::default(), payments,
                dispatch: Dispatch::default(),
            }, id)
        }
        async fn cancel(&self, id: Uuid) -> Result<CancelResponse, CancelError> {
            Resolver {
                orders: &self.orders, telemetry: &self.telemetry, payments: &self.payments,
                events: &self.events, policy: RefundPolicy::Full, dispatch: &self.dispatch,
            }.cancel(TENANT, id, "ops decided").await
        }
        fn order(&self, id: Uuid) -> Order {
            self.orders.0.lock().unwrap().iter().find(|o| o.id == id).cloned().unwrap()
        }
    }

    #[tokio::test]
    async fn a_pending_cod_order_cancels_with_no_payment_call() {
        let (rig, id) = Rig::new(base_order(), Payments::default());

        let r = rig.cancel(id).await.unwrap();

        assert_eq!((r.status, r.payment_status, r.refund_requested), ("cancelled", "pending", false));
        assert_eq!(*rig.payments.voids.lock().unwrap() + *rig.payments.refunds.lock().unwrap(), 0);
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &["ops decided"]);
    }

    #[tokio::test]
    async fn an_authorized_order_voids_then_cancels() {
        let (rig, id) = Rig::new(authorized_order(), Payments::default());

        let r = rig.cancel(id).await.unwrap();

        assert_eq!((r.status, r.payment_status), ("cancelled", "voided"));
        assert_eq!(*rig.payments.voids.lock().unwrap(), 1);
        assert_eq!(*rig.payments.refunds.lock().unwrap(), 0, "nothing was taken, nothing is refunded");
    }

    #[tokio::test]
    async fn a_cancel_withdraws_the_open_offers_and_a_repeat_asks_again() {
        let (rig, id) = Rig::new(authorized_order(), Payments::default());
        rig.cancel(id).await.unwrap();
        rig.cancel(id).await.unwrap();
        assert_eq!(rig.dispatch.withdrawn.lock().unwrap().as_slice(), &[id, id]);
        assert!(rig.orders.1.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_withdraw_does_not_block_the_cancel_and_is_queued() {
        let (mut rig, id) = Rig::new(authorized_order(), Payments::default());
        rig.dispatch.fails = true;

        let r = rig.cancel(id).await.unwrap();

        assert_eq!((r.status, r.payment_status), ("cancelled", "voided"));
        assert_eq!(rig.orders.1.lock().unwrap().as_slice(), &[id]);
    }

    /// A void that failed must leave the order exactly as it was: cancelled with
    /// a live hold is a state nothing would ever clean up.
    #[tokio::test]
    async fn a_failed_void_changes_nothing_and_can_be_retried() {
        let (rig, id) = Rig::new(authorized_order(), Payments { void_fails: true, ..Default::default() });

        let err = rig.cancel(id).await.unwrap_err();

        assert!(matches!(err, CancelError::Payments(_)));
        assert_eq!(rig.order(id).status, OrderStatus::Placed);
        assert_eq!(rig.order(id).payment_status, PaymentStatus::Authorized);
        assert!(rig.events.0.lock().unwrap().is_empty());
        assert!(rig.dispatch.withdrawn.lock().unwrap().is_empty());
    }

    /// A captured order a courier holds is not ops' to cancel: the refund would
    /// go out while field-ops still lets the courier finish. No money moves.
    #[tokio::test]
    async fn a_courier_held_captured_order_is_a_conflict_and_moves_no_money() {
        for status in [OrderStatus::Collecting, OrderStatus::Delivering] {
            let mut o = captured_order();
            o.status = status;
            let (rig, id) = Rig::new(o, Payments::default());

            let err = rig.cancel(id).await.unwrap_err();

            // The portal matches on "courier holds"; ops needs both routes.
            let CancelError::Conflict(m) = err else { panic!("{status:?}: {err:?}") };
            assert!(m.contains("courier holds"), "{m}");
            assert!(m.contains("/v1/field-ops/admin/jobs/:external_ref/report"), "{m}");
            assert!(m.contains("resolution=failed"), "{m}");
            assert_eq!(rig.order(id).status, status);
            assert_eq!(rig.order(id).payment_status, PaymentStatus::Captured);
            assert_eq!(*rig.payments.refunds.lock().unwrap() + *rig.payments.voids.lock().unwrap(), 0);
            assert!(rig.events.0.lock().unwrap().is_empty());
        }
    }

    /// Captured payment on an order that is no longer courier-held: the legacy /
    /// sweep-retry case (cancelled before this guard existed, refund never landed).
    /// `settle_payment`'s Captured branch is reachable from cancel only this way;
    /// a live `Collecting`/`Delivering` order never gets that far.
    fn cancelled_captured_order() -> Order {
        let mut o = captured_order();
        o.cancel().unwrap();
        assert_eq!(o.payment_status, PaymentStatus::Captured);
        o
    }

    /// The refund is requested, but `order.cancelled` is not published again:
    /// the order was already cancelled.
    #[tokio::test]
    async fn an_already_cancelled_captured_order_gets_its_refund_requested() {
        let (rig, id) = Rig::new(cancelled_captured_order(), Payments::default());

        let r = rig.cancel(id).await.unwrap();

        assert_eq!((r.status, r.payment_status, r.refund_requested), ("cancelled", "refund_pending", true));
        assert_eq!(*rig.payments.refunds.lock().unwrap(), 1);
        assert!(rig.events.0.lock().unwrap().is_empty(), "no second order.cancelled");
    }

    /// Payments down: the order stays cancelled/captured for the sweep.
    #[tokio::test]
    async fn a_refund_failure_leaves_the_refund_for_the_sweep() {
        let (rig, id) = Rig::new(cancelled_captured_order(), Payments { refund_fails: true, ..Default::default() });

        let r = rig.cancel(id).await.unwrap();

        assert_eq!((r.status, r.payment_status, r.refund_requested), ("cancelled", "captured", false));
        assert_eq!(rig.order(id).status, OrderStatus::Cancelled);
    }

    #[tokio::test]
    async fn a_repeated_cancel_is_idempotent() {
        let (rig, id) = Rig::new(cancelled_captured_order(), Payments::default());

        rig.cancel(id).await.unwrap();
        let again = rig.cancel(id).await.unwrap();

        assert_eq!(again.payment_status, "refund_pending");
        assert_eq!(*rig.payments.refunds.lock().unwrap(), 1, "RefundPending is not re-asked");
        assert!(rig.events.0.lock().unwrap().is_empty());
    }

    /// A repeat is also the way ops finishes a refund that failed the first time.
    #[tokio::test]
    async fn repeating_a_cancel_retries_a_refund_that_failed() {
        let (mut rig, id) = Rig::new(cancelled_captured_order(), Payments { refund_fails: true, ..Default::default() });
        rig.cancel(id).await.unwrap();
        assert_eq!(rig.order(id).payment_status, PaymentStatus::Captured);

        rig.payments.refund_fails = false;
        let r = rig.cancel(id).await.unwrap();

        assert_eq!(r.payment_status, "refund_pending");
    }

    #[tokio::test]
    async fn a_delivered_order_is_a_conflict() {
        let mut o = captured_order();
        o.status = OrderStatus::Delivered;
        let (rig, id) = Rig::new(o, Payments::default());

        assert!(matches!(rig.cancel(id).await.unwrap_err(), CancelError::Conflict(_)));
        assert_eq!(rig.order(id).status, OrderStatus::Delivered);
        assert_eq!(*rig.payments.refunds.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn a_failed_order_is_a_conflict() {
        let mut o = captured_order();
        o.fail("customer_unreachable").unwrap();
        let (rig, id) = Rig::new(o, Payments::default());

        assert!(matches!(rig.cancel(id).await.unwrap_err(), CancelError::Conflict(_)));
        assert_eq!(rig.order(id).status, OrderStatus::Failed);
        assert_eq!(*rig.payments.refunds.lock().unwrap(), 0, "the failed path owns that refund");
    }

    #[tokio::test]
    async fn another_tenants_order_is_not_found() {
        let (rig, id) = Rig::new(base_order(), Payments::default());
        let r = Resolver {
            orders: &rig.orders, telemetry: &rig.telemetry, payments: &rig.payments, dispatch: &rig.dispatch,
            events: &rig.events, policy: RefundPolicy::Full,
        }.cancel(Uuid::from_u128(999), id, "x").await;
        assert!(matches!(r, Err(CancelError::NotFound)));
    }
}
