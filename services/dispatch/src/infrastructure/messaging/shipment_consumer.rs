//! Consumes SHIPMENT_CREATED events → inserts into dispatch_queue.
//!
//! When `auto_dispatch == true`, the consumer immediately auto-assigns the
//! shipment via `DriverAssignmentService::quick_dispatch`. `auto_dispatch` is
//! the agentic-first trigger — customer and merchant roles default it on at
//! intake time, admin defaults off. It is intentionally decoupled from
//! `booked_by_customer`, which now carries billing semantics only (drives
//! PaymentReceipt vs merchant invoice in the payments service).
//!
//! Auto-dispatch failures (e.g. no available driver) are logged but do not
//! fail the Kafka message — the shipment stays queued, and the sweep retries.
//! A failure to save the row or the home-move requirement does fail it.

use logisticos_events::{
    consumer::KafkaConsumer,
    envelope::Event,
    payloads::ShipmentCreated,
    retry::{Permanent, RetryPolicy},
    topics::SHIPMENT_CREATED,
};
use logisticos_types::{local_day::day_start, TenantId};
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::watch;
use uuid::Uuid;

use crate::application::commands::QuickDispatchCommand;
use crate::application::services::{DriverAssignmentService, OfferService};
use crate::infrastructure::db::dispatch_queue_repo::{DispatchQueueRepository, DispatchQueueRow, PgDispatchQueueRepository};
use crate::infrastructure::db::HomeRepo;

/// Midnight of the visit day where the driver goes; `None` once it has come.
fn waits_until(
    visit_on: Option<chrono::NaiveDate>,
    country_code: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    visit_on.map(|d| day_start(d, country_code)).filter(|t| *t > now)
}

pub async fn start_shipment_consumer(
    brokers: &str,
    group_id: &str,
    pool: PgPool,
    dispatch_service: Arc<DriverAssignmentService>,
    offer_service: Arc<OfferService>,
    ai_dispatch_enabled: bool,
    shutdown: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(brokers, &format!("{group_id}-shipment"), &[SHIPMENT_CREATED])?
        // Safe to run again: the row and the requirement are inserted once, and
        // only a row nothing has happened to yet is offered or assigned.
        .with_retry(RetryPolicy::idempotent());
    let home = Arc::new(HomeRepo::new(pool.clone()));
    let repo = Arc::new(PgDispatchQueueRepository::new(pool));

    super::until_shutdown(shutdown, consumer.run(move |_topic, json| {
        let (repo, home) = (Arc::clone(&repo), Arc::clone(&home));
        let (dispatch, offers) = (Arc::clone(&dispatch_service), Arc::clone(&offer_service));
        async move {
            handle_shipment_created(json, &repo, &dispatch, &offers, ai_dispatch_enabled, &home).await
        }
    }))
    .await
}

pub async fn handle_shipment_created(
    json: serde_json::Value,
    repo: &PgDispatchQueueRepository,
    dispatch_service: &DriverAssignmentService,
    offer_service: &OfferService,
    ai_dispatch_enabled: bool,
    home: &HomeRepo,
) -> anyhow::Result<()> {
    let event: Event<ShipmentCreated> =
        serde_json::from_value(json).map_err(|e| Permanent(e.into()))?;
    // Use tenant_id from the Event envelope (authoritative), not merchant_id from the payload
    let tenant_id = event.tenant_id;
    let d = event.data;
    let shipment_id = d.shipment_id;
    let booked_by_customer = d.booked_by_customer;
    let auto_dispatch = d.auto_dispatch;
    let home_move = d.home_move.clone();

    if repo.is_cancelled(shipment_id).await? {
        tracing::info!(shipment_id = %shipment_id, "shipment.created for a cancelled shipment — not queued");
        return Ok(());
    }

    // Two country codes that differ. Anything that is no code counts as domestic.
    let cross_border = matches!(
        (d.origin_country.as_deref().map(str::trim), d.destination_country.as_deref().map(str::trim)),
        (Some(from), Some(to)) if from.len() == 2 && to.len() == 2 && !from.eq_ignore_ascii_case(to)
    );

    let row = DispatchQueueRow {
        id:                   Uuid::new_v4(),
        tenant_id,
        shipment_id,
        customer_id:          d.customer_id,  // From ShipmentCreated payload
        customer_name:        d.customer_name,
        customer_phone:       d.customer_phone,
        customer_email:       if d.customer_email.is_empty() { None } else { Some(d.customer_email) },
        tracking_number:      if d.tracking_number.is_empty() { None } else { Some(d.tracking_number) },
        dest_address_line1:   d.destination_address,
        dest_city:            d.destination_city,
        dest_province:        d.destination_province,
        dest_postal_code:     d.destination_postal_code,
        dest_lat:             d.destination_lat,
        dest_lng:             d.destination_lng,
        origin_address_line1: d.origin_address,
        origin_city:          d.origin_city,
        origin_province:      d.origin_province,
        origin_postal_code:   d.origin_postal_code,
        origin_lat:           d.origin_lat,
        origin_lng:           d.origin_lng,
        cod_amount_cents:     d.cod_amount_cents,
        special_instructions: d.special_instructions.clone(),
        service_type:         d.service_type,
        merchant_name:        d.merchant_name,
        delivery_category:    d.delivery_category,
        weight_grams:         i64::from(d.weight_grams),
        status:               "pending".to_string(),
        auto_dispatch_attempts: 0,
        last_dispatch_error:    None,
        last_attempt_at:        None,
        queued_at:              None,
        dispatched_at:          None,
        marketplace_booking_id: None,
        not_before:             waits_until(d.visit_on, d.origin_country.as_deref().unwrap_or(""), chrono::Utc::now()),
        cross_border,
        at_hub:                 false,
        partner_carrier_id:     d.partner_carrier_id,
    };

    repo.upsert(&row).await?;
    tracing::info!(shipment_id = %shipment_id, booked_by_customer, auto_dispatch, "Shipment added to dispatch queue");

    if let Some(req) = &home_move {
        home.save_requirement(tenant_id, shipment_id, req).await?;
    }
    // Booked for a later day: the sweep takes it then.
    if let Some(day) = d.visit_on.filter(|_| row.not_before.is_some()) {
        tracing::info!(shipment_id = %shipment_id, %day, "shipment waits for its visit day");
        return Ok(());
    }
    // The row may be days old: a redelivery, or a replayed dead letter. One
    // that has been offered, assigned or moved on is not offered again.
    if !repo.is_untouched(shipment_id, home_move.is_some()).await? {
        tracing::info!(shipment_id = %shipment_id, "shipment already acted on — nothing to offer or assign");
        return Ok(());
    }

    // A whole-home move is offered to the leads who can meet it. It never
    // falls through to the nearest driver.
    if home_move.is_some() {
        match offer_service.broadcast(TenantId::from_uuid(tenant_id), shipment_id).await {
            Ok(offer) => tracing::info!(shipment_id = %shipment_id, offer_id = %offer.id, "Home move offered to leads"),
            Err(e) => tracing::warn!(shipment_id = %shipment_id, reason = %e, "Home move not offered — it waits for ops"),
        }
        return Ok(());
    }

    // Agentic-first: if the order-intake handler flagged this shipment for
    // auto-dispatch, assign the best available driver immediately.
    //
    // When AI_DISPATCH_ENABLED=true the Python DispatchAgent handles assignment
    // by consuming the same Kafka event and calling back via the internal
    // /v1/internal/shipments/:id/assign endpoint. We skip the heuristic here
    // to avoid a race condition where both paths attempt assignment.
    //
    // When AI dispatch is off (default), the heuristic runs synchronously as before.
    if auto_dispatch {
        if ai_dispatch_enabled {
            tracing::info!(
                shipment_id = %shipment_id,
                "AI dispatch enabled — deferring assignment to DispatchAgent (Kafka-triggered)"
            );
        } else {
            // Gig-first: try broadcasting to the nearby part-time pool so the
            // fastest driver grabs it. broadcast() errors when there are no
            // eligible gig drivers (or no coords) — in that case fall through
            // to 1:1 quick_dispatch, which assigns the nearest available driver
            // (full-time included). Unclaimed offers expire back to 'pending'
            // and the dispatch sweep then 1:1-assigns them, so nothing is lost.
            let tid = TenantId::from_uuid(tenant_id);
            match offer_service.broadcast(tid.clone(), shipment_id).await {
                Ok(offer) => {
                    tracing::info!(
                        shipment_id = %shipment_id,
                        offer_id    = %offer.id,
                        "Shipment auto-broadcast to gig pool (wave 1)"
                    );
                    return Ok(());
                }
                Err(e) => {
                    tracing::info!(
                        shipment_id = %shipment_id,
                        reason      = %e,
                        "No gig broadcast — falling back to 1:1 auto-dispatch"
                    );
                }
            }

            let cmd = QuickDispatchCommand {
                shipment_id,
                preferred_driver_id: None,
            };
            match dispatch_service
                .quick_dispatch(tid, cmd)
                .await
            {
                Ok(assignment) => {
                    tracing::info!(
                        shipment_id = %shipment_id,
                        driver_id   = %assignment.driver_id.inner(),
                        "Shipment auto-dispatched (heuristic)"
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        shipment_id = %shipment_id,
                        err         = %e,
                        "Auto-dispatch failed — shipment remains in queue for manual dispatch"
                    );
                    if let Err(record_err) = repo
                        .record_failed_attempt(shipment_id, &e.to_string())
                        .await
                    {
                        tracing::error!(
                            shipment_id = %shipment_id,
                            err         = %record_err,
                            "Failed to record auto-dispatch attempt on dispatch_queue"
                        );
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::waits_until;
    use chrono::{NaiveDate, TimeZone, Utc};

    #[test]
    fn only_a_day_still_to_come_holds_the_job() {
        let at = |d, h| Utc.with_ymd_and_hms(2026, 12, d, h, 0, 0).unwrap();
        let now = at(25, 9);
        let day = |d| NaiveDate::from_ymd_opt(2026, 12, d);
        assert_eq!(waits_until(day(28), "AE", now), Some(at(27, 20)));
        assert_eq!(waits_until(day(28), "PH", now), Some(at(27, 16)));
        assert_eq!(waits_until(day(25), "AE", now), None);
        assert_eq!(waits_until(day(20), "AE", now), None);
        assert_eq!(waits_until(None, "AE", now), None);
    }

    /// Ordered at 00:23 in Abu Dhabi for that same day: still the day before in UTC.
    #[test]
    fn today_just_after_midnight_does_not_wait() {
        let now = Utc.with_ymd_and_hms(2026, 12, 25, 20, 23, 0).unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 26);
        assert_eq!(waits_until(today, "AE", now), None);
    }
}
