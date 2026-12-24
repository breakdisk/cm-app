//! Consumes `hub.shipment.dispatch_requested` from hub-ops at deconsolidation.
//!
//! The shipment already has a `dispatch_queue` row from booking (SHIPMENT_CREATED).
//! At destination-hub break-bulk, hub-ops requests last-mile dispatch per shipment
//! based on the HubRoutingConfig (OwnDriver or Auto). We attempt an own-driver
//! assignment via `DriverAssignmentService::quick_dispatch`.
//!
//! Auto fallback: when the routing rule is Auto (`auto_fallback_window_mins > 0`)
//! and the own-driver assignment cannot be fulfilled, we escalate by publishing
//! `hub.shipment.carrier_booking_requested` so the carrier service books a 3PL.
//!
//! Carrier routing: hub-ops publishes that event itself. It is consumed here too,
//! so that no driver of ours is given a shipment a carrier was asked to take.
//!
//! NOTE: the fallback currently fires on immediate assignment failure rather than
//! after a wall-clock timer. A delayed re-check (waiting the full window before
//! escalating) is a future enhancement; escalating on immediate failure preserves
//! the Auto intent without a scheduler.

use logisticos_errors::AppError;
use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::{HubCarrierBookingRequested, HubDispatchRequested},
    producer::KafkaProducer,
    retry::{Permanent, RetryPolicy},
    topics::{HUB_CARRIER_BOOKING_REQUESTED, HUB_DISPATCH_REQUESTED},
};
use logisticos_types::TenantId;
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::watch;
use uuid::Uuid;

use crate::application::commands::QuickDispatchCommand;
use crate::application::services::assignment_events::announce_job_dropped;
use crate::application::services::DriverAssignmentService;
use crate::infrastructure::db::dispatch_queue_repo::{
    DispatchQueueRepository, HubArrival, PgDispatchQueueRepository,
};

/// Whether a failed own-driver dispatch should escalate to a carrier booking.
/// Auto routing (window > 0) escalates; OwnDriver (window == 0) does not.
fn should_fallback_to_carrier(auto_fallback_window_mins: i32) -> bool {
    auto_fallback_window_mins > 0
}

/// Build the carrier-booking escalation for a failed Auto dispatch.
/// Returns `None` when hub-ops supplied no configured carrier — nothing can be booked.
fn fallback_event(d: &HubDispatchRequested) -> Option<HubCarrierBookingRequested> {
    let carrier_id = d.fallback_carrier_id?;
    Some(HubCarrierBookingRequested {
        shipment_id:      d.shipment_id,
        tenant_id:        d.tenant_id,
        hub_id:           d.hub_id,
        destination_zone: d.destination_zone.clone(),
        carrier_id:       Some(carrier_id),
        service_level:    d.service_level.clone(),
        sla_hours:        d.sla_hours,
        total_cost_cents: d.total_cost_cents,
        requested_at:     chrono::Utc::now().to_rfc3339(),
    })
}

pub async fn start_hub_dispatch_consumer(
    brokers: &str,
    group_id: &str,
    pool: PgPool,
    dispatch_service: Arc<DriverAssignmentService>,
    kafka: Arc<KafkaProducer>,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(brokers, &format!("{group_id}-hub-dispatch"), &[HUB_DISPATCH_REQUESTED, HUB_CARRIER_BOOKING_REQUESTED])?
        // Safe to run again: an answered request is recorded, a shipment
        // somebody holds is left alone, and a half-made assignment is not
        // made a second time.
        .with_retry(RetryPolicy::idempotent());
    let repo = Arc::new(PgDispatchQueueRepository::new(pool));

    super::until_shutdown(shutdown, consumer.run(move |topic, json| {
        let (repo, dispatch, kafka) = (Arc::clone(&repo), Arc::clone(&dispatch_service), Arc::clone(&kafka));
        async move {
            if topic == HUB_CARRIER_BOOKING_REQUESTED {
                return handle_carrier_asked(json, &repo).await;
            }
            handle_hub_dispatch(json, &repo, &dispatch, &kafka).await
        }
    }))
    .await
}

/// A carrier was asked, by hub-ops or by this service, to take the last mile.
pub async fn handle_carrier_asked(json: serde_json::Value, repo: &PgDispatchQueueRepository) -> anyhow::Result<()> {
    let event: Event<HubCarrierBookingRequested> =
        serde_json::from_value(json).map_err(|e| Permanent(e.into()))?;
    repo.mark_carrier_asked(event.data.tenant_id, event.data.shipment_id, event.time).await
}

pub async fn handle_hub_dispatch(
    json: serde_json::Value,
    repo: &PgDispatchQueueRepository,
    dispatch_service: &DriverAssignmentService,
    kafka: &KafkaProducer,
) -> anyhow::Result<()> {
    let event: Event<HubDispatchRequested> =
        serde_json::from_value(json).map_err(|e| Permanent(e.into()))?;
    let d = event.data;
    if d.tenant_id.is_nil() {
        return Err(Permanent(anyhow::anyhow!("hub dispatch request without a tenant")).into());
    }

    if repo.hub_dispatch_answered(event.id).await? || repo.is_cancelled(d.shipment_id).await? {
        tracing::info!(shipment_id = %d.shipment_id, "hub dispatch request already answered or cancelled");
        return Ok(());
    }
    // The parcel is at the hub: an earlier leg that is over frees the row.
    let reopened = match repo.arrive_at_hub(d.tenant_id, d.shipment_id, event.time).await? {
        HubArrival::Unchanged => false,
        HubArrival::Delivered => {
            tracing::info!(shipment_id = %d.shipment_id, "hub dispatch: delivered already — no driver or carrier booked");
            return Ok(());
        }
        HubArrival::Busy => {
            // A dispatch that half happened still needs a person.
            let pending = repo
                .find_by_shipment(d.shipment_id)
                .await?
                .is_some_and(|r| r.status == "pending");
            if pending && repo.holders(d.shipment_id).await?.live_assignment {
                return Err(Permanent(anyhow::anyhow!(
                    "shipment {} is pending but has a live assignment",
                    d.shipment_id
                ))
                .into());
            }
            tracing::warn!(shipment_id = %d.shipment_id,
                "hub dispatch: work on the shipment is not over — no driver or carrier booked");
            return Ok(());
        }
        HubArrival::Arrived { reopened, released } => {
            // Takes the earlier driver off the tracking page, as an ops release does.
            for gone in released {
                announce_job_dropped(kafka, d.tenant_id, gone.driver_id, gone.route_id, vec![d.shipment_id], "at_hub").await;
            }
            reopened
        }
    };
    let row = repo
        .find_by_shipment(d.shipment_id)
        .await?
        .filter(|r| r.tenant_id == d.tenant_id);
    if let Some(row) = &row {
        let holders = repo.holders(d.shipment_id).await?;
        match row.status.as_str() {
            // No driver can be assigned, so Auto routing books a carrier.
            _ if row.earlier_leg(event.time) => {}
            // The revert after a failed assignment failed too.
            "dispatched" if !holders.anyone && row.marketplace_booking_id.is_none() => {
                return Err(Permanent(anyhow::anyhow!(
                    "shipment {} is marked dispatched but nobody holds it",
                    d.shipment_id
                ))
                .into());
            }
            // The assignment was saved and the rest of the dispatch failed.
            // Running it again would hand the job to a second driver.
            "pending" if holders.live_assignment && !reopened => {
                return Err(Permanent(anyhow::anyhow!(
                    "shipment {} is pending but has a live assignment",
                    d.shipment_id
                ))
                .into());
            }
            "pending" if row.not_before.is_none_or(|t| t <= chrono::Utc::now()) => {}
            status => {
                tracing::warn!(shipment_id = %d.shipment_id, status,
                    "hub dispatch: shipment is taken or waiting for its date — no driver or carrier booked");
                return Ok(());
            }
        }
    }

    let cmd = QuickDispatchCommand {
        shipment_id:         d.shipment_id,
        preferred_driver_id: None,
    };

    let refusal = match dispatch_service.quick_dispatch(TenantId::from_uuid(d.tenant_id), cmd).await {
        Ok(assignment) => {
            tracing::info!(
                shipment_id = %d.shipment_id,
                driver_id   = %assignment.driver_id.inner(),
                zone        = %d.destination_zone,
                "Hub last-mile dispatched to own driver"
            );
            record(event.id, &d, "driver", repo.pool()).await;
            return Ok(());
        }
        // No driver can be had. Anything else is a fault worth another try.
        Err(e @ (AppError::BusinessRule(_) | AppError::NotFound { .. })) => e,
        Err(e) => return Err(e.into()),
    };

    // Taken between the read above and the claim.
    if taken(repo, &d, event.time).await? {
        return Ok(());
    }

    if !should_fallback_to_carrier(d.auto_fallback_window_mins) {
        tracing::warn!(
            shipment_id = %d.shipment_id,
            err         = %refusal,
            "Own-driver dispatch failed (OwnDriver routing) — shipment remains queued for manual dispatch"
        );
        return Ok(());
    }
    let Some(payload) = fallback_event(&d) else {
        tracing::error!(
            hub_id      = %d.hub_id,
            shipment_id = %d.shipment_id,
            zone        = %d.destination_zone,
            "Auto routing has no carrier configured for this hub/zone — cannot fall back; shipment remains queued for manual dispatch"
        );
        return Ok(());
    };
    tracing::warn!(
        shipment_id = %d.shipment_id,
        err         = %refusal,
        "Own-driver dispatch failed under Auto routing — escalating to carrier"
    );
    // Takes turns with a store reservation of the same shipment.
    let Some(mut tx) = repo.lock_for_carrier_booking(d.tenant_id, d.shipment_id).await? else {
        tracing::info!(shipment_id = %d.shipment_id, "hub dispatch: a store has the shipment — no carrier booked");
        return Ok(());
    };
    // Under the lock no driver can claim it any more, but one may have just now.
    if taken(repo, &d, event.time).await? {
        return Ok(());
    }
    // The same id on every publish of this request's booking.
    let id = Uuid::from_u128(event.id.as_u128() ^ CARRIER_BOOKING_ID_SALT);
    let fallback = Event::with_id(id, "dispatch", HUB_CARRIER_BOOKING_REQUESTED, d.tenant_id, payload);
    kafka.publish_event(HUB_CARRIER_BOOKING_REQUESTED, &fallback).await?;
    // Recorded before the lock is let go, so a reservation sees it.
    record(event.id, &d, "carrier", &mut *tx).await;
    if let Err(e) = tx.commit().await {
        tracing::error!(shipment_id = %d.shipment_id, err = %e,
            "hub dispatch answered but not recorded — do not replay this event");
    }
    Ok(())
}

/// Somebody holds the shipment for the last mile.
async fn taken(
    repo: &PgDispatchQueueRepository,
    d: &HubDispatchRequested,
    asked_at: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<bool> {
    Ok(repo.find_by_shipment(d.shipment_id).await?.is_some_and(|r| {
        r.tenant_id == d.tenant_id && r.status != "pending" && !r.earlier_leg(asked_at)
    }))
}

const CARRIER_BOOKING_ID_SALT: u128 = 0x6875_625f_6361_7272_6965_725f_626f_6f6b;

/// Never fails the event: the driver or the carrier has been asked, and a
/// retry would ask again.
async fn record(event_id: Uuid, d: &HubDispatchRequested, answer: &str, executor: impl sqlx::PgExecutor<'_>) {
    let written =
        PgDispatchQueueRepository::record_hub_dispatch(event_id, d.tenant_id, d.shipment_id, answer, executor).await;
    if let Err(e) = written {
        tracing::error!(shipment_id = %d.shipment_id, answer, err = %e,
            "hub dispatch answered but not recorded — do not replay this event");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_routing_escalates_to_carrier() {
        assert!(should_fallback_to_carrier(30));
    }

    #[test]
    fn own_driver_routing_does_not_escalate() {
        assert!(!should_fallback_to_carrier(0));
    }

    /// `fallback_event` itself never looks at the window; `handle` gates it via
    /// `should_fallback_to_carrier`. Pin both halves so the gate cannot be dropped
    /// unnoticed: a carrier-bearing request with a non-positive window still builds
    /// an event, and the gate is what refuses it.
    #[test]
    fn out_of_window_request_is_refused_by_the_gate_not_by_fallback_event() {
        let mut d = request(Some(uuid::Uuid::new_v4()));
        for window in [0, -1, i32::MIN] {
            d.auto_fallback_window_mins = window;
            assert!(!should_fallback_to_carrier(window));
            assert!(fallback_event(&d).is_some(), "fallback_event is window-agnostic");
        }
    }

    fn request(fallback_carrier_id: Option<uuid::Uuid>) -> HubDispatchRequested {
        HubDispatchRequested {
            shipment_id:               uuid::Uuid::new_v4(),
            tenant_id:                 uuid::Uuid::new_v4(),
            hub_id:                    uuid::Uuid::new_v4(),
            destination_zone:          "Z1".into(),
            auto_fallback_window_mins: 30,
            service_level:             "standard".into(),
            sla_hours:                 48,
            total_cost_cents:          1500,
            fallback_carrier_id,
            requested_at:              "2026-11-23T00:00:00Z".into(),
        }
    }

    #[test]
    fn auto_fallback_carries_the_configured_carrier() {
        let carrier = uuid::Uuid::new_v4();
        let d = request(Some(carrier));
        let ev = fallback_event(&d).expect("carrier configured");
        assert_eq!(ev.carrier_id, Some(carrier));
        assert_eq!(ev.shipment_id, d.shipment_id);
        assert_eq!(ev.hub_id, d.hub_id);
        assert_eq!(ev.sla_hours, 48);
        assert_eq!(ev.total_cost_cents, 1500);
    }

    #[test]
    fn auto_without_a_carrier_yields_no_fallback_event() {
        assert!(fallback_event(&request(None)).is_none());
    }

    #[test]
    fn old_payload_without_the_field_decodes() {
        let json = r#"{
            "shipment_id":"00000000-0000-0000-0000-000000000001",
            "tenant_id":"00000000-0000-0000-0000-000000000002",
            "hub_id":"00000000-0000-0000-0000-000000000003",
            "destination_zone":"Z1",
            "auto_fallback_window_mins":30,
            "requested_at":"2026-11-23T00:00:00Z"
        }"#;
        let d: HubDispatchRequested = serde_json::from_str(json).expect("old payload decodes");
        assert_eq!(d.fallback_carrier_id, None);
    }
}
