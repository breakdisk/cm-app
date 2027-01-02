//! Consumes `payment.intent.authorized` / `payment.intent.failed` for
//! marketplace bookings.
//!
//! `purpose == "marketplace_booking"` only. Three products share these two
//! topics — order-intake's `shipping_fee`, omnideliv's `omnideliv_order` and
//! this one — and each consumer is a silent no-op on the other two.
//!
//! This is the deferred half of `MarketplaceService::create_booking`'s `Online`
//! branch. That branch persists the booking and opens a hold, and shows the
//! carrier nothing: an unfunded booking would have a carrier hold a truck for a
//! job that may never be paid for.
//!
//! * On **authorized**: mark the hold real. The booking becomes visible to the
//!   carrier through `MarketplaceBooking::is_offered_to_carrier`, and its
//!   response window starts running from this moment rather than from when the
//!   merchant first hit Book.
//! * On **failed** (declined, or `services/payments`' own sweep expiring an
//!   uncompleted checkout session — both publish this identical event): cancel
//!   the booking. No carrier was ever shown it, so there is nothing to undo on
//!   that side, and the merchant was never charged.
//!
//! A failed event is retried, then dead-lettered (ADR-0020). Retrying is safe:
//! every write is a compare-and-set on the state just read, a settled booking
//! is left alone, and payments voids a hold once however often it is asked.

use std::sync::Arc;

use anyhow::Context;
use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::{PaymentIntentAuthorized, PaymentIntentFailed},
    retry::{Permanent, RetryPolicy},
    topics,
};
use tokio::sync::watch;
use uuid::Uuid;

use crate::application::services::{BookingPayments, MarketplaceService};
use crate::domain::entities::BookingStatus;
use crate::domain::repositories::MarketplaceRepository;

/// The tag `CarrierPaymentsClient::authorize` stamps on every intent it opens,
/// and the only kind this consumer acts on.
pub const MARKETPLACE_BOOKING_PURPOSE: &str = "marketplace_booking";

pub async fn start_booking_payment_consumer(
    brokers: &str,
    group_id: &str,
    repo: Arc<dyn MarketplaceRepository>,
    payments: Option<Arc<dyn BookingPayments>>,
    svc: Arc<MarketplaceService>,
    mut shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(
        brokers,
        &format!("{group_id}-booking-payments"),
        &[topics::PAYMENT_INTENT_AUTHORIZED, topics::PAYMENT_INTENT_FAILED],
    )?
    .with_retry(RetryPolicy::idempotent());

    let run = consumer.run(move |topic, json| {
        let repo = Arc::clone(&repo);
        let payments = payments.clone();
        let svc = Arc::clone(&svc);
        async move { handle(&topic, json, &repo, payments.as_ref(), Some(&svc)).await }
    });

    // An event cut off here is uncommitted, and safe to run again.
    tokio::select! {
        r = run => r,
        _ = shutdown.wait_for(|stop| *stop) => {
            tracing::info!("Booking-payment consumer shutting down");
            Ok(())
        }
    }
}

/// Dispatches on topic and filters to this service's purpose before acting.
pub async fn handle(
    topic: &str,
    json: serde_json::Value,
    repo: &Arc<dyn MarketplaceRepository>,
    payments: Option<&Arc<dyn BookingPayments>>,
    svc: Option<&Arc<MarketplaceService>>,
) -> anyhow::Result<()> {
    match topic {
        topics::PAYMENT_INTENT_AUTHORIZED => {
            let evt: Event<PaymentIntentAuthorized> = serde_json::from_value(json)
                .context("failed to deserialize payment.intent.authorized event")
                .map_err(Permanent)?;
            if evt.data.purpose != MARKETPLACE_BOOKING_PURPOSE {
                return Ok(());
            }
            handle_authorized(
                evt.data.reference_id, evt.data.intent_id, repo, payments, svc, &LATE_HOLD_VOID_BACKOFF,
            ).await
        }
        topics::PAYMENT_INTENT_FAILED => {
            let evt: Event<PaymentIntentFailed> = serde_json::from_value(json)
                .context("failed to deserialize payment.intent.failed event")
                .map_err(Permanent)?;
            if evt.data.purpose != MARKETPLACE_BOOKING_PURPOSE {
                return Ok(());
            }
            handle_failed(evt.data.reference_id, &evt.data.reason, repo, svc).await
        }
        _ => Ok(()),
    }
}

/// Pauses between attempts to void a hold that landed on a booking that is no
/// longer pending: 3 attempts in all (immediately, after 200 ms, after 1 s).
pub(crate) const LATE_HOLD_VOID_BACKOFF: [std::time::Duration; 2] = [
    std::time::Duration::from_millis(200),
    std::time::Duration::from_secs(1),
];

/// Voids a late hold, retrying across `backoff` (attempts = `backoff.len() + 1`).
///
/// Quick retries for a flaky provider, on top of the consumer's own. If every
/// attempt fails the hold stays at the provider against a cancelled booking
/// and must be released by hand (the event is also on the dead-letter topic);
/// that is logged at `error` with the ids needed to do so.
async fn void_late_hold(
    payments: &Arc<dyn BookingPayments>,
    booking_id: Uuid,
    tenant_id: Uuid,
    intent_id: Uuid,
    backoff: &[std::time::Duration],
) -> anyhow::Result<()> {
    let mut attempt = 0usize;
    loop {
        match payments.void(intent_id).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                let Some(pause) = backoff.get(attempt) else {
                    tracing::error!(%booking_id, %tenant_id, %intent_id, attempts = attempt + 1, err = %e,
                        "late hold void failed after retries — MANUAL RELEASE REQUIRED");
                    return Err(e);
                };
                tracing::warn!(%booking_id, %intent_id, attempt = attempt + 1, err = %e,
                    "late hold void failed; retrying");
                tokio::time::sleep(*pause).await;
                attempt += 1;
            }
        }
    }
}

/// Funds are ring-fenced — the carrier may now see the booking.
///
/// Every error from this arm is stamped with `booking_id` and `intent_id` and
/// logged at `error` with a "hold may be stranded" marker. Once the consumer's
/// retries are spent, if the carrier row is left Pending while payments holds
/// the intent Authorized, a later cancel or expiry sees nothing held and skips
/// the void. The log line and the dead letter are the trace of that hold.
pub(crate) async fn handle_authorized(
    booking_id: Uuid,
    intent_id: Uuid,
    repo: &Arc<dyn MarketplaceRepository>,
    payments: Option<&Arc<dyn BookingPayments>>,
    svc: Option<&Arc<MarketplaceService>>,
    void_backoff: &[std::time::Duration],
) -> anyhow::Result<()> {
    match handle_authorized_inner(booking_id, intent_id, repo, payments, svc, void_backoff).await {
        Ok(()) => Ok(()),
        Err(e) => {
            tracing::error!(%booking_id, %intent_id, err = %format!("{e:#}"),
                "payment.intent.authorized unhandled — hold may be stranded — MANUAL RELEASE / RECONCILE");
            let permanent = Permanent::is(&e);
            let e = anyhow::anyhow!(
                "booking_id={booking_id} intent_id={intent_id}: hold may be stranded, MANUAL RELEASE / RECONCILE: {e:#}"
            );
            Err(if permanent { Permanent(e).into() } else { e })
        }
    }
}

async fn handle_authorized_inner(
    booking_id: Uuid,
    intent_id: Uuid,
    repo: &Arc<dyn MarketplaceRepository>,
    payments: Option<&Arc<dyn BookingPayments>>,
    svc: Option<&Arc<MarketplaceService>>,
    void_backoff: &[std::time::Duration],
) -> anyhow::Result<()> {
    // Compare-and-set with a short retry: a merchant cancel or a carrier
    // answer can land between our read and our write, and a blind save would
    // overwrite their status with the stale one we read.
    //
    // `voided_tenant` is set once the provider void has succeeded. The void
    // happens at most once per invocation: a later pass only re-reads and
    // retries the write, because the provider would reject a second void (the
    // intent is no longer Authorized) and we would then raise a false
    // manual-release alarm for a hold that is already released.
    let mut voided_tenant: Option<Uuid> = None;
    for _ in 0..3 {
        let Some(mut booking) = repo.find_booking_by_id(booking_id).await? else {
            // Not an error: an old partition replay, or a purged row. Logged so a
            // systematic mismatch is visible rather than silently dropped.
            tracing::warn!(%booking_id, "payment.intent.authorized for an unknown booking");
            return Ok(());
        };
        let expected_status  = booking.status.clone();
        let expected_payment = booking.payment_status;

        if booking.status != BookingStatus::Pending {
            // The merchant cancelled (or the carrier answered) while checkout
            // was still open, and the hold landed anyway. Marking it authorized
            // would ring-fence money against a booking nothing will ever
            // release, so void it instead. A booking whose payment is already
            // settled is a redelivery: nothing to do.
            if expected_payment != crate::domain::entities::BookingPaymentStatus::Pending {
                return Ok(());
            }
            let Some(payments) = payments else {
                anyhow::bail!(
                    "booking {booking_id} is {} but a hold {intent_id} landed and payments is not configured to void it",
                    booking.status.as_str()
                );
            };
            if voided_tenant.is_none() {
                void_late_hold(payments, booking_id, booking.tenant_id, intent_id, void_backoff).await?;
                voided_tenant = Some(booking.tenant_id);
            }
            booking.late_hold_voided(intent_id).map_err(|e| Permanent(anyhow::anyhow!("{e}")))?;
            if repo.transition_booking(&booking, &expected_status, expected_payment).await? {
                tracing::warn!(%booking_id, %intent_id, status = booking.status.as_str(),
                    "hold landed on a booking that is no longer pending — voided");
                return Ok(());
            }
            continue;
        }

        // Idempotent, and specifically does not re-stamp `payment_authorized_at`
        // on a redelivery — that timestamp is the response-window clock, and
        // restamping it would push the carrier's deadline out every time Kafka
        // replayed the message.
        booking.payment_authorized(intent_id).map_err(|e| Permanent(anyhow::anyhow!("{e}")))?;
        if repo.transition_booking(&booking, &expected_status, expected_payment).await? {
            tracing::info!(%booking_id, %intent_id, carrier_id = %booking.carrier_id,
                "booking funded — now offered to the carrier");
            // An online booking is only an offer from this moment, so this is
            // when the carrier is told (the Invoice path announces at create).
            if let Some(svc) = svc {
                svc.publish_requested(&booking).await;
            }
            return Ok(());
        }
    }
    if let Some(tenant_id) = voided_tenant {
        // The money is released; only our record of it is missing. Distinct
        // from the manual-release alarm, which means the hold is still held.
        tracing::error!(%booking_id, %tenant_id, %intent_id,
            "late hold voided at provider but booking not recorded — RECONCILE BOOKING");
        anyhow::bail!(
            "late hold {intent_id} was voided but booking {booking_id} could not be updated after 3 tries; reconcile the booking"
        );
    }
    anyhow::bail!("booking {booking_id} kept changing underneath payment.intent.authorized; giving up after 3 tries")
}

/// The hold never landed, or expired unused — cancel the booking. Nothing to
/// void: there is no hold, which is exactly what "failed" means here.
pub(crate) async fn handle_failed(
    booking_id: Uuid,
    reason: &str,
    repo: &Arc<dyn MarketplaceRepository>,
    svc: Option<&Arc<MarketplaceService>>,
) -> anyhow::Result<()> {
    let Some(mut booking) = repo.find_booking_by_id(booking_id).await? else {
        tracing::warn!(%booking_id, "payment.intent.failed for an unknown booking");
        return Ok(());
    };

    // A booking a carrier already answered is not this event's to cancel — a
    // late or duplicate failure for an intent that was captured in the meantime
    // must not reverse an accepted job.
    if booking.payment_status.is_terminal() {
        return Ok(());
    }

    let expected_status  = booking.status.clone();
    let expected_payment = booking.payment_status;

    booking.payment_failed().map_err(|e| Permanent(anyhow::anyhow!("{e}")))?;
    // Infallible from Pending, and a booking whose payment never landed cannot
    // have left Pending — the carrier was never shown it.
    let newly_cancelled = booking.expire().is_ok();
    // Conditional: a merchant cancel may have landed since the read. A lost
    // write is an error, so the retry reads the booking again.
    if !repo.transition_booking(&booking, &expected_status, expected_payment).await? {
        anyhow::bail!("booking {booking_id} changed underneath payment.intent.failed");
    }

    // The shipment was held for this booking at create time; free it so the
    // merchant can book again and dispatch can serve it.
    if let Some(svc) = svc {
        svc.after_payment_failed(&mut booking, newly_cancelled).await;
    }

    tracing::warn!(%booking_id, %reason, "booking payment failed — booking cancelled");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::{BookingPaymentStatus, SizeClass, VehicleListing};
    use crate::test_support::{noop_kafka, Market};
    use chrono::{Duration, Utc};
    use std::sync::atomic::Ordering::SeqCst;

    /// An online booking waiting for its hold.
    fn market_with_booking() -> (Arc<Market>, Uuid) {
        let listing = VehicleListing::new(
            Uuid::new_v4(), Uuid::new_v4(), "ABC-1234".into(), SizeClass::L300,
            1_500.0, Some(12.0), 5_000, 200, Some(10), "Metro Manila".into(),
            Utc::now() - Duration::hours(1), Utc::now() + Duration::hours(6), 15,
        );
        let booking = crate::domain::entities::MarketplaceBooking::place(
            &listing, Uuid::new_v4(), Uuid::new_v4(), "AWB".into(), "N".into(), None,
            "p".into(), "d".into(), 100.0, None, 5.0, Utc::now(),
        )
        .with_online_payment();
        let id = booking.id;
        let market = Arc::new(Market::default());
        market.bookings.lock().unwrap().push(booking);
        (market, id)
    }

    fn failed_event(booking_id: Uuid) -> serde_json::Value {
        let tenant = Uuid::new_v4();
        let data = serde_json::json!({
            "intent_id": Uuid::new_v4(), "reference_id": booking_id,
            "reference_type": "marketplace_booking",
            "purpose": MARKETPLACE_BOOKING_PURPOSE, "reason": "declined",
        });
        serde_json::to_value(Event::new("payments", "payment.intent.failed", tenant, data)).unwrap()
    }

    fn payment_status(market: &Market, id: Uuid) -> BookingPaymentStatus {
        market.bookings.lock().unwrap().iter().find(|b| b.id == id).unwrap().payment_status
    }

    #[tokio::test]
    async fn an_unreadable_event_is_dead_lettered_not_retried() {
        let repo: Arc<dyn MarketplaceRepository> = Arc::new(Market::default());
        let err = handle(topics::PAYMENT_INTENT_FAILED, serde_json::json!({"data": {}}), &repo, None, None)
            .await
            .unwrap_err();
        assert!(logisticos_events::retry::Permanent::is(&err), "{err:#}");
    }

    #[tokio::test]
    async fn the_same_failure_applied_twice_cancels_once() {
        let (market, id) = market_with_booking();
        let repo: Arc<dyn MarketplaceRepository> = market.clone();
        let event = failed_event(id);
        handle(topics::PAYMENT_INTENT_FAILED, event.clone(), &repo, None, None).await.unwrap();
        handle(topics::PAYMENT_INTENT_FAILED, event, &repo, None, None).await.unwrap();
        assert_eq!(payment_status(&market, id), BookingPaymentStatus::Failed);
    }

    #[tokio::test]
    async fn a_failure_does_not_overwrite_a_booking_that_just_moved() {
        let (market, id) = market_with_booking();
        market.lose_transitions.store(1, SeqCst);
        let repo: Arc<dyn MarketplaceRepository> = market.clone();

        handle_failed(id, "declined", &repo, None).await.expect_err("lost the compare-and-set");
        assert_eq!(payment_status(&market, id), BookingPaymentStatus::Pending);

        handle_failed(id, "declined", &repo, None).await.unwrap();
        assert_eq!(payment_status(&market, id), BookingPaymentStatus::Failed);
    }

    /// The first read fails. The consumer must run the event again rather than
    /// move past it.
    #[tokio::test]
    async fn an_event_that_fails_once_is_applied_on_retry() {
        use rdkafka::{mocking::MockCluster, producer::{FutureProducer, FutureRecord}, ClientConfig};

        let (market, id) = market_with_booking();
        market.fail_finds.store(1, SeqCst);

        let cluster = MockCluster::new(1).unwrap();
        for t in [topics::PAYMENT_INTENT_AUTHORIZED, topics::PAYMENT_INTENT_FAILED] {
            cluster.create_topic(t, 1, 1).unwrap();
        }
        let brokers = cluster.bootstrap_servers();
        let producer: FutureProducer = ClientConfig::new().set("bootstrap.servers", &brokers).create().unwrap();
        let payload = failed_event(id).to_string();
        producer
            .send(
                FutureRecord::to(topics::PAYMENT_INTENT_FAILED).key("k").payload(&payload),
                std::time::Duration::from_secs(5),
            )
            .await
            .unwrap();

        let repo: Arc<dyn MarketplaceRepository> = market.clone();
        let svc = Arc::new(MarketplaceService::new(market.clone(), noop_kafka(), crate::test_support::open_gate()));
        let (_stop, shutdown) = watch::channel(false);
        let consumer = tokio::spawn(async move {
            start_booking_payment_consumer(&brokers, "t", repo, None, svc, shutdown).await
        });
        for _ in 0..200 {
            if payment_status(&market, id) == BookingPaymentStatus::Failed {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        consumer.abort();
        assert_eq!(payment_status(&market, id), BookingPaymentStatus::Failed);
    }
}
