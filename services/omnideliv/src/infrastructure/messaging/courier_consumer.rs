//! Consumes field-ops courier milestones and advances the order.
//!
//! This is where a placed order stops being paper: a collection credits the
//! vendor's ledger, a delivery credits the courier's, and every transition
//! appends to the order timeline.

use std::sync::Arc;

use serde::Deserialize;
use uuid::Uuid;

use crate::application::services::offer_withdrawal;
use crate::application::services::order_payments::OrderPayments;
use crate::application::services::order_refunds::{settle_payment, RefundPolicy};
use crate::domain::entities::order::TransitionError;
use crate::domain::entities::telemetry::event_type;
use crate::domain::entities::{
    LegStatus, Order, OrderStatus, PaymentMethod, PaymentStatus, TelemetryEvent, VendorLedger,
    VendorLeg,
};
use crate::domain::repositories::{OrderRepository, TelemetryRepository, VendorLedgerRepository};

/// The state change for a `Delivered` milestone, separated from the I/O around
/// it so the idempotence rule is testable without a broker or a database.
///
/// `Ok(false)` means the order was already delivered — a duplicate to ignore,
/// not a failure. The `Collected` branch has early-returned on an
/// already-picked-up leg since it was written; this is the same rule, and its
/// absence here is what turned an ordinary retry into a failed message.
///
/// A duplicate is the normal case, not an exotic one: field-ops publishes on
/// every accepted delivery, and the driver app's outbound queue is
/// at-least-once by construction.
fn apply_delivered(order: &mut Order) -> Result<bool, TransitionError> {
    if order.status == OrderStatus::Delivered {
        return Ok(false);
    }
    // The last uncollected store may have refused after the others were
    // collected, and no `Collected` event follows a refusal.
    if order.status == OrderStatus::Collecting {
        order.all_legs_collected()?;
    }
    order.delivered()?;
    Ok(true)
}

pub const TOPIC_COURIER: &str = "fieldops.courier";

/// Mirrors field-ops' `CourierEvent`. Two services, one wire contract — kept in
/// sync by hand, with the tag names asserted on both sides.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CourierEvent {
    Assigned  { tenant_id: Uuid, product: String, external_ref: Uuid, courier_id: Uuid, assignment_id: Uuid,
                /// Mirrors field-ops exactly, `serde(default)` included. Without
                /// the default, an `Assigned` published before that field
                /// existed — and they are still inside the retention window —
                /// fails to deserialize, and a failed deserialize takes down
                /// every message on the partition, not just that one.
                #[serde(default)] courier_user_id: Option<Uuid> },
    /// Mirrors field-ops. `stop_ref` is the vendor id for a pickup and the
    /// order id for the dropoff — this service is the only one that knows the
    /// difference, which is why field-ops can stay product-agnostic.
    Arrived   { tenant_id: Uuid, product: String, external_ref: Uuid, courier_id: Uuid,
                stop_ref: Uuid,
                device_timestamp: Option<chrono::DateTime<chrono::Utc>> },
    Collected { tenant_id: Uuid, product: String, external_ref: Uuid, courier_id: Uuid, vendor_id: Uuid,
                device_timestamp: Option<chrono::DateTime<chrono::Utc>> },
    Delivered { tenant_id: Uuid, product: String, external_ref: Uuid, courier_id: Uuid,
                device_timestamp: Option<chrono::DateTime<chrono::Utc>> },
    /// Mirrors field-ops. A courier reported they cannot finish the job. It
    /// is a claim, not a verdict (D2): the assignment stays `claimed` and
    /// nothing here moves any money. All this service does is flag the order
    /// (`exception_open_at`) and add a timeline entry.
    ExceptionRaised { tenant_id: Uuid, product: String, external_ref: Uuid, courier_id: Uuid,
                      exception_id: Uuid, reason: String,
                      device_timestamp: Option<chrono::DateTime<chrono::Utc>> },
    /// Mirrors field-ops (workstream A1), field for field. Ops decided what the
    /// courier's exception means. `resolution` is `"retry"` (the courier tries
    /// again; the flag clears) or `"failed"` (the order fails and the customer's
    /// money goes back). `attempt_fee_cents` is the courier's side of it, settled
    /// in field-ops; it is carried here for the timeline only.
    ExceptionResolved { tenant_id: Uuid, product: String, external_ref: Uuid, courier_id: Uuid,
                        exception_id: Uuid, assignment_id: Uuid,
                        resolution: String, reason: String, attempt_fee_cents: i64 },
    /// R6, deploy consumers before producers. A variant this build does not know
    /// (one field-ops adds later) must deserialize rather than fail: a failed
    /// deserialize lands in the "unparseable, skipping" error log, which pages
    /// someone for what is really a version skew. Parsed as `Unknown` it is
    /// ignored on purpose, with a warning that names it.
    #[serde(other)]
    Unknown,
}

impl CourierEvent {
    fn product(&self) -> &str {
        match self {
            CourierEvent::Assigned { product, .. }
            | CourierEvent::Arrived { product, .. }
            | CourierEvent::Collected { product, .. }
            | CourierEvent::Delivered { product, .. }
            | CourierEvent::ExceptionRaised { product, .. }
            | CourierEvent::ExceptionResolved { product, .. } => product,
            // Never ours: skipped by the product filter at the top of `handle`.
            CourierEvent::Unknown => "",
        }
    }

    fn tenant_id(&self) -> Uuid {
        match self {
            CourierEvent::Assigned { tenant_id, .. }
            | CourierEvent::Arrived { tenant_id, .. }
            | CourierEvent::Collected { tenant_id, .. }
            | CourierEvent::Delivered { tenant_id, .. }
            | CourierEvent::ExceptionRaised { tenant_id, .. }
            | CourierEvent::ExceptionResolved { tenant_id, .. } => *tenant_id,
            CourierEvent::Unknown => Uuid::nil(),
        }
    }

    /// The order id. field-ops treats this as opaque; here it is the key.
    fn order_id(&self) -> Uuid {
        match self {
            CourierEvent::Assigned { external_ref, .. }
            | CourierEvent::Arrived { external_ref, .. }
            | CourierEvent::Collected { external_ref, .. }
            | CourierEvent::Delivered { external_ref, .. }
            | CourierEvent::ExceptionRaised { external_ref, .. }
            | CourierEvent::ExceptionResolved { external_ref, .. } => *external_ref,
            CourierEvent::Unknown => Uuid::nil(),
        }
    }
}

/// What to publish for a milestone, once the order is saved.
enum Announce {
    LegPickedUp { vendor_id: Uuid, period: String, payout_cents: i64 },
    Delivered,
}

/// A timeline entry to write once the order is saved.
struct TimelineEntry {
    kind:             &'static str,
    device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    actor_id:         Option<Uuid>,
    payload:          serde_json::Value,
}

pub struct CourierMilestoneHandler {
    orders:    Arc<dyn OrderRepository>,
    ledgers:   Arc<dyn VendorLedgerRepository>,
    telemetry: Arc<dyn TelemetryRepository>,
    events:    Arc<dyn crate::infrastructure::messaging::OrderEvents>,
    /// Captures a prepaid order's authorization hold the moment a courier
    /// actually accepts the job — see the `Assigned` arm in `handle`.
    payments:  Arc<dyn OrderPayments>,
    /// How much a failed delivery refunds. Only `Full` exists.
    refund_policy: RefundPolicy,
    /// Frees a courier who claimed an order that had already ended.
    dispatch: Option<Arc<dyn crate::application::services::CourierDispatch>>,
}

impl CourierMilestoneHandler {
    pub fn new(
        orders: Arc<dyn OrderRepository>,
        ledgers: Arc<dyn VendorLedgerRepository>,
        telemetry: Arc<dyn TelemetryRepository>,
        events: Arc<dyn crate::infrastructure::messaging::OrderEvents>,
        payments: Arc<dyn OrderPayments>,
    ) -> Self {
        Self { orders, ledgers, telemetry, events, payments, refund_policy: RefundPolicy::default(),
               dispatch: None }
    }

    #[must_use]
    pub fn with_dispatch(
        mut self,
        dispatch: Arc<dyn crate::application::services::CourierDispatch>,
    ) -> Self {
        self.dispatch = Some(dispatch);
        self
    }

    #[must_use]
    pub fn with_refund_policy(mut self, policy: RefundPolicy) -> Self {
        self.refund_policy = policy;
        self
    }

    /// A courier reported an exception. Flags the order and records it; moves no
    /// status and no money (D2). A replay finds the flag already set and stops.
    async fn on_exception_raised(
        &self,
        tenant_id: Uuid,
        order_id: Uuid,
        courier_id: Uuid,
        exception_id: Uuid,
        reason: &str,
        device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
    ) -> anyhow::Result<()> {
        let Some(mut order) = self.orders.find_by_id(tenant_id, order_id).await? else {
            tracing::warn!(%order_id, "courier exception for an unknown order");
            return Ok(());
        };
        let replay = order.exception_open_at.is_some() && order.exception_open_id == Some(exception_id);
        if replay || order.is_closed() {
            return Ok(());
        }
        order.exception_raised(exception_id);
        self.orders.save(&order).await?;
        self.append(tenant_id, order_id, event_type::EXCEPTION_RAISED, device_timestamp, Some(courier_id),
                    serde_json::json!({ "exception_id": exception_id, "reason": reason })).await;
        tracing::info!(%order_id, %exception_id, %reason,
            "courier raised a delivery exception; awaiting ops resolution");
        Ok(())
    }

    /// Ops resolved a courier exception. See the two arms below; neither is ever
    /// partially applied in a way a replay cannot finish.
    #[allow(clippy::too_many_arguments)]
    async fn on_exception_resolved(
        &self,
        tenant_id: Uuid,
        order_id: Uuid,
        courier_id: Uuid,
        exception_id: Uuid,
        resolution: &str,
        reason: &str,
        attempt_fee_cents: i64,
    ) -> anyhow::Result<()> {
        let Some(mut order) = self.orders.find_by_id(tenant_id, order_id).await? else {
            tracing::warn!(%order_id, "exception resolution for an unknown order");
            return Ok(());
        };

        match resolution {
            // The courier keeps the job. Money untouched.
            "retry" => {
                if !order.exception_retry(exception_id) {
                    return Ok(());
                }
                self.orders.save(&order).await?;
                self.append(tenant_id, order_id, event_type::EXCEPTION_RETRY, None, Some(courier_id),
                            serde_json::json!({ "exception_id": exception_id })).await;
            }

            "failed" => {
                let newly_failed = order.status != OrderStatus::Failed;
                if let Err(e) = order.fail(reason) {
                    // Delivered or Cancelled: the order already ended another way.
                    // Erroring would make Kafka redeliver a message that can never
                    // succeed, so it is dropped loudly instead.
                    tracing::warn!(%order_id, err = %e, status = order.status.as_str(),
                        "exception resolved as failed on an order that already ended — ignoring");
                    return Ok(());
                }

                // Settle the money BEFORE saving, so a successful refund request is
                // recorded as `RefundPending` in the same write. But a refund
                // failure must NOT stop the failure itself being recorded: the order
                // is saved `Failed` with its payment still `Captured`, and the
                // recovery sweep retries the request until it lands. Bailing out
                // here instead would leave the order `Collecting` with the exception
                // closed in field-ops — the refund trap, exactly.
                if let Err(e) = settle_payment(
                    &mut order, &*self.payments, &*self.telemetry, self.refund_policy,
                    &format!("failed_delivery: {reason}"),
                ).await {
                    tracing::error!(%order_id, err = %e,
                        "order failed but the refund request did not go through — the recovery sweep will retry");
                }

                self.orders.save(&order).await?;

                if newly_failed {
                    self.append(tenant_id, order_id, event_type::ORDER_FAILED, None, Some(courier_id),
                                serde_json::json!({
                                    "exception_id": exception_id, "reason": reason,
                                    "attempt_fee_cents": attempt_fee_cents,
                                })).await;
                    if let Err(e) = self.events.order_failed(&order).await {
                        tracing::error!(err = %e, %order_id, "order.failed publish failed");
                    }
                }
            }

            other => {
                tracing::warn!(%order_id, resolution = other, "unknown exception resolution — ignoring");
            }
        }
        Ok(())
    }

    /// Handle one milestone.
    ///
    /// Every path is idempotent, because the consumer retries a failure and
    /// Kafka is at-least-once: the state machine treats a repeat of the current
    /// transition as a no-op, and a leg is credited once however often it is
    /// asked (the ledger refuses the second).
    ///
    /// Nothing is announced before the order is saved. A failed save runs this
    /// again from the top, and a customer must not hear twice that their order
    /// arrived. A crash between the save and the announcement loses it, which
    /// is the smaller harm.
    pub async fn handle(&self, event: CourierEvent) -> anyhow::Result<()> {
        // field-ops publishes for every product on one topic. Anything not ours
        // is another product's business and is skipped without complaint.
        if let CourierEvent::Unknown = event {
            tracing::warn!("courier event of a kind this build does not know — ignoring (deploy order, R6)");
            return Ok(());
        }
        if event.product() != "omnideliv" {
            return Ok(());
        }

        let tenant_id = event.tenant_id();
        let order_id = event.order_id();

        // The exception pair is handled whole, ahead of the load-and-save every
        // other milestone shares: each arm loads and saves for itself because
        // "nothing to change" must not cost a write.
        match &event {
            CourierEvent::ExceptionRaised { courier_id, exception_id, reason, device_timestamp, .. } => {
                return self.on_exception_raised(
                    tenant_id, order_id, *courier_id, *exception_id, reason, *device_timestamp,
                ).await;
            }
            CourierEvent::ExceptionResolved {
                courier_id, exception_id, resolution, reason, attempt_fee_cents, ..
            } => {
                return self.on_exception_resolved(
                    tenant_id, order_id, *courier_id, *exception_id, resolution, reason, *attempt_fee_cents,
                ).await;
            }
            _ => {}
        }

        let Some(mut order) = self.orders.find_by_id(tenant_id, order_id).await? else {
            // Not an error: field-ops may be replaying an old partition, or the
            // order was cancelled and purged. Logged so a systematic mismatch
            // is visible rather than silent.
            tracing::warn!(%order_id, "courier milestone for an unknown order");
            return Ok(());
        };

        let mut timeline: Vec<TimelineEntry> = Vec::new();
        let mut announce: Option<Announce> = None;

        match event {
            CourierEvent::Assigned { assignment_id, courier_user_id, .. } => {
                // A claim that lost the race with a cancel: the order is over
                // (every restaurant refused, or ops cancelled it), so there is
                // nothing to capture and nothing to collect. Not an error to
                // redeliver forever; the courier holding a dead job is freed.
                if order.status == crate::domain::entities::OrderStatus::Cancelled {
                    tracing::warn!(%order_id, %assignment_id, ?courier_user_id,
                        "a courier claimed an order that is already cancelled — nothing captured, releasing them");
                    if let Some(dispatch) = &self.dispatch {
                        offer_withdrawal::withdraw_or_queue(
                            &*self.orders, &**dispatch, tenant_id, order_id,
                        ).await;
                    }
                    return Ok(());
                }

                // Every restaurant refused before the cancel landed. Capturing
                // here would charge the customer in full for food nobody is
                // making, so the claim cancels the order instead and the courier
                // is released.
                {
                    use crate::application::services::refused_delivery as refused;
                    if refused::decide_refused_delivery(&order) != refused::RefusedDelivery::Nothing {
                        let deps = refused::Deps {
                            orders: &*self.orders, payments: &*self.payments,
                            events: &*self.events, telemetry: &*self.telemetry,
                            dispatch: self.dispatch.as_deref(),
                        };
                        // An error is returned so the event is redelivered and
                        // the void retried; nothing was captured either way.
                        refused::resolve(&deps, &order).await?;
                        tracing::error!(%order_id, %assignment_id, ?courier_user_id,
                            "a courier claimed an order every restaurant refused — cancelled, nothing captured");
                        return Ok(());
                    }
                }

                order.courier_claimed(assignment_id, courier_user_id)?;

                // The "capture" half of authorize-then-capture-or-void: a
                // courier accepting the job is exactly the signal that turns
                // a ring-fenced hold into money actually taken. Only ever
                // runs for an `Online` order still `Authorized` — a `Cod`
                // order's `payment_status` never leaves `Pending`, so this is
                // a no-op for every order today behaves identically for.
                //
                // Deliberately BEFORE `self.orders.save` below, mirroring the
                // `Collected` arm's credit-before-advance rule: if the
                // gateway call fails, bail out of `handle` before saving so
                // this whole `Assigned` event is retried, rather than
                // persisting a `Collecting` order whose money is
                // still merely ring-fenced.
                if order.payment_method == PaymentMethod::Online
                    && order.payment_status == PaymentStatus::Authorized
                {
                    let intent_id = order.payment_intent_id.ok_or_else(|| {
                        anyhow::anyhow!(
                            "order {order_id} is authorized with no payment_intent_id — cannot capture"
                        )
                    })?;
                    // The whole basket. A courier accepting the job commits every leg;
                    // the partial path is the acceptance barrier, not this one.
                    self.payments.capture(intent_id, None).await?;
                    order.payment_captured()?;
                    timeline.push(TimelineEntry {
                        kind: event_type::PAYMENT_CAPTURED, device_timestamp: None, actor_id: None,
                        payload: serde_json::json!({ "intent_id": intent_id }),
                    });
                }

                timeline.push(TimelineEntry {
                    kind: event_type::COURIER_CLAIMED, device_timestamp: None, actor_id: None,
                    payload: serde_json::json!({ "assignment_id": assignment_id }),
                });
            }

            CourierEvent::Arrived { stop_ref, courier_id, device_timestamp, .. } => {
                // No status change. Arrival is progress a tracking screen shows
                // well and a lifecycle transition would show badly — a courier
                // parked outside is not a collection. Recorded so the timeline
                // can render it and so SLA maths has the device clock.
                timeline.push(TimelineEntry {
                    kind: event_type::COURIER_ARRIVED, device_timestamp, actor_id: Some(courier_id),
                    payload: serde_json::json!({ "stop_ref": stop_ref }),
                });
            }

            CourierEvent::Collected { vendor_id, courier_id, device_timestamp, .. } => {
                let Some(leg) = order.legs.iter().find(|l| l.vendor_id == vendor_id).cloned() else {
                    tracing::warn!(%order_id, %vendor_id, "collection for a vendor not on this order");
                    return Ok(());
                };

                // A redelivery must not credit the vendor twice. It may still
                // owe the order its move: see below.
                let redelivery = leg.status == LegStatus::PickedUp;

                // Anything that is not still awaiting the courier has no
                // collection to record: it was refused, it broke, it was
                // served at a table, or it is already settled. Crediting any
                // of those pays for goods that never passed to a courier.
                if !redelivery && !leg.status.blocks_collection() {
                    tracing::warn!(
                        %order_id, %vendor_id, status = leg.status.as_str(),
                        "collection event for a leg not awaiting collection — not crediting",
                    );
                    return Ok(());
                }

                let (vendor_payout, leg_id) =
                    (leg.goods_subtotal_cents - leg.commission_cents, leg.id);

                // The leg and its credit commit together, and only while the leg
                // still awaits the courier: a store refusing at the same moment
                // wins or loses as a whole.
                if !redelivery && !self.collect_leg(tenant_id, order_id, &leg).await? {
                    tracing::warn!(%order_id, %vendor_id,
                        "the leg moved before the collection was recorded — not crediting");
                    return Ok(());
                }

                // Read again: another leg may have moved meanwhile.
                order = self.orders.find_by_id(tenant_id, order_id).await?
                    .ok_or_else(|| anyhow::anyhow!("order {order_id} vanished"))?;
                if let Some(l) = order.legs.iter_mut()
                    .find(|l| l.id == leg_id && l.status != LegStatus::PickedUp)
                {
                    l.mark_picked_up();
                }

                // Only advances once every leg is resolved; still-pending legs
                // leave the order in Collecting, which is correct.
                let moved = order.status == OrderStatus::Collecting
                    && order.all_legs_collected().is_ok();
                // A redelivery that moves nothing was handled the first time.
                if redelivery && !moved {
                    return Ok(());
                }
                let (period, payout_cents) = (current_period(), vendor_payout);

                announce = Some(Announce::LegPickedUp { vendor_id, period, payout_cents });
                timeline.push(TimelineEntry {
                    kind: event_type::LEG_PICKED_UP, device_timestamp, actor_id: Some(courier_id),
                    payload: serde_json::json!({ "vendor_id": vendor_id, "leg_id": leg_id }),
                });
            }

            CourierEvent::Delivered { courier_id, device_timestamp, .. } => {
                // A duplicate is a retry, not a failure — see `apply_delivered`.
                // Returning early also skips the publish below, so a customer
                // cannot be told twice that their order arrived.
                if !apply_delivered(&mut order)? {
                    return Ok(());
                }

                announce = Some(Announce::Delivered);
                timeline.push(TimelineEntry {
                    kind: event_type::ORDER_DELIVERED, device_timestamp, actor_id: Some(courier_id),
                    payload: serde_json::json!({}),
                });
            }
            // Returned early above, before the order is even loaded.
            CourierEvent::ExceptionRaised { .. }
            | CourierEvent::ExceptionResolved { .. }
            | CourierEvent::Unknown => return Ok(()),
        }

        self.orders.save(&order).await?;

        // From here on nothing may return an error: the order is saved, and a
        // retry would find its work done and announce nothing.
        for e in timeline {
            self.append(tenant_id, order_id, e.kind, e.device_timestamp, e.actor_id, e.payload).await;
        }
        match announce {
            Some(Announce::LegPickedUp { vendor_id, period, payout_cents }) => {
                if let Err(e) = self.events
                    .vendor_leg_picked_up(tenant_id, order_id, vendor_id, payout_cents).await
                {
                    tracing::error!(err = %e, %order_id, %vendor_id, "vendor.leg.picked_up publish failed");
                }
                if let Err(e) = self.events
                    .vendor_payout_accrued(tenant_id, vendor_id, &period, payout_cents).await
                {
                    tracing::error!(err = %e, %order_id, %vendor_id, "vendor.payout.accrued publish failed");
                }
            }
            Some(Announce::Delivered) => {
                if let Err(e) = self.events.order_delivered(&order).await {
                    tracing::error!(err = %e, %order_id, "order.delivered publish failed");
                }
            }
            None => {}
        }
        Ok(())
    }

    /// `false` when the leg no longer awaited the courier; nothing is written.
    async fn collect_leg(
        &self,
        tenant_id: Uuid,
        order_id: Uuid,
        leg: &VendorLeg,
    ) -> anyhow::Result<bool> {
        let period = current_period();
        let mut ledger = match self.ledgers.find_open(tenant_id, leg.vendor_id, &period).await? {
            Some(l) => l,
            None => VendorLedger::open(tenant_id, leg.vendor_id, period),
        };

        ledger.credit_leg(leg.goods_subtotal_cents, leg.commission_cents, order_id, leg.id);
        self.ledgers.save_collection(&ledger, leg.id).await
    }

    /// Telemetry is best-effort: losing a timeline entry is bad, but refusing a
    /// collection because the timeline write failed would strand the order and
    /// leave the vendor credited with no matching state.
    async fn append(
        &self,
        tenant_id: Uuid,
        order_id: Uuid,
        event_type: &str,
        device_timestamp: Option<chrono::DateTime<chrono::Utc>>,
        actor_id: Option<Uuid>,
        payload: serde_json::Value,
    ) {
        let e = TelemetryEvent::new(tenant_id, order_id, event_type, device_timestamp, actor_id, payload);
        if let Err(err) = self.telemetry.append(&e).await {
            tracing::error!(err = %err, %order_id, event_type, "telemetry append failed");
        }
    }
}

/// ISO week, e.g. `2026-W32`. Payout periods are weekly.
use crate::domain::entities::current_period;

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire contract with field-ops. If either side renames a variant the
    /// other stops seeing milestones entirely, and the failure is silent — the
    /// consumer simply never matches.
    #[test]
    fn the_wire_tags_match_field_ops() {
        let raw = serde_json::json!({
            "event": "collected",
            "tenant_id": Uuid::nil(), "product": "omnideliv", "external_ref": Uuid::nil(),
            "courier_id": Uuid::nil(), "vendor_id": Uuid::nil(), "device_timestamp": null
        });
        let e: CourierEvent = serde_json::from_value(raw).expect("must parse");
        assert!(matches!(e, CourierEvent::Collected { .. }));
    }

    #[test]
    fn an_exception_report_parses_rather_than_hitting_the_skip_log() {
        let raw = serde_json::json!({
            "event": "exception_raised",
            "tenant_id": Uuid::nil(), "product": "omnideliv", "external_ref": Uuid::nil(),
            "courier_id": Uuid::nil(), "exception_id": Uuid::nil(),
            "reason": "customer_unreachable", "device_timestamp": null
        });
        let e: CourierEvent = serde_json::from_value(raw).expect("must parse");
        assert!(matches!(e, CourierEvent::ExceptionRaised { .. }));
    }

    /// The wire contract with field-ops' `ExceptionResolved` (workstream A1),
    /// field for field. A rename on either side would drop every resolution.
    #[test]
    fn an_exception_resolution_parses_with_every_field_field_ops_sends() {
        let raw = serde_json::json!({
            "event": "exception_resolved",
            "tenant_id": Uuid::nil(), "product": "omnideliv", "external_ref": Uuid::nil(),
            "courier_id": Uuid::nil(), "exception_id": Uuid::nil(), "assignment_id": Uuid::nil(),
            "resolution": "failed", "reason": "customer_unreachable", "attempt_fee_cents": 2900
        });
        match serde_json::from_value::<CourierEvent>(raw).expect("must parse") {
            CourierEvent::ExceptionResolved { resolution, reason, attempt_fee_cents, .. } => {
                assert_eq!(resolution, "failed");
                assert_eq!(reason, "customer_unreachable");
                assert_eq!(attempt_fee_cents, 2_900);
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    /// R6. `#[serde(other)]` on an internally tagged enum: an `event` this build
    /// has never heard of must deserialize to `Unknown`, extra fields and all,
    /// instead of failing.
    #[test]
    fn an_unknown_event_deserializes_to_unknown() {
        let raw = serde_json::json!({
            "event": "something_field_ops_adds_next_quarter",
            "tenant_id": Uuid::nil(), "product": "omnideliv", "external_ref": Uuid::nil(),
            "some_new_field": { "nested": true }
        });
        let e: CourierEvent = serde_json::from_value(raw).expect("an unknown event must still parse");
        assert!(matches!(e, CourierEvent::Unknown), "got {e:?}");
    }

    /// The other half of that guarantee: the known variants are not swallowed by
    /// the catch-all.
    #[test]
    fn known_events_are_not_swallowed_by_the_catch_all() {
        let raw = serde_json::json!({
            "event": "delivered",
            "tenant_id": Uuid::nil(), "product": "omnideliv", "external_ref": Uuid::nil(),
            "courier_id": Uuid::nil(), "device_timestamp": null
        });
        let e: CourierEvent = serde_json::from_value(raw).unwrap();
        assert!(matches!(e, CourierEvent::Delivered { .. }));
    }

    #[test]
    fn another_products_events_are_not_ours() {
        let raw = serde_json::json!({
            "event": "delivered",
            "tenant_id": Uuid::nil(), "product": "logistics", "external_ref": Uuid::nil(),
            "courier_id": Uuid::nil(), "device_timestamp": null
        });
        let e: CourierEvent = serde_json::from_value(raw).expect("must parse");
        assert_eq!(e.product(), "logistics");
    }

    use crate::domain::entities::VendorLeg;

    /// An order carried to Delivered entirely by legitimate transitions, so the
    /// duplicate under test is the only irregular thing about it.
    fn delivered_order() -> Order {
        const TENANT: Uuid = Uuid::from_u128(1);

        let leg = VendorLeg::settle(TENANT, Uuid::new_v4(), 10_000, 1_500);
        let mut o = Order::place(
            TENANT,
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            vec![leg],
            4_900,
            0,
            3_500,
            14.5547,
            121.0244,
        );

        o.courier_claimed(Uuid::new_v4(), None).unwrap();
        o.legs[0].mark_picked_up();
        o.all_legs_collected().unwrap();
        o.delivered().unwrap();
        o
    }

    /// The sibling branch, `Collected`, has had this since it was written. A
    /// courier's offline queue retrying a delivery whose response was lost
    /// republishes `Delivered`, and a consumer that errors on it turns an
    /// ordinary retry into a failed message.
    #[test]
    fn a_second_delivered_on_a_delivered_order_is_ignored_not_an_error() {
        let mut order = delivered_order();
        assert_eq!(order.status, OrderStatus::Delivered);

        let outcome = apply_delivered(&mut order);

        assert!(outcome.is_ok(), "a duplicate Delivered must not error");
        assert!(!outcome.unwrap(), "and must report that it changed nothing");
        assert_eq!(order.status, OrderStatus::Delivered);
    }

    /// The first one still has to work — an idempotence guard that swallows
    /// the real transition would pass the test above and break delivery.
    #[test]
    fn the_first_delivered_advances_the_order() {
        let mut order = delivered_order();
        // Rewind to the state field-ops' first Delivered actually arrives in.
        order.status = OrderStatus::Delivering;
        order.delivered_at = None;

        assert!(apply_delivered(&mut order).unwrap(), "the first one changes state");
        assert_eq!(order.status, OrderStatus::Delivered);
        assert!(order.delivered_at.is_some());
    }

    /// A refusal publishes no courier event, so nothing else moves the order on
    /// when the last uncollected store refuses.
    #[test]
    fn delivered_is_accepted_when_the_last_uncollected_store_refused() {
        let mut order = delivered_order();
        order.status = OrderStatus::Collecting;
        order.delivered_at = None;
        let mut refused = order.legs[0].clone();
        refused.status = LegStatus::Rejected;
        order.legs.push(refused);

        assert!(apply_delivered(&mut order).unwrap());
        assert_eq!(order.status, OrderStatus::Delivered);
    }

    #[test]
    fn delivered_is_refused_while_a_store_is_waiting_or_nothing_was_collected() {
        for (first, second) in [
            (LegStatus::PickedUp, LegStatus::Ready),
            (LegStatus::Rejected, LegStatus::Rejected),
        ] {
            let mut order = delivered_order();
            order.status = OrderStatus::Collecting;
            order.legs.push(order.legs[0].clone());
            order.legs[0].status = first;
            order.legs[1].status = second;

            assert!(apply_delivered(&mut order).is_err());
            assert_eq!(order.status, OrderStatus::Collecting);
        }
    }

    /// Backward compatibility, and it is load-bearing. Messages published
    /// before `courier_user_id` existed are still inside the retention window;
    /// without `serde(default)` they fail to deserialize, and a failed
    /// deserialize takes down every message on that partition, not just the
    /// old one.
    #[test]
    fn an_assigned_event_without_a_courier_user_still_parses() {
        let raw = serde_json::json!({
            "event": "assigned",
            "tenant_id": Uuid::nil(), "product": "omnideliv",
            "external_ref": Uuid::nil(), "courier_id": Uuid::nil(),
            "assignment_id": Uuid::nil()
        });
        let parsed: CourierEvent = serde_json::from_value(raw).expect("must parse without the field");
        match parsed {
            CourierEvent::Assigned { courier_user_id, .. } => assert!(courier_user_id.is_none()),
            other => panic!("wrong variant: {other:?}"),
        }
    }

    #[test]
    fn an_assigned_event_carrying_a_courier_user_reads_it() {
        let user = Uuid::from_u128(77);
        let raw = serde_json::json!({
            "event": "assigned",
            "tenant_id": Uuid::nil(), "product": "omnideliv",
            "external_ref": Uuid::nil(), "courier_id": Uuid::nil(),
            "assignment_id": Uuid::nil(), "courier_user_id": user
        });
        let parsed: CourierEvent = serde_json::from_value(raw).expect("must parse");
        match parsed {
            CourierEvent::Assigned { courier_user_id, .. } => {
                assert_eq!(courier_user_id, Some(user));
            }
            other => panic!("wrong variant: {other:?}"),
        }
    }

    /// Kafka is at-least-once, so a replayed pre-migration `Assigned` must not
    /// erase an identity a later message already established.
    #[test]
    fn a_replayed_event_without_a_courier_does_not_erase_a_known_one() {
        let mut o = delivered_order();
        o.status = OrderStatus::Placed;
        let user = Uuid::from_u128(9);

        o.courier_claimed(Uuid::new_v4(), Some(user)).unwrap();
        assert_eq!(o.courier_user_id, Some(user));

        // The replay: same transition, no user id.
        o.courier_claimed(Uuid::new_v4(), None).unwrap();
        assert_eq!(o.courier_user_id, Some(user), "a replay must not blank the courier");
    }

    #[test]
    fn the_period_is_an_iso_week() {
        let p = current_period();
        assert!(p.contains("-W"), "got {p}");
        assert_eq!(p.len(), 8, "YYYY-Wnn, got {p}");
    }
}

#[cfg(test)]
mod capture_on_acceptance {
    use super::*;
    use std::sync::Mutex;

    use crate::domain::entities::{PaymentMethod, PaymentStatus, VendorLeg, VendorLedger};
    use crate::domain::repositories::LedgerPeriod;

    const TENANT: Uuid = Uuid::from_u128(1);

    #[derive(Default)]
    struct Orders(Mutex<Vec<Order>>, std::sync::atomic::AtomicBool);
    impl Orders {
        /// The next save fails, once: a database blip.
        fn fail_next_save(&self) { self.1.store(true, std::sync::atomic::Ordering::SeqCst); }
    }
    #[async_trait::async_trait]
    impl OrderRepository for Orders {
        async fn save(&self, o: &Order) -> anyhow::Result<()> {
            if self.1.swap(false, std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("connection reset");
            }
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
        async fn cancel_refused_delivery(&self, _t: Uuid, id: Uuid, voided: bool) -> anyhow::Result<bool> {
            let mut list = self.0.lock().unwrap();
            let Some(o) = list.iter_mut().find(|o| o.id == id) else { return Ok(false) };
            if !matches!(o.status, OrderStatus::Placed | OrderStatus::AwaitingCourier) {
                return Ok(false);
            }
            o.status = OrderStatus::Cancelled;
            if voided {
                o.payment_status = PaymentStatus::Voided;
            }
            Ok(true)
        }
    }

    struct NoopLedgers;
    #[async_trait::async_trait]
    impl VendorLedgerRepository for NoopLedgers {
        async fn find_open(&self, _t: Uuid, _v: Uuid, _p: &str) -> anyhow::Result<Option<VendorLedger>> { Ok(None) }
        async fn list_recent(&self, _t: Uuid, _v: Uuid, _l: i64) -> anyhow::Result<Vec<LedgerPeriod>> { Ok(vec![]) }
        async fn save(&self, _l: &VendorLedger) -> anyhow::Result<()> { Ok(()) }
        async fn leg_credited(&self, _t: Uuid, _l: Uuid) -> anyhow::Result<bool> { Ok(false) }
    }

    /// Unlike `NoopLedgers`, records every `save` so a test can assert a
    /// vendor was — or, more importantly, was not — credited at all.
    #[derive(Default)]
    struct Ledgers {
        credit_calls: Mutex<Vec<Uuid>>,
    }
    #[async_trait::async_trait]
    impl VendorLedgerRepository for Ledgers {
        async fn find_open(&self, _t: Uuid, _v: Uuid, _p: &str) -> anyhow::Result<Option<VendorLedger>> { Ok(None) }
        async fn list_recent(&self, _t: Uuid, _v: Uuid, _l: i64) -> anyhow::Result<Vec<LedgerPeriod>> { Ok(vec![]) }
        async fn save(&self, l: &VendorLedger) -> anyhow::Result<()> {
            self.credit_calls.lock().unwrap().push(l.vendor_id);
            Ok(())
        }
        async fn leg_credited(&self, _t: Uuid, _l: Uuid) -> anyhow::Result<bool> { Ok(false) }
    }

    struct NoopTelemetry;
    #[async_trait::async_trait]
    impl TelemetryRepository for NoopTelemetry {
        async fn append(&self, _e: &TelemetryEvent) -> anyhow::Result<()> { Ok(()) }
        async fn timeline(&self, _t: Uuid, _o: Uuid) -> anyhow::Result<Vec<TelemetryEvent>> { Ok(vec![]) }
    }

    struct NoopEvents;
    #[async_trait::async_trait]
    impl crate::infrastructure::messaging::OrderEvents for NoopEvents {
        async fn order_placed(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_delivered(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_cancelled(&self, _o: &Order, _r: &str) -> anyhow::Result<()> { Ok(()) }
        async fn order_failed(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_refunded(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn basket_proposed(&self, _: Uuid, _: Uuid, _: Uuid, _: usize) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_leg_picked_up(&self, _: Uuid, _: Uuid, _: Uuid, _: i64) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_payout_accrued(&self, _: Uuid, _: Uuid, _: &str, _: i64) -> anyhow::Result<()> { Ok(()) }
    }

    /// Records which ending events were published, by name.
    #[derive(Default)]
    struct RecEvents(Mutex<Vec<&'static str>>, Mutex<Vec<(&'static str, Uuid, i64)>>);
    #[async_trait::async_trait]
    impl crate::infrastructure::messaging::OrderEvents for RecEvents {
        async fn order_placed(&self, _o: &Order) -> anyhow::Result<()> { Ok(()) }
        async fn order_delivered(&self, _o: &Order) -> anyhow::Result<()> {
            self.0.lock().unwrap().push("delivered"); Ok(())
        }
        async fn order_cancelled(&self, _o: &Order, _r: &str) -> anyhow::Result<()> {
            self.0.lock().unwrap().push("cancelled"); Ok(())
        }
        async fn order_failed(&self, _o: &Order) -> anyhow::Result<()> {
            self.0.lock().unwrap().push("failed"); Ok(())
        }
        async fn order_refunded(&self, _o: &Order) -> anyhow::Result<()> {
            self.0.lock().unwrap().push("refunded"); Ok(())
        }
        async fn basket_proposed(&self, _: Uuid, _: Uuid, _: Uuid, _: usize) -> anyhow::Result<()> { Ok(()) }
        async fn vendor_leg_picked_up(&self, _: Uuid, _: Uuid, v: Uuid, p: i64) -> anyhow::Result<()> {
            self.1.lock().unwrap().push(("leg_picked_up", v, p)); Ok(())
        }
        async fn vendor_payout_accrued(&self, _: Uuid, v: Uuid, period: &str, a: i64) -> anyhow::Result<()> {
            assert!(period.contains("-W"), "period is an ISO week, got {period}");
            self.1.lock().unwrap().push(("payout_accrued", v, a)); Ok(())
        }
    }

    #[derive(Default)]
    struct Payments {
        capture_calls: Mutex<Vec<Uuid>>,
        void_calls:    Mutex<Vec<Uuid>>,
        /// (intent, amount, reason) per refund request.
        refund_calls:  Mutex<Vec<(Uuid, Option<i64>, String)>>,
        /// While set, every refund request fails — payments is down.
        refund_fails:  std::sync::atomic::AtomicBool,
    }
    impl Payments {
        fn refunds(&self) -> usize { self.refund_calls.lock().unwrap().len() }
        fn calls(&self) -> usize {
            self.capture_calls.lock().unwrap().len() + self.void_calls.lock().unwrap().len() + self.refunds()
        }
    }
    #[async_trait::async_trait]
    impl crate::application::services::order_payments::OrderPayments for Payments {
        async fn authorize(&self, _t: Uuid, _o: Uuid, _a: i64, _c: &str, _r: &str)
            -> anyhow::Result<crate::application::services::order_payments::AuthorizedIntent> {
            unreachable!("this handler never opens a new authorization")
        }
        async fn capture(&self, intent_id: Uuid, _amount_cents: Option<i64>) -> anyhow::Result<()> {
            self.capture_calls.lock().unwrap().push(intent_id);
            Ok(())
        }
        async fn void(&self, intent_id: Uuid) -> anyhow::Result<()> {
            self.void_calls.lock().unwrap().push(intent_id);
            Ok(())
        }
        async fn refund(&self, intent_id: Uuid, amount_cents: Option<i64>, reason: &str) -> anyhow::Result<()> {
            self.refund_calls.lock().unwrap().push((intent_id, amount_cents, reason.to_string()));
            if self.refund_fails.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("payments unreachable");
            }
            Ok(())
        }
    }

    fn authorized_online_order() -> (Order, Uuid) {
        let leg = VendorLeg::settle(TENANT, Uuid::new_v4(), 34_000, 1_500);
        let mut o = Order::place(
            TENANT, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![leg], 7_900, 4_000, 5_800, 14.5995, 120.9842,
        );
        let prepaid = o.grand_total_cents;
        o = o.with_payment(PaymentMethod::Online, prepaid);
        let intent_id = Uuid::new_v4();
        o.payment_authorized(intent_id).unwrap();
        (o, intent_id)
    }

    fn handler(orders: Arc<Orders>, payments: Arc<Payments>) -> CourierMilestoneHandler {
        CourierMilestoneHandler::new(orders, Arc::new(NoopLedgers), Arc::new(NoopTelemetry),
                                      Arc::new(NoopEvents), payments)
    }

    /// The signal this whole feature turns on: field-ops' `Assigned` event —
    /// not `dispatch.offer`'s return value — is what actually means a courier
    /// took the job. That is exactly when a prepaid order's ring-fenced hold
    /// must become a real capture.
    #[tokio::test]
    async fn a_courier_accepting_an_authorized_order_captures_the_hold_exactly_once() {
        let (order, intent_id) = authorized_online_order();
        let order_id = order.id;
        let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
        let payments = Arc::new(Payments::default());
        let h = handler(orders.clone(), payments.clone());

        h.handle(CourierEvent::Assigned {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
            courier_id: Uuid::new_v4(), assignment_id: Uuid::new_v4(), courier_user_id: None,
        }).await.unwrap();

        assert_eq!(payments.capture_calls.lock().unwrap().as_slice(), &[intent_id]);
        let saved = orders.0.lock().unwrap().iter().find(|o| o.id == order_id).cloned().unwrap();
        assert_eq!(saved.payment_status, PaymentStatus::Captured);
        assert_eq!(saved.status, OrderStatus::Collecting);
    }

    /// The money bug option A closes: a courier claiming an online order every
    /// restaurant refused used to capture the whole basket for food nobody was
    /// making. Now the claim captures nothing, voids the hold and cancels.
    #[tokio::test]
    async fn a_claim_on_an_order_every_restaurant_refused_captures_nothing_and_cancels() {
        let (mut order, _intent_id) = authorized_online_order();
        for l in &mut order.legs {
            l.status = LegStatus::Rejected;
        }
        let order_id = order.id;
        let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
        let payments = Arc::new(Payments::default());
        let h = handler(orders.clone(), payments.clone());

        h.handle(CourierEvent::Assigned {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
            courier_id: Uuid::new_v4(), assignment_id: Uuid::new_v4(), courier_user_id: None,
        }).await.unwrap();

        assert!(payments.capture_calls.lock().unwrap().is_empty(), "never charge for refused food");
        assert_eq!(payments.void_calls.lock().unwrap().len(), 1);
        let saved = orders.0.lock().unwrap().iter().find(|o| o.id == order_id).cloned().unwrap();
        assert_eq!(saved.status, OrderStatus::Cancelled);
        assert_eq!(saved.payment_status, PaymentStatus::Voided);
    }

    /// A claim landing after the order was already cancelled is acknowledged,
    /// not redelivered forever, and moves no money.
    #[tokio::test]
    async fn a_claim_on_a_cancelled_order_is_acknowledged_without_capturing() {
        let (mut order, _intent_id) = authorized_online_order();
        order.cancel().unwrap();
        let order_id = order.id;
        let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
        let payments = Arc::new(Payments::default());
        let h = handler(orders.clone(), payments.clone());

        h.handle(CourierEvent::Assigned {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
            courier_id: Uuid::new_v4(), assignment_id: Uuid::new_v4(), courier_user_id: None,
        }).await.unwrap();

        assert!(payments.capture_calls.lock().unwrap().is_empty());
        let saved = orders.0.lock().unwrap().iter().find(|o| o.id == order_id).cloned().unwrap();
        assert_eq!(saved.status, OrderStatus::Cancelled);
    }

    /// Field-ops' withdraw, as the handler sees it.
    #[derive(Default)]
    struct Withdrawn(Mutex<Vec<Uuid>>);
    #[async_trait::async_trait]
    impl crate::application::services::CourierDispatch for Withdrawn {
        async fn offer(&self, _: Uuid, _: Uuid, _: f64, _: f64, _: f64, _: i64, _: i64, _: i64,
                       _: Option<serde_json::Value>, _: Vec<Uuid>) -> anyhow::Result<Vec<Uuid>> {
            unreachable!("never offers")
        }
        async fn withdraw(&self, _: Uuid, order_id: Uuid) -> anyhow::Result<u64> {
            self.0.lock().unwrap().push(order_id);
            Ok(0)
        }
    }

    /// The order ended while the claim was on its way: the courier is freed.
    #[tokio::test]
    async fn a_claim_on_an_ended_order_frees_the_courier() {
        let (mut cancelled, _) = authorized_online_order();
        cancelled.cancel().unwrap();
        let (mut refused, _) = authorized_online_order();
        refused.legs.iter_mut().for_each(|l| l.status = LegStatus::Rejected);

        for order in [cancelled, refused] {
            let order_id = order.id;
            let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
            let withdrawn = Arc::new(Withdrawn::default());
            let h = handler(orders, Arc::new(Payments::default())).with_dispatch(withdrawn.clone());

            h.handle(CourierEvent::Assigned {
                tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
                courier_id: Uuid::new_v4(), assignment_id: Uuid::new_v4(), courier_user_id: None,
            }).await.unwrap();

            assert_eq!(withdrawn.0.lock().unwrap().as_slice(), &[order_id]);
        }
    }

    /// Kafka redelivers `Assigned` at least once — a second delivery for the
    /// same order must not call the gateway a second time. The guard is
    /// `payment_status == Authorized`, which is already `Captured` by then.
    #[tokio::test]
    async fn a_redelivered_assigned_event_does_not_capture_twice() {
        let (order, _intent_id) = authorized_online_order();
        let order_id = order.id;
        let assignment_id = Uuid::new_v4();
        let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
        let payments = Arc::new(Payments::default());
        let h = handler(orders.clone(), payments.clone());

        let event = || CourierEvent::Assigned {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
            courier_id: Uuid::new_v4(), assignment_id, courier_user_id: None,
        };

        h.handle(event()).await.unwrap();
        h.handle(event()).await.unwrap();

        assert_eq!(payments.capture_calls.lock().unwrap().len(), 1, "capture must fire exactly once");
    }

    /// A COD order's `payment_status` never leaves `Pending` — the capture
    /// branch must not fire, and the gateway must never be called.
    #[tokio::test]
    async fn a_cod_order_never_touches_the_gateway_on_assignment() {
        let leg = VendorLeg::settle(TENANT, Uuid::new_v4(), 34_000, 1_500);
        let order = Order::place(
            TENANT, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![leg], 7_900, 4_000, 5_800, 14.5995, 120.9842,
        );
        let order_id = order.id;
        let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
        let payments = Arc::new(Payments::default());
        let h = handler(orders.clone(), payments.clone());

        h.handle(CourierEvent::Assigned {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
            courier_id: Uuid::new_v4(), assignment_id: Uuid::new_v4(), courier_user_id: None,
        }).await.unwrap();

        assert!(payments.capture_calls.lock().unwrap().is_empty(), "COD must never call the gateway");
        let saved = orders.0.lock().unwrap().iter().find(|o| o.id == order_id).cloned().unwrap();
        assert_eq!(saved.status, OrderStatus::Collecting, "the courier claim itself is unaffected");
    }

    /// The guard `Collected` relies on: a late or out-of-order collection
    /// event for a leg the vendor already `Rejected` must not resurrect it as
    /// `PickedUp` and must not credit the vendor's ledger. This is the
    /// highest-stakes assertion in the file — a regression here is a store
    /// paid for goods it refused to hand over.
    #[tokio::test]
    async fn a_collection_event_for_a_rejected_leg_is_not_credited() {
        let vendor_id = Uuid::new_v4();
        let mut leg = VendorLeg::settle(TENANT, vendor_id, 1_000, 1_500);
        leg.status = LegStatus::Rejected;
        let order = Order::place(
            TENANT, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![leg], 0, 0, 0, 14.5995, 120.9842,
        );
        let order_id = order.id;
        let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
        let ledgers = Arc::new(Ledgers::default());
        let h = CourierMilestoneHandler::new(
            orders.clone(), ledgers.clone(), Arc::new(NoopTelemetry),
            Arc::new(NoopEvents), Arc::new(Payments::default()),
        );

        h.handle(CourierEvent::Collected {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
            courier_id: Uuid::new_v4(), vendor_id, device_timestamp: None,
        }).await.unwrap();

        assert!(
            ledgers.credit_calls.lock().unwrap().is_empty(),
            "a rejected leg must never be credited",
        );
        let saved = orders.0.lock().unwrap().iter().find(|o| o.id == order_id).cloned().unwrap();
        assert_eq!(
            saved.legs[0].status, LegStatus::Rejected,
            "the leg status must not be overwritten by a stray collection event",
        );
    }

    /// A first collection publishes both vendor events once, vendor-keyed data
    /// carrying the net payout; Kafka's redelivery publishes nothing more.
    #[tokio::test]
    async fn a_collection_publishes_the_vendor_events_once_and_not_on_replay() {
        let vendor_id = Uuid::new_v4();
        let leg = VendorLeg::settle(TENANT, vendor_id, 34_000, 1_500); // 5_100 commission
        let order = Order::place(
            TENANT, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![leg], 7_900, 4_000, 5_800, 14.5995, 120.9842,
        );
        let order_id = order.id;
        let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
        let events = Arc::new(RecEvents::default());
        let h = CourierMilestoneHandler::new(
            orders.clone(), Arc::new(NoopLedgers), Arc::new(NoopTelemetry),
            events.clone(), Arc::new(Payments::default()),
        );
        let collected = || CourierEvent::Collected {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
            courier_id: Uuid::new_v4(), vendor_id, device_timestamp: None,
        };

        h.handle(collected()).await.unwrap();
        h.handle(collected()).await.unwrap();

        assert_eq!(
            events.1.lock().unwrap().as_slice(),
            &[("leg_picked_up", vendor_id, 28_900), ("payout_accrued", vendor_id, 28_900)],
        );
    }

    // ── a failed save, then the consumer's retry ────────────────────────────

    #[tokio::test]
    async fn a_delivery_whose_save_failed_is_announced_once_by_the_retry() {
        let mut order = captured_order();
        order.status = OrderStatus::Delivering;
        let rig = Rig::new(order);
        let event = || CourierEvent::Delivered {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: rig.order_id,
            courier_id: Uuid::new_v4(), device_timestamp: None,
        };

        rig.orders.fail_next_save();
        rig.handler.handle(event()).await.expect_err("the save failed");
        assert!(rig.events.0.lock().unwrap().is_empty(), "announced before it was saved");
        assert_eq!(rig.timeline.count(event_type::ORDER_DELIVERED), 0);

        rig.handler.handle(event()).await.unwrap();
        assert_eq!(rig.order().status, OrderStatus::Delivered);
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &["delivered"]);
        assert_eq!(rig.timeline.count(event_type::ORDER_DELIVERED), 1);
    }

    /// The retry asks the ledger to credit the same leg again. Refusing that is
    /// `PgVendorLedgerRepository::save`'s job (tests/vendor_ledger_save.rs).
    #[tokio::test]
    async fn a_collection_whose_save_failed_is_finished_by_the_retry() {
        let order = captured_order();
        let vendor_id = order.legs[0].vendor_id;
        let rig = Rig::new(order);
        let event = || CourierEvent::Collected {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: rig.order_id,
            courier_id: Uuid::new_v4(), vendor_id, device_timestamp: None,
        };

        rig.orders.fail_next_save();
        rig.handler.handle(event()).await.expect_err("the save failed");
        assert!(rig.events.1.lock().unwrap().is_empty(), "announced before it was saved");

        rig.handler.handle(event()).await.unwrap();
        assert_eq!(rig.order().legs[0].status, LegStatus::PickedUp);
        assert_eq!(rig.order().status, OrderStatus::Delivering);
        assert_eq!(
            rig.events.1.lock().unwrap().iter().map(|e| e.0).collect::<Vec<_>>(),
            ["leg_picked_up", "payout_accrued"],
        );
        assert_eq!(rig.timeline.count(event_type::LEG_PICKED_UP), 1);
    }

    /// Payments treats the second capture as already done.
    #[tokio::test]
    async fn an_assignment_whose_save_failed_is_finished_by_the_retry() {
        let (order, intent_id) = authorized_online_order();
        let rig = Rig::new(order);
        let assignment_id = Uuid::new_v4();
        let event = || CourierEvent::Assigned {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: rig.order_id,
            courier_id: Uuid::new_v4(), assignment_id, courier_user_id: None,
        };

        rig.orders.fail_next_save();
        rig.handler.handle(event()).await.expect_err("the save failed");
        assert_eq!(rig.timeline.count(event_type::PAYMENT_CAPTURED), 0);

        rig.handler.handle(event()).await.unwrap();
        assert_eq!(rig.order().payment_status, PaymentStatus::Captured);
        assert_eq!(rig.order().courier_task_id, Some(assignment_id));
        assert_eq!(
            rig.payments.capture_calls.lock().unwrap().as_slice(), &[intent_id, intent_id],
            "the same intent, which is what makes the repeat harmless",
        );
        assert_eq!(rig.timeline.count(event_type::PAYMENT_CAPTURED), 1);
        assert_eq!(rig.timeline.count(event_type::COURIER_CLAIMED), 1);
    }

    // ── courier exceptions: flag, resolve, refund ───────────────────────────

    /// A timeline that remembers what it was told.
    #[derive(Default)]
    struct RecTelemetry(Mutex<Vec<String>>);
    impl RecTelemetry {
        fn count(&self, kind: &str) -> usize { self.0.lock().unwrap().iter().filter(|k| *k == kind).count() }
    }
    #[async_trait::async_trait]
    impl TelemetryRepository for RecTelemetry {
        async fn append(&self, e: &TelemetryEvent) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(e.event_type.clone());
            Ok(())
        }
        async fn timeline(&self, _t: Uuid, _o: Uuid) -> anyhow::Result<Vec<TelemetryEvent>> { Ok(vec![]) }
    }

    struct Rig {
        orders:   Arc<Orders>,
        payments: Arc<Payments>,
        events:   Arc<RecEvents>,
        timeline: Arc<RecTelemetry>,
        handler:  CourierMilestoneHandler,
        order_id: Uuid,
    }

    impl Rig {
        fn new(order: Order) -> Self {
            let order_id = order.id;
            let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
            let payments = Arc::new(Payments::default());
            let events = Arc::new(RecEvents::default());
            let timeline = Arc::new(RecTelemetry::default());
            let handler = CourierMilestoneHandler::new(
                orders.clone(), Arc::new(NoopLedgers), timeline.clone(), events.clone(), payments.clone(),
            );
            Self { orders, payments, events, timeline, handler, order_id }
        }

        fn order(&self) -> Order {
            self.orders.0.lock().unwrap().iter().find(|o| o.id == self.order_id).cloned().unwrap()
        }

        fn raised(&self) -> CourierEvent {
            CourierEvent::ExceptionRaised {
                tenant_id: TENANT, product: "omnideliv".into(), external_ref: self.order_id,
                courier_id: Uuid::new_v4(), exception_id: Uuid::from_u128(5),
                reason: "customer_unreachable".into(), device_timestamp: None,
            }
        }

        fn resolved(&self, resolution: &str) -> CourierEvent {
            CourierEvent::ExceptionResolved {
                tenant_id: TENANT, product: "omnideliv".into(), external_ref: self.order_id,
                courier_id: Uuid::new_v4(), exception_id: Uuid::from_u128(5),
                assignment_id: Uuid::new_v4(), resolution: resolution.into(),
                reason: "customer_unreachable".into(), attempt_fee_cents: 2_900,
            }
        }
    }

    /// An online order a courier has claimed: capture has happened, money is taken.
    fn captured_order() -> Order {
        let (mut o, _intent) = authorized_online_order();
        o.courier_claimed(Uuid::new_v4(), None).unwrap();
        o.payment_captured().unwrap();
        o
    }

    /// D2: an exception report is a flag. Nothing else about the order moves, and
    /// no payment call is made.
    #[tokio::test]
    async fn a_raised_exception_flags_the_order_and_moves_nothing_else() {
        let rig = Rig::new(captured_order());

        rig.handler.handle(rig.raised()).await.unwrap();

        let o = rig.order();
        assert!(o.exception_open_at.is_some());
        assert_eq!(o.status, OrderStatus::Collecting);
        assert_eq!(o.payment_status, PaymentStatus::Captured);
        assert_eq!(rig.payments.calls(), 0, "a claim is not a verdict: no money moves");
        assert_eq!(rig.timeline.count("exception.raised"), 1);
        assert!(rig.events.0.lock().unwrap().is_empty(), "the customer is not told yet");
    }

    #[tokio::test]
    async fn a_replayed_exception_report_is_idempotent() {
        let rig = Rig::new(captured_order());
        rig.handler.handle(rig.raised()).await.unwrap();
        let first = rig.order().exception_open_at;

        rig.handler.handle(rig.raised()).await.unwrap();

        assert_eq!(rig.order().exception_open_at, first, "the first timestamp stands");
        assert_eq!(rig.timeline.count("exception.raised"), 1, "no duplicate timeline entry");
    }

    #[tokio::test]
    async fn resolving_as_retry_clears_the_flag_and_touches_no_money() {
        let rig = Rig::new(captured_order());
        rig.handler.handle(rig.raised()).await.unwrap();

        rig.handler.handle(rig.resolved("retry")).await.unwrap();

        let o = rig.order();
        assert!(o.exception_open_at.is_none());
        assert_eq!(o.status, OrderStatus::Collecting);
        assert_eq!(o.payment_status, PaymentStatus::Captured);
        assert_eq!(rig.payments.calls(), 0);
        assert_eq!(rig.timeline.count("exception.retry"), 1);

        // A replay finds nothing to clear.
        rig.handler.handle(rig.resolved("retry")).await.unwrap();
        assert_eq!(rig.timeline.count("exception.retry"), 1);
    }

    fn with_exception(mut event: CourierEvent, id: u128) -> CourierEvent {
        match &mut event {
            CourierEvent::ExceptionRaised { exception_id, .. }
            | CourierEvent::ExceptionResolved { exception_id, .. } => {
                *exception_id = Uuid::from_u128(id);
            }
            other => panic!("not an exception event: {other:?}"),
        }
        event
    }

    /// Resolutions are re-sent by a sweep, so an old one can land after a
    /// newer report.
    #[tokio::test]
    async fn a_late_retry_leaves_a_newer_exception_open() {
        let rig = Rig::new(captured_order());
        rig.handler.handle(rig.raised()).await.unwrap();
        rig.handler.handle(rig.resolved("retry")).await.unwrap();
        rig.handler.handle(with_exception(rig.raised(), 6)).await.unwrap();

        rig.handler.handle(rig.resolved("retry")).await.unwrap();

        assert!(rig.order().exception_open_at.is_some(), "the newer report is still open");
        assert_eq!(rig.timeline.count("exception.retry"), 1);

        rig.handler.handle(with_exception(rig.resolved("retry"), 6)).await.unwrap();
        assert!(rig.order().exception_open_at.is_none());
    }

    /// The newer report can also arrive before the older resolution does.
    #[tokio::test]
    async fn a_report_raised_while_flagged_takes_over_the_flag() {
        let rig = Rig::new(captured_order());
        rig.handler.handle(rig.raised()).await.unwrap();
        let first = rig.order().exception_open_at;

        rig.handler.handle(with_exception(rig.raised(), 6)).await.unwrap();
        rig.handler.handle(rig.resolved("retry")).await.unwrap();

        assert_eq!(rig.order().exception_open_at, first, "waiting since the first report");
        assert_eq!(rig.timeline.count("exception.raised"), 2);
        assert_eq!(rig.timeline.count("exception.retry"), 0);
    }

    /// Flags raised before the id was kept still clear on any resolution.
    #[tokio::test]
    async fn a_flag_with_no_recorded_exception_id_still_clears_on_retry() {
        let mut order = captured_order();
        order.exception_open_at = Some(chrono::Utc::now());
        let rig = Rig::new(order);

        rig.handler.handle(rig.resolved("retry")).await.unwrap();

        assert!(rig.order().exception_open_at.is_none());
    }

    /// The whole point: a failed delivery on a captured order asks payments for
    /// the full amount back, fails the order, and tells the customer.
    #[tokio::test]
    async fn resolving_as_failed_refunds_a_captured_order_in_full_and_publishes_failed() {
        let order = captured_order();
        let intent = order.payment_intent_id.unwrap();
        let rig = Rig::new(order);
        rig.handler.handle(rig.raised()).await.unwrap();

        rig.handler.handle(rig.resolved("failed")).await.unwrap();

        let o = rig.order();
        assert_eq!(o.status, OrderStatus::Failed);
        assert_eq!(o.failure_reason.as_deref(), Some("customer_unreachable"));
        assert!(o.exception_open_at.is_none(), "resolved, so no longer open");
        assert_eq!(o.payment_status, PaymentStatus::RefundPending);

        let refunds = rig.payments.refund_calls.lock().unwrap().clone();
        assert_eq!(refunds.len(), 1);
        assert_eq!(refunds[0].0, intent);
        assert_eq!(refunds[0].1, None, "None is the full captured amount (R4)");
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &["failed"]);
        assert_eq!(rig.timeline.count("order.failed"), 1);
        assert_eq!(rig.timeline.count("payment.refund_requested"), 1);
    }

    #[tokio::test]
    async fn a_replayed_failed_resolution_neither_refunds_nor_announces_twice() {
        let rig = Rig::new(captured_order());
        rig.handler.handle(rig.resolved("failed")).await.unwrap();
        rig.handler.handle(rig.resolved("failed")).await.unwrap();

        assert_eq!(rig.payments.refunds(), 1, "the refund is asked for once");
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &["failed"], "the customer is told once");
        assert_eq!(rig.order().payment_status, PaymentStatus::RefundPending);
    }

    #[tokio::test]
    async fn resolving_as_failed_voids_an_authorized_hold_instead_of_refunding() {
        let (mut o, intent) = authorized_online_order();
        o.status = OrderStatus::AwaitingCourier;
        let rig = Rig::new(o);

        rig.handler.handle(rig.resolved("failed")).await.unwrap();

        assert_eq!(rig.payments.void_calls.lock().unwrap().as_slice(), &[intent]);
        assert_eq!(rig.payments.refunds(), 0, "nothing was taken, so nothing is refunded");
        let saved = rig.order();
        assert_eq!(saved.payment_status, PaymentStatus::Voided);
        assert_eq!(saved.status, OrderStatus::Failed);
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &["failed"]);
    }

    #[tokio::test]
    async fn resolving_a_cod_order_as_failed_makes_no_payment_call() {
        let leg = VendorLeg::settle(TENANT, Uuid::new_v4(), 34_000, 1_500);
        let mut o = Order::place(
            TENANT, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![leg], 7_900, 4_000, 5_800, 14.5995, 120.9842,
        );
        o.courier_claimed(Uuid::new_v4(), None).unwrap();
        let rig = Rig::new(o);

        rig.handler.handle(rig.resolved("failed")).await.unwrap();

        assert_eq!(rig.payments.calls(), 0, "cash was never collected, so there is nothing to give back");
        assert_eq!(rig.order().status, OrderStatus::Failed);
        assert_eq!(rig.order().payment_status, PaymentStatus::Pending);
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &["failed"]);
    }

    /// A refund that cannot be requested must not undo the failure, and must stay
    /// findable by the recovery sweep: status `failed`, payment still `captured`.
    #[tokio::test]
    async fn a_refund_failure_still_fails_the_order_and_leaves_it_retryable() {
        let rig = Rig::new(captured_order());
        rig.payments.refund_fails.store(true, std::sync::atomic::Ordering::SeqCst);

        rig.handler.handle(rig.resolved("failed")).await
            .expect("a refund failure is the sweep's to retry, not Kafka's to redeliver forever");

        let o = rig.order();
        assert_eq!(o.status, OrderStatus::Failed, "the failure is recorded regardless");
        assert_eq!(o.payment_status, PaymentStatus::Captured, "and the refund is still owed");
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &["failed"]);

        // Payments comes back; a redelivery finishes the job without re-announcing.
        rig.payments.refund_fails.store(false, std::sync::atomic::Ordering::SeqCst);
        rig.handler.handle(rig.resolved("failed")).await.unwrap();
        assert_eq!(rig.order().payment_status, PaymentStatus::RefundPending);
        assert_eq!(rig.events.0.lock().unwrap().as_slice(), &["failed"]);
    }

    /// Once ops has failed an order, a late delivery changes nothing: no
    /// status, no store or courier credit, no payment call, no announcement.
    #[tokio::test]
    async fn a_late_delivery_after_a_failed_resolution_moves_nothing() {
        let order = captured_order();
        let order_id = order.id;
        let orders = Arc::new(Orders(Mutex::new(vec![order]), Default::default()));
        let ledgers = Arc::new(Ledgers::default());
        let payments = Arc::new(Payments::default());
        let events = Arc::new(RecEvents::default());
        let timeline = Arc::new(RecTelemetry::default());
        let handler = CourierMilestoneHandler::new(
            orders.clone(), ledgers.clone(), timeline.clone(), events.clone(), payments.clone(),
        );
        let resolved = CourierEvent::ExceptionResolved {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
            courier_id: Uuid::new_v4(), exception_id: Uuid::from_u128(5),
            assignment_id: Uuid::new_v4(), resolution: "failed".into(),
            reason: "courier_unresponsive".into(), attempt_fee_cents: 0,
        };
        handler.handle(resolved).await.unwrap();
        let refunds = payments.refunds();

        // Refused as an illegal transition, so the message ends in the dead-letter topic.
        let late = handler.handle(CourierEvent::Delivered {
            tenant_id: TENANT, product: "omnideliv".into(), external_ref: order_id,
            courier_id: Uuid::new_v4(), device_timestamp: None,
        }).await;

        assert!(late.is_err());
        let saved = orders.0.lock().unwrap()[0].clone();
        assert_eq!(saved.status, OrderStatus::Failed);
        assert!(saved.delivered_at.is_none());
        assert!(ledgers.credit_calls.lock().unwrap().is_empty());
        assert_eq!(payments.refunds(), refunds);
        assert_eq!(events.0.lock().unwrap().as_slice(), &["failed"]);
        assert!(events.1.lock().unwrap().is_empty());
        assert_eq!(timeline.count("order.delivered"), 0);
    }

    /// A delivered order stands. A late "failed" must not walk it back or touch
    /// its money, and must not error into a redelivery loop.
    #[tokio::test]
    async fn a_failed_resolution_for_an_already_delivered_order_is_ignored() {
        let mut o = captured_order();
        o.status = OrderStatus::Delivered;
        let rig = Rig::new(o);

        rig.handler.handle(rig.resolved("failed")).await.unwrap();

        assert_eq!(rig.order().status, OrderStatus::Delivered);
        assert_eq!(rig.payments.calls(), 0);
        assert!(rig.events.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unknown_resolution_is_ignored_not_an_error() {
        let rig = Rig::new(captured_order());
        rig.handler.handle(rig.resolved("escalate")).await.unwrap();
        assert_eq!(rig.order().status, OrderStatus::Collecting);
        assert_eq!(rig.payments.calls(), 0);
    }

    #[tokio::test]
    async fn another_products_resolution_is_not_ours() {
        let rig = Rig::new(captured_order());
        let mut e = rig.resolved("failed");
        if let CourierEvent::ExceptionResolved { product, .. } = &mut e { *product = "logistics".into(); }
        rig.handler.handle(e).await.unwrap();
        assert_eq!(rig.order().status, OrderStatus::Collecting);
        assert_eq!(rig.payments.calls(), 0);
    }

    #[tokio::test]
    async fn an_unknown_event_is_ignored() {
        let rig = Rig::new(captured_order());
        rig.handler.handle(CourierEvent::Unknown).await.unwrap();
        assert_eq!(rig.order().status, OrderStatus::Collecting);
    }
}
