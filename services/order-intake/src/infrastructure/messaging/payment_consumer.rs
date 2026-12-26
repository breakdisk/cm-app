//! Kafka consumer for `payment.intent.captured` / `payment.intent.failed`
//! (`purpose == "shipping_fee"` only — other purposes belong to other future
//! consumers on other services; `PaymentsClient::create_shipping_fee_intent`
//! is the only place in the platform that mints a `shipping_fee` intent, and
//! it always sets `reference_type = "shipment"` / `reference_id = shipment_id`).
//!
//! This consumer closes the loop `create()` opens: it holds a shipment's
//! `AwbIssued`/`ShipmentCreated`/`ShipmentConfirmed` payloads in
//! `pending_dispatch_events` and opens a payment intent.
//!
//! * On **captured**: publish the held events and mark the shipment `Paid`, or
//!   send the money back if a card order was cancelled meanwhile.
//! * On **failed** (declined webhook, or the payments-service sweep's expiry):
//!   cancel the shipment if it still waits for that payment.
//!
//! Both are safe to run again, so the consumer retries (ADR-0020).

use std::sync::Arc;

use anyhow::Context;
use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    retry::{Permanent, RetryPolicy},
    payloads::{PaymentIntentCaptured, PaymentIntentFailed},
    topics,
};
use logisticos_types::{ShipmentId, ShipmentStatus};
use uuid::Uuid;

use crate::application::services::shipment_service::ShipmentService;
use crate::domain::entities::shipment::PaymentRequirement;

/// Purpose tag `PaymentsClient::create_shipping_fee_intent` stamps on every
/// intent it opens — the only kind of payment intent order-intake ever
/// creates, and therefore the only kind this consumer acts on.
const SHIPPING_FEE_PURPOSE: &str = "shipping_fee";

/// A whole-home move's survey addendum, paid on its own; reference_id is
/// the addendum's id, never a shipment's.
const HOME_ADDENDUM_PURPOSE: &str = "home_addendum";

pub struct PaymentConsumer {
    inner: KafkaConsumer,
    svc: Arc<ShipmentService>,
}

impl PaymentConsumer {
    pub fn new(brokers: &str, group_id: &str, svc: Arc<ShipmentService>) -> anyhow::Result<Self> {
        let inner = KafkaConsumer::new(
            brokers,
            &format!("{group_id}-payment"),
            &[topics::PAYMENT_INTENT_CAPTURED, topics::PAYMENT_INTENT_FAILED],
        )
        .context("Failed to create PaymentConsumer Kafka client")?
        // Each step is guarded by the shipment's state. Held events stay until
        // published, and a cancellation is stored with its announcement, so a
        // second run finishes the first.
        .with_retry(RetryPolicy::idempotent());
        Ok(Self { inner, svc })
    }

    pub async fn run(self) {
        let svc = self.svc;

        let result = self.inner.run(move |topic, json| {
            let svc = Arc::clone(&svc);
            async move { handle(&topic, json, &svc).await }
        }).await;

        if let Err(e) = result {
            tracing::error!("PaymentConsumer loop exited with error: {e}");
        }
    }
}

/// Dispatches on topic, deserializes into the strongly-typed envelope for
/// that topic, and filters to `purpose == "shipping_fee"` before acting —
/// any other purpose (future consumers on other services) is a silent no-op
/// here, not an error.
pub async fn handle(topic: &str, json: serde_json::Value, svc: &ShipmentService) -> anyhow::Result<()> {
    match topic {
        topics::PAYMENT_INTENT_CAPTURED => {
            let evt: Event<PaymentIntentCaptured> = serde_json::from_value(json)
                .context("failed to deserialize payment.intent.captured event")?;
            if evt.data.purpose == HOME_ADDENDUM_PURPOSE {
                if let Some(settled) = svc.repo.settle_home_addendum(evt.tenant_id, evt.data.reference_id, true).await? {
                    emergency_trucks(svc, &settled).await;
                }
                return Ok(());
            }
            if evt.data.purpose != SHIPPING_FEE_PURPOSE {
                return Ok(());
            }
            handle_captured(evt.data.reference_id, evt.data.intent_id, evt.tenant_id, svc).await
        }
        topics::PAYMENT_INTENT_FAILED => {
            let evt: Event<PaymentIntentFailed> = serde_json::from_value(json)
                .context("failed to deserialize payment.intent.failed event")?;
            if evt.data.purpose == HOME_ADDENDUM_PURPOSE {
                svc.repo.settle_home_addendum(evt.tenant_id, evt.data.reference_id, false).await?;
                return Ok(());
            }
            if evt.data.purpose != SHIPPING_FEE_PURPOSE {
                return Ok(());
            }
            handle_failed(evt.data.reference_id, evt.data.intent_id, evt.tenant_id, &evt.data.reason, svc).await
        }
        _ => Ok(()),
    }
}

/// An event may only act on a shipment its own tenant owns. A nil tenant or a
/// mismatch is logged (naming both tenants) and skipped; the caller returns
/// `Ok` so the offset is still committed and the message does not poison-loop.
fn event_owns(event_tenant: Uuid, shipment: &crate::domain::entities::shipment::Shipment, topic: &str) -> bool {
    let owner = shipment.tenant_id.inner();
    if event_tenant.is_nil() || event_tenant != owner {
        tracing::warn!(
            topic, shipment_id = %shipment.id.inner(), event_tenant = %event_tenant, shipment_tenant = %owner,
            "payment consumer: event tenant does not own the shipment - nothing applied"
        );
        return false;
    }
    true
}

/// Releases the dispatch events a shipment held for this payment and marks it
/// `Paid`. A repeated notice sends nothing once they are out. Money for a card
/// order cancelled before it was paid is sent back.
pub async fn handle_captured(shipment_id: Uuid, intent_id: Uuid, event_tenant: Uuid, svc: &ShipmentService) -> anyhow::Result<()> {
    let id = ShipmentId::from_uuid(shipment_id);
    let shipment = svc.repo.find_by_id(&id).await?
        .ok_or_else(|| Permanent(anyhow::anyhow!("no shipment {shipment_id} for captured payment")))?;
    if !event_owns(event_tenant, &shipment, "payment.intent.captured") {
        return Ok(());
    }

    let paid = shipment.payment_status == PaymentRequirement::Paid;
    let awaiting = shipment.payment_status == PaymentRequirement::AwaitingPayment;
    let cancelled = shipment.status == ShipmentStatus::Cancelled;
    // Changed to cash (or never paid online): payments records money that
    // arrives after its page was closed as owed back, so nothing is asked here.
    if !(paid || awaiting) {
        tracing::warn!(shipment_id = %shipment_id, "payment.intent.captured: the order is not paid online, ignored");
        return Ok(());
    }
    // Paid before it was cancelled: payments returns that on `shipment.cancelled`,
    // less whatever the cancellation keeps.
    if cancelled && !paid {
        // A box order paid by card goes back in full. For a quoted booking or a
        // move, payments decides what the cancellation keeps.
        if svc.repo.checkout_url(shipment_id).await?.is_some() {
            tracing::warn!(shipment_id = %shipment_id, "payment taken for a cancelled order: refunding");
            svc.refund_card(shipment_id).await.map_err(|e| anyhow::anyhow!("{e}"))?;
            // Only after the refund is asked for: once `paid`, a repeat asks no more.
            svc.repo.mark_cancelled_paid(shipment_id, intent_id).await?;
        }
        return Ok(());
    }
    if shipment.payment_intent_id != Some(intent_id) {
        tracing::warn!(
            shipment_id = %shipment_id, intent_id = %intent_id,
            "payment.intent.captured: not this shipment's payment, ignored"
        );
        return Ok(());
    }

    if awaiting {
        anyhow::ensure!(
            shipment.pending_dispatch_events.is_some(),
            "shipment {shipment_id} is awaiting_payment but has no pending_dispatch_events"
        );
        // Paid is stored before anything is published, so it survives a publish
        // that fails. Losing here means the order moved since it was read.
        anyhow::ensure!(
            svc.repo.take_paid(shipment_id, intent_id).await?.is_some(),
            "shipment {shipment_id} changed while its payment was being recorded"
        );
    }

    // A shipment already `Paid` and still holding its events got part-way last
    // time: finish it.
    svc.release_held(shipment_id).await
}

/// Cancels a shipment whose payment failed or expired, only while it still waits
/// for that very payment. The cancellation and its announcement are stored
/// together, so a repeat finds nothing left to do.
async fn handle_failed(shipment_id: Uuid, intent_id: Uuid, event_tenant: Uuid, reason: &str, svc: &ShipmentService) -> anyhow::Result<()> {
    let id = ShipmentId::from_uuid(shipment_id);
    let shipment = svc.repo.find_by_id(&id).await?
        .ok_or_else(|| Permanent(anyhow::anyhow!("no shipment {shipment_id} for failed payment")))?;
    if !event_owns(event_tenant, &shipment, "payment.intent.failed") {
        return Ok(());
    }
    if shipment.payment_status != PaymentRequirement::AwaitingPayment
        || shipment.payment_intent_id != Some(intent_id)
        || shipment.status == ShipmentStatus::Cancelled
    {
        tracing::info!(shipment_id = %shipment_id, "payment.intent.failed: the order no longer waits for it, ignored");
        return Ok(());
    }
    svc.cancel_unpaid(&shipment, reason).await?;
    Ok(())
}

/// A paid addendum that needs more trucks than were booked (a major
/// overflow): an Emergency Secondary Dispatch — the extra trucks offered at
/// once to leads free today, each at their share of the addendum's pay. The
/// money is settled either way; a failure here is ops' to chase, logged.
async fn emergency_trucks(svc: &ShipmentService, settled: &crate::application::services::shipment_service::SettledAddendum) {
    let needed = i64::from(settled.trucks_after - settled.trucks_before);
    if needed <= 0 {
        return;
    }
    let (_, per_truck) = crate::domain::value_objects::home_move::addendum_split(&svc.home_rates, settled.total_cents, needed, needed);
    match svc
        .home_teams
        .side_slots(settled.tenant_id, settled.shipment_id, "emergency", needed, Some(per_truck.net_cents).filter(|p| *p > 0))
        .await
    {
        Ok(_) => tracing::info!(shipment_id = %settled.shipment_id, trucks = needed, "addendum outgrew the trucks: emergency secondary dispatch"),
        Err(e) => tracing::error!(shipment_id = %settled.shipment_id, trucks = needed, err = %e,
            "addendum outgrew the trucks and no extra truck was offered — ops must send one"),
    }
}
