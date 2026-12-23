//! What a landed card hold owes: tell the stores, then offer a courier.
//!
//! The payment consumer does it at once; the recovery sweep finishes whatever
//! it could not. The order is already saved as `Authorized`, so nothing here
//! writes the whole order back: a store or ops may have moved it meanwhile.

use std::sync::Arc;

use crate::application::services::{offer_withdrawal, CourierDispatch, FIRST_OFFER_RADIUS_KM};
use crate::domain::entities::{telemetry::event_type, Order, TelemetryEvent};
use crate::domain::repositories::{OrderRepository, TelemetryRepository};
use crate::infrastructure::messaging::{LegRef, VendorLegEvents};

pub struct Deps<'a> {
    pub orders:        &'a dyn OrderRepository,
    pub telemetry:     &'a dyn TelemetryRepository,
    pub dispatch:      &'a dyn CourierDispatch,
    pub vendor_events: &'a Arc<dyn VendorLegEvents>,
}

/// Does whatever is still owed for `order`; a no-op once it is all done.
pub async fn complete(deps: &Deps<'_>, order: &Order) -> anyhow::Result<()> {
    let (tenant_id, order_id) = (order.tenant_id, order.id);

    // Claimed before publishing, so two callers cannot both tell a store.
    if deps.orders.claim_store_notice(tenant_id, order_id).await? {
        for leg in &order.legs {
            if let Err(err) = deps.vendor_events.leg_received(&LegRef::of(leg)).await {
                tracing::warn!(err = %err, %order_id, vendor_id = %leg.vendor_id,
                    "vendor.leg.received publish failed — the queue is still correct");
            }
        }
    }

    if !deps.orders.offer_owed(tenant_id, order_id).await? {
        return Ok(());
    }

    // A dine-in order is paid online but never dispatched: the food crosses a
    // room, and it has no delivery point by construction.
    let offered = if order.fulfilment.needs_a_courier() {
        match (order.delivery_lat, order.delivery_lng) {
            (Some(lat), Some(lng)) => {
                let offered = deps
                    .dispatch
                    .offer(
                        tenant_id, order_id, lat, lng, FIRST_OFFER_RADIUS_KM,
                        order.courier_trip_cents, order.tip_cents, order.cod_amount_cents(),
                        order.pending_offer_card.clone(), order.outstanding_pickups(),
                    )
                    .await?;
                if offered.is_empty() {
                    // The recovery sweep's no-courier timeout voids it, the
                    // same as an offer nobody accepted.
                    tracing::warn!(%order_id, "payment authorized but no courier could be offered");
                }
                offered
            }
            // Cannot happen for an order placed through checkout. The
            // no-courier timeout will void it.
            _ => {
                tracing::error!(%order_id, "authorized delivery order has no delivery point — cannot offer a courier");
                Vec::new()
            }
        }
    } else {
        tracing::info!(%order_id, "dine-in order paid — no courier to offer");
        Vec::new()
    };

    let ended = deps.orders.record_offer(tenant_id, order_id, offered.first().copied()).await?;
    if ended && !offered.is_empty() {
        offer_withdrawal::withdraw_or_queue(deps.orders, deps.dispatch, tenant_id, order_id).await;
    }

    let e = TelemetryEvent::new(
        tenant_id, order_id, event_type::PAYMENT_AUTHORIZED, None, None,
        serde_json::json!({ "intent_id": order.payment_intent_id, "offered_to": offered.len() }),
    );
    if let Err(err) = deps.telemetry.append(&e).await {
        tracing::error!(err = %err, %order_id, "payment-authorized telemetry failed");
    }
    Ok(())
}
