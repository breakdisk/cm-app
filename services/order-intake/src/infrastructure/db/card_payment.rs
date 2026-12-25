//! A shipment waiting for its card payment. Each change is one statement whose
//! `WHERE` decides the race between the payment notice, a cancellation and a
//! change to cash.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// Marks the shipment paid and returns the events it held. `None`: it is no
/// longer waiting for this payment, or it was cancelled.
pub(super) async fn take_paid(
    pool: &PgPool,
    shipment_id: Uuid,
    intent_id: Uuid,
) -> anyhow::Result<Option<serde_json::Value>> {
    let held: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        "UPDATE order_intake.shipments SET payment_status = 'paid', updated_at = NOW()
          WHERE id = $1 AND payment_intent_id = $2
            AND payment_status = 'awaiting_payment' AND status <> 'cancelled'
         RETURNING pending_dispatch_events",
    )
    .bind(shipment_id)
    .bind(intent_id)
    .fetch_optional(pool)
    .await?;
    Ok(held.flatten())
}

/// Records that the card was charged for an order cancelled while unpaid, once
/// its refund has been asked for. Nothing is released.
pub(super) async fn mark_cancelled_paid(pool: &PgPool, shipment_id: Uuid, intent_id: Uuid) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE order_intake.shipments
            SET payment_status = 'paid', pending_dispatch_events = NULL, updated_at = NOW()
          WHERE id = $1 AND payment_intent_id = $2
            AND status = 'cancelled' AND payment_status = 'awaiting_payment'",
    )
    .bind(shipment_id)
    .bind(intent_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Turns an unpaid card order into a cash one. A packing visit's price becomes
/// the cash its driver collects, on the row and in the event still to be sent.
pub(super) async fn to_cash(
    pool: &PgPool,
    tenant_id: Uuid,
    shipment_id: Uuid,
    intent_id: Uuid,
) -> anyhow::Result<bool> {
    let done = sqlx::query(
        "UPDATE order_intake.shipments SET
             payment_status = 'not_required',
             payment_intent_id = NULL,
             checkout_url = NULL,
             booking_amount_cents = NULL,
             cod_amount_cents = CASE WHEN service_type = 'packing_delivery'
                                     THEN fee_cents ELSE cod_amount_cents END,
             pending_dispatch_events = CASE
                 WHEN service_type = 'packing_delivery' AND fee_cents IS NOT NULL
                 THEN jsonb_set(pending_dispatch_events, '{shipment_created,data,cod_amount_cents}', to_jsonb(fee_cents))
                 ELSE pending_dispatch_events END,
             updated_at = NOW()
          WHERE tenant_id = $1 AND id = $2 AND payment_intent_id = $3
            AND payment_status = 'awaiting_payment' AND status <> 'cancelled'",
    )
    .bind(tenant_id)
    .bind(shipment_id)
    .bind(intent_id)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Shipments released for dispatch before `older_than` whose events are still
/// held: whoever released them did not get to publish.
pub(super) async fn held(pool: &PgPool, older_than: DateTime<Utc>) -> anyhow::Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM order_intake.shipments
          WHERE pending_dispatch_events IS NOT NULL
            AND payment_status IN ('paid', 'not_required')
            AND status <> 'cancelled'
            AND updated_at < $1
          ORDER BY updated_at
          LIMIT 100",
    )
    .bind(older_than)
    .fetch_all(pool)
    .await?)
}

pub(super) async fn clear_held(pool: &PgPool, shipment_id: Uuid) -> anyhow::Result<()> {
    sqlx::query("UPDATE order_intake.shipments SET pending_dispatch_events = NULL WHERE id = $1")
        .bind(shipment_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub(super) async fn checkout_url(pool: &PgPool, shipment_id: Uuid) -> anyhow::Result<Option<String>> {
    let url: Option<Option<String>> =
        sqlx::query_scalar("SELECT checkout_url FROM order_intake.shipments WHERE id = $1")
            .bind(shipment_id)
            .fetch_optional(pool)
            .await?;
    Ok(url.flatten())
}
