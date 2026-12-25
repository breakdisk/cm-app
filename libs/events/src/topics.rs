// Carrier / Partner
pub const CARRIER_ONBOARDED:               &str = "logisticos.carrier.onboarded";
pub const CARRIER_STATUS_CHANGED:          &str = "logisticos.carrier.status_changed";
pub const CARRIER_ALLOCATED:               &str = "logisticos.carrier.allocated";
pub const CARRIER_TRACKING_EVENT:          &str = "logisticos.carrier.tracking.event";
// Subscriptions (SaaS plan billing). Published by payments; the tier grant
// itself is a direct mesh-internal call to identity rather than an event --
// see `payments::infrastructure::external::identity_client` for why a
// fire-and-forget event is the wrong shape for an entitlement someone paid
// for. These are for engagement (renewal emails) and analytics.
pub const SUBSCRIPTION_ACTIVATED:          &str = "logisticos.payments.subscription.activated";
pub const SUBSCRIPTION_RENEWAL_DUE:        &str = "logisticos.payments.subscription.renewal_due";
pub const SUBSCRIPTION_PAST_DUE:           &str = "logisticos.payments.subscription.past_due";
pub const SUBSCRIPTION_LAPSED:             &str = "logisticos.payments.subscription.lapsed";

pub const MARKETPLACE_BOOKING_REQUESTED:   &str = "logisticos.carrier.marketplace.booking.requested";
pub const MARKETPLACE_BOOKING_ACCEPTED:    &str = "logisticos.carrier.marketplace.booking.accepted";
pub const MARKETPLACE_BOOKING_REJECTED:    &str = "logisticos.carrier.marketplace.booking.rejected";
pub const MARKETPLACE_PICKUP_RECORDED:     &str = "logisticos.carrier.marketplace.pickup.recorded";
pub const MARKETPLACE_BOOKING_DELIVERED:   &str = "logisticos.carrier.marketplace.booking.delivered";
pub const MARKETPLACE_BOOKING_CANCELLED:   &str = "logisticos.carrier.marketplace.booking.cancelled";
pub const MARKETPLACE_BOOKING_DISPUTED:    &str = "logisticos.carrier.marketplace.booking.disputed";
pub const MARKETPLACE_BOOKING_DISPUTE_RESOLVED: &str = "logisticos.carrier.marketplace.booking.dispute_resolved";

// Identity
pub const TENANT_CREATED:            &str = "logisticos.identity.tenant.created";
pub const TENANT_FINALIZED:          &str = "logisticos.identity.tenant.finalized";
pub const USER_INVITED:              &str = "logisticos.identity.user.invited";
pub const USER_CREATED:              &str = "logisticos.identity.user.created";
/// Emitted when identity generates an OTP for email-based login. Consumed by engagement to send the code via email.
pub const OTP_REQUESTED:             &str = "logisticos.identity.otp.requested";

// Task
pub const TASK_ASSIGNED:             &str = "logisticos.task.assigned";

// Order / Shipment
pub const SHIPMENT_CREATED:          &str = "logisticos.order.shipment.created";
pub const SHIPMENT_CONFIRMED:        &str = "logisticos.order.shipment.confirmed";
pub const SHIPMENT_CANCELLED:        &str = "logisticos.order.shipment.cancelled";
pub const SHIPMENT_RESCHEDULED:      &str = "logisticos.order.shipment.rescheduled";
/// A shipment's status changed: one event per change, in order. Keyed by
/// shipment id. Payload: `payloads::ShipmentStatusChanged`. See ADR-0023.
pub const SHIPMENT_STATUS_CHANGED:   &str = "logisticos.order.shipment.status_changed";

// AWB / Piece
pub const AWB_ISSUED:                &str = "logisticos.order.awb.issued";
pub const PIECE_SCANNED:             &str = "logisticos.hub.piece.scanned";
pub const WEIGHT_DISCREPANCY_FOUND:  &str = "logisticos.hub.piece.weight_discrepancy";

// Pallet / Container
pub const PALLET_SEALED:             &str = "logisticos.hub.pallet.sealed";
pub const CONTAINER_DEPARTED:        &str = "logisticos.fleet.container.departed";
pub const CONTAINER_ARRIVED:         &str = "logisticos.fleet.container.arrived";

// Cross-border hub transfer (hub-ops emits)
pub const HUB_PIECE_SCANNED_INBOUND:     &str = "logisticos.hub.piece.scanned_inbound";
pub const CONTAINER_ARRIVED_AT_PORT:     &str = "logisticos.hub.container.arrived_at_port";
pub const CONTAINER_CUSTOMS_HOLD:        &str = "logisticos.hub.container.customs_hold";
pub const CONTAINER_CUSTOMS_CLEARED:     &str = "logisticos.hub.container.customs_cleared";
pub const CONTAINER_RELEASED_DOMESTIC:   &str = "logisticos.hub.container.released_domestic";
pub const CONTAINER_DECONSOLIDATED:      &str = "logisticos.hub.container.deconsolidated";
pub const HUB_DISPATCH_REQUESTED:        &str = "logisticos.hub.shipment.dispatch_requested";
pub const HUB_CARRIER_BOOKING_REQUESTED: &str = "logisticos.hub.shipment.carrier_booking_requested";

// Consolidation (hub-ops emits)
/// All pieces scanned and container sealed by the 3D load-planning flow.
/// Payload: `{ "plan_id": uuid, "container_id": uuid, "master_awbs": [str] }`.
/// order-intake subscribes to flip qualifying shipments → `at_hub`.
pub const CONSOLIDATION_PLAN_LOADED:     &str = "logisticos.hub.consolidation.plan_loaded";

// Invoice / Billing
pub const WEIGHT_ADJUSTMENT_INVOICED: &str = "logisticos.payments.invoice.weight_adjustment";
/// An invoice crossed another day past its due date. Payload: `payloads::InvoiceOverdue`.
/// Consumed by business-logic (`PaymentOverdue` trigger).
pub const INVOICE_OVERDUE:            &str = "logisticos.payments.invoice.overdue";

// Threshold signals (consumed by business-logic triggers)
/// A hub's load changed. Payload: `payloads::HubLoadChanged`.
pub const HUB_LOAD_CHANGED:           &str = "logisticos.hub.load.changed";
/// A shipment missed an SLA. Payload: `payloads::ShipmentSlaBreached`.
pub const SHIPMENT_SLA_BREACHED:      &str = "logisticos.order.shipment.sla_breached";

// Neighborhood stores
/// A store's profile, status or rate changed. Keyed by carrier id.
/// Payload: `payloads::PartnerStoreUpdated`.
pub const PARTNER_STORE_UPDATED:      &str = "logisticos.partner.store.updated";
/// A store delivery job changed state. Keyed by shipment id.
/// Payload: `payloads::PartnerJobChanged`.
pub const PARTNER_JOB_CHANGED:        &str = "logisticos.partner.job.changed";
/// A store parcel changed hands. Keyed by shipment id.
/// Payload: `payloads::StoreParcelChanged`.
pub const STORE_PARCEL_CHANGED:       &str = "logisticos.hub.store_parcel.changed";

// Dispatch
pub const ROUTE_CREATED:             &str = "logisticos.dispatch.route.created";
pub const DRIVER_ASSIGNED:           &str = "logisticos.dispatch.driver.assigned";
pub const ROUTE_OPTIMIZED:           &str = "logisticos.dispatch.route.optimized";
pub const ASSIGNMENT_REJECTED:       &str = "logisticos.dispatch.assignment.rejected";
pub const TASK_OFFER_CREATED:        &str = "logisticos.dispatch.offer.created";
pub const TASK_OFFER_CLOSED:         &str = "logisticos.dispatch.offer.closed";

// Driver / Field
pub const DRIVER_AVAILABLE:          &str = "logisticos.driver.available";
pub const PICKUP_COMPLETED:          &str = "logisticos.driver.pickup.completed";
pub const DELIVERY_ATTEMPTED:        &str = "logisticos.driver.delivery.attempted";
pub const DELIVERY_COMPLETED:        &str = "logisticos.driver.delivery.completed";
pub const DELIVERY_FAILED:           &str = "logisticos.driver.delivery.failed";
/// A driver left an accepted job before the grace clock let them go for free.
/// Published by driver-ops; dispatch re-queues the shipment without offering
/// it back to that driver, delivery-experience clears them off the tracking.
pub const JOB_DROPPED:               &str = "logisticos.driver.job.dropped";
pub const LOCATION_UPDATED:          &str = "logisticos.driver.location.updated";
pub const DRIVER_LOCATION_UPDATED:   &str = "logisticos.driver.location.updated";

// POD / POP
pub const POD_CAPTURED:              &str = "logisticos.pod.captured";
/// Emitted when a driver submits a Proof of Pickup — opens the chain of custody.
pub const PICKUP_CAPTURED:           &str = "logisticos.pod.pickup.captured";

// Payments
pub const INVOICE_GENERATED:              &str = "logisticos.payments.invoice.generated";
pub const PAYMENT_RECEIVED:               &str = "logisticos.payments.payment.received";
pub const COD_COLLECTED:                  &str = "logisticos.payments.cod.collected";
pub const COD_REMITTED:                   &str = "logisticos.payments.cod.remitted";
pub const WALLET_WITHDRAWAL_DISBURSED:    &str = "logisticos.payments.wallet.withdrawal_disbursed";
pub const WALLET_WITHDRAWAL_REJECTED:     &str = "logisticos.payments.wallet.withdrawal_rejected";
pub const PAYMENT_INTENT_CAPTURED:        &str = "logisticos.payments.intent.captured";
pub const PAYMENT_INTENT_FAILED:          &str = "logisticos.payments.intent.failed";
/// Emitted when an `AUTHORISED` webhook lands for a `PaymentAction::Authorize`
/// intent — funds are ring-fenced but not yet taken. Distinct from
/// `PAYMENT_INTENT_CAPTURED`: the two used to be conflated in the adapter's
/// webhook parsing (see `network_international.rs`), which would have
/// published this as a false "money taken" signal.
pub const PAYMENT_INTENT_AUTHORIZED:      &str = "logisticos.payments.intent.authorized";
/// Emitted when an authorization hold is released without ever being captured
/// (OmniDeliv's no-courier path). Must be pre-created on the broker.
pub const PAYMENT_INTENT_VOIDED:          &str = "logisticos.payments.intent.voided";
/// Emitted when a captured intent's refund has been accepted by the gateway
/// (full or partial). OmniDeliv's failed-delivery and ops-cancel paths wait on
/// it to mark an order `refunded`. Must be pre-created on the broker.
pub const PAYMENT_INTENT_REFUNDED:        &str = "logisticos.payments.intent.refunded";

// Engagement
pub const NOTIFICATION_QUEUED:       &str = "logisticos.engagement.notification.queued";
pub const CAMPAIGN_TRIGGERED:        &str = "logisticos.marketing.campaign.triggered";
pub const CAMPAIGN_COMPLETED:        &str = "logisticos.marketing.campaign.completed";
pub const CAMPAIGN_OPENED:           &str = "logisticos.engagement.campaign.opened";
pub const CAMPAIGN_CLICKED:          &str = "logisticos.engagement.campaign.clicked";
pub const CUSTOMER_SEGMENT_UPDATED:  &str = "logisticos.cdp.segment.updated";

// Tracking / customer-facing
pub const RECEIPT_EMAIL_REQUESTED:   &str = "logisticos.tracking.receipt.email.requested";
/// A customer rated a delivery. Published by delivery-experience, consumed by driver-ops.
pub const DELIVERY_FEEDBACK_SUBMITTED: &str = "logisticos.delivery.feedback.submitted";

// Support tickets
pub const SUPPORT_TICKET_OPENED:     &str = "logisticos.support.ticket.opened";
pub const SUPPORT_TICKET_CLOSED:     &str = "logisticos.support.ticket.closed";

// AI agent escalations. Distinct from the SUPPORT_TICKET_* pair above, which
// drives campaign suppression in engagement — this one carries the operator's
// written resolution back to the customer who was chatting with the agent.
pub const AGENT_ESCALATION_RESOLVED: &str = "logisticos.ai.escalation.resolved";

// Inbound channel messages (customer → platform)
pub const WHATSAPP_INBOUND:          &str = "logisticos.engagement.whatsapp.inbound";

// Promotions
/// A completed move lifted an account to a higher loyalty tier. Published by
/// promotions; engagement pushes it to the customer.
pub const TIER_CHANGED:              &str = "logisticos.promotions.tier.changed";

// Whole-home moves
/// Something about a customer's home move they should hear about now — a
/// waitlisted window opening, a survey addendum to approve. `kind` names it,
/// so a new notice is data, not a topic. Published by order-intake;
/// engagement pushes it.
pub const HOME_NOTICE:               &str = "logisticos.order.home.notice";

// ── OmniDeliv (hyperlocal delivery product) ─────────────────────────────────
//
// Namespaced under `omnideliv.` rather than `logisticos.` because it is a
// product tier, not the platform (ADR-0009). Engagement consumes these the same
// way it consumes logistics events — a product's customers are still customers.
pub const OMNIDELIV_ORDER_PLACED:    &str = "omnideliv.order.placed";
pub const OMNIDELIV_ORDER_DELIVERED: &str = "omnideliv.order.delivered";
/// Ops or the no-courier sweep cancelled the order before delivery.
pub const OMNIDELIV_ORDER_CANCELLED: &str = "omnideliv.order.cancelled";
/// Ops closed a courier exception as a failed delivery (courier exceptions
/// Phase 2). Terminal; a refund, if any, follows as `order.refunded`.
pub const OMNIDELIV_ORDER_FAILED:    &str = "omnideliv.order.failed";
/// The customer's card refund was accepted by the gateway.
pub const OMNIDELIV_ORDER_REFUNDED:  &str = "omnideliv.order.refunded";
/// Plan 10 Task 4's remaining lifecycle events (analytics and engagement).
pub const OMNIDELIV_BASKET_PROPOSED:       &str = "omnideliv.basket.proposed";
pub const OMNIDELIV_VENDOR_LEG_PICKED_UP:  &str = "omnideliv.vendor.leg.picked_up";
pub const OMNIDELIV_VENDOR_PAYOUT_ACCRUED: &str = "omnideliv.vendor.payout.accrued";

// Vendor-facing, and keyed on `vendor_id` rather than `order_id` (ADR-0017).
//
// A stall needs its own work delivered in order, and one foodcourt order
// produces one message per stall. Keying these on the order would put three
// stalls' work on one partition and interleave it; widening `order.placed`
// instead would put two recipients with different authorization rules on one
// message.
pub const OMNIDELIV_VENDOR_LEG_RECEIVED: &str = "omnideliv.vendor.leg.received";
pub const OMNIDELIV_VENDOR_LEG_ACCEPTED: &str = "omnideliv.vendor.leg.accepted";
pub const OMNIDELIV_VENDOR_LEG_REJECTED: &str = "omnideliv.vendor.leg.rejected";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_border_hub_topics_namespaced() {
        assert_eq!(HUB_PIECE_SCANNED_INBOUND,     "logisticos.hub.piece.scanned_inbound");
        assert_eq!(CONTAINER_ARRIVED_AT_PORT,     "logisticos.hub.container.arrived_at_port");
        assert_eq!(CONTAINER_CUSTOMS_HOLD,        "logisticos.hub.container.customs_hold");
        assert_eq!(CONTAINER_CUSTOMS_CLEARED,     "logisticos.hub.container.customs_cleared");
        assert_eq!(CONTAINER_RELEASED_DOMESTIC,   "logisticos.hub.container.released_domestic");
        assert_eq!(CONTAINER_DECONSOLIDATED,      "logisticos.hub.container.deconsolidated");
        assert_eq!(HUB_DISPATCH_REQUESTED,        "logisticos.hub.shipment.dispatch_requested");
        assert_eq!(HUB_CARRIER_BOOKING_REQUESTED, "logisticos.hub.shipment.carrier_booking_requested");
        assert_eq!(CONSOLIDATION_PLAN_LOADED,     "logisticos.hub.consolidation.plan_loaded");
    }

    /// OmniDeliv topics are deliberately outside the `logisticos.` namespace
    /// asserted below — it is a product tier, not the platform (ADR-0009) — so
    /// they get their own check rather than being left uncovered.
    #[test]
    fn omnideliv_topics_are_namespaced_to_the_product() {
        let topics: &[&str] = &[
            OMNIDELIV_ORDER_PLACED, OMNIDELIV_ORDER_DELIVERED,
            OMNIDELIV_ORDER_CANCELLED, OMNIDELIV_ORDER_FAILED, OMNIDELIV_ORDER_REFUNDED,
            OMNIDELIV_BASKET_PROPOSED, OMNIDELIV_VENDOR_LEG_PICKED_UP,
            OMNIDELIV_VENDOR_PAYOUT_ACCRUED,
            OMNIDELIV_VENDOR_LEG_RECEIVED, OMNIDELIV_VENDOR_LEG_ACCEPTED,
            OMNIDELIV_VENDOR_LEG_REJECTED,
        ];
        for t in topics {
            assert!(t.starts_with("omnideliv."), "Topic '{t}' must start with omnideliv.");
            assert!(
                t.chars().all(|c: char| c.is_ascii_lowercase() || c == '.' || c == '_'),
                "Topic '{t}' has invalid chars",
            );
        }
    }

    #[test]
    fn all_topics_are_lowercase_dot_separated() {
        let topics: &[&str] = &[
            CARRIER_ONBOARDED, CARRIER_STATUS_CHANGED, CARRIER_ALLOCATED, CARRIER_TRACKING_EVENT,
            SUBSCRIPTION_ACTIVATED, SUBSCRIPTION_RENEWAL_DUE,
            SUBSCRIPTION_PAST_DUE, SUBSCRIPTION_LAPSED,
            MARKETPLACE_BOOKING_REQUESTED, MARKETPLACE_BOOKING_ACCEPTED,
            MARKETPLACE_BOOKING_REJECTED, MARKETPLACE_PICKUP_RECORDED,
            MARKETPLACE_BOOKING_DELIVERED, MARKETPLACE_BOOKING_CANCELLED,
            MARKETPLACE_BOOKING_DISPUTED, MARKETPLACE_BOOKING_DISPUTE_RESOLVED,
            TENANT_CREATED, TENANT_FINALIZED, USER_CREATED, USER_INVITED, OTP_REQUESTED,
            SHIPMENT_CREATED, SHIPMENT_CONFIRMED, SHIPMENT_CANCELLED, SHIPMENT_RESCHEDULED,
            AWB_ISSUED, PIECE_SCANNED, WEIGHT_DISCREPANCY_FOUND,
            PALLET_SEALED, CONTAINER_DEPARTED, CONTAINER_ARRIVED,
            HUB_PIECE_SCANNED_INBOUND, CONTAINER_ARRIVED_AT_PORT, CONTAINER_CUSTOMS_HOLD,
            CONTAINER_CUSTOMS_CLEARED, CONTAINER_RELEASED_DOMESTIC, CONTAINER_DECONSOLIDATED,
            HUB_DISPATCH_REQUESTED, HUB_CARRIER_BOOKING_REQUESTED,
            CONSOLIDATION_PLAN_LOADED,
            ROUTE_CREATED, DRIVER_ASSIGNED, ROUTE_OPTIMIZED,
            DRIVER_AVAILABLE,
            PICKUP_COMPLETED, DELIVERY_ATTEMPTED, DELIVERY_COMPLETED, DELIVERY_FAILED,
            JOB_DROPPED,
            LOCATION_UPDATED, DRIVER_LOCATION_UPDATED,
            POD_CAPTURED, PICKUP_CAPTURED,
            INVOICE_GENERATED, PAYMENT_RECEIVED,
            COD_COLLECTED, WEIGHT_ADJUSTMENT_INVOICED,
            WALLET_WITHDRAWAL_DISBURSED, WALLET_WITHDRAWAL_REJECTED,
            PAYMENT_INTENT_CAPTURED, PAYMENT_INTENT_FAILED, PAYMENT_INTENT_AUTHORIZED, PAYMENT_INTENT_VOIDED, PAYMENT_INTENT_REFUNDED,
            NOTIFICATION_QUEUED, CAMPAIGN_TRIGGERED, CAMPAIGN_COMPLETED, CUSTOMER_SEGMENT_UPDATED,
            TASK_ASSIGNED,
            RECEIPT_EMAIL_REQUESTED, DELIVERY_FEEDBACK_SUBMITTED,
            SUPPORT_TICKET_OPENED, SUPPORT_TICKET_CLOSED, AGENT_ESCALATION_RESOLVED,
            WHATSAPP_INBOUND,
            TIER_CHANGED,
            HOME_NOTICE,
            INVOICE_OVERDUE, HUB_LOAD_CHANGED, SHIPMENT_SLA_BREACHED, SHIPMENT_STATUS_CHANGED,
        ];
        for t in topics {
            assert!(t.chars().all(|c: char| c.is_ascii_lowercase() || c == '.' || c == '_'),
                "Topic '{}' has invalid chars", t);
            assert!(t.starts_with("logisticos."), "Topic '{}' must start with logisticos.", t);
        }
    }
}
