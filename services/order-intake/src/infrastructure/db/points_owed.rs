//! The boxes partners are owed points money for: what the stored price took off
//! in points, once the driver has collected the box.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::application::services::shipment_service::COLLECTED;

#[derive(Debug, Serialize)]
pub struct PartnerOwed {
    pub carrier_id: Uuid,
    pub currency: String,
    pub total_cents: i64,
    pub bookings: Vec<OwedBooking>,
}

#[derive(Debug, Serialize)]
pub struct OwedBooking {
    pub shipment_id: Uuid,
    pub tracking_number: String,
    pub picked_up_at: DateTime<Utc>,
    pub points_cents: i64,
}

/// One entry per partner and currency. A booking belongs to the month (`YYYY-MM`)
/// of its first collected step, told where its currency is spent.
pub async fn list(
    pool: &PgPool,
    tenant_id: Uuid,
    only_partner: Option<Uuid>,
    month: &str,
) -> sqlx::Result<Vec<PartnerOwed>> {
    let rows = sqlx::query(
        "SELECT s.partner_carrier_id, s.fee_currency, s.id, s.tracking_number, p.picked_up_at,
                (s.fee_breakdown->>'points_discount_cents')::bigint AS points_cents
           FROM order_intake.shipments s
          CROSS JOIN LATERAL (
                 SELECT MIN(e.created_at) AS picked_up_at
                   FROM order_intake.shipment_events e
                  WHERE e.shipment_id = s.id AND e.tenant_id = s.tenant_id AND e.to_status = ANY($3)
                ) p
          WHERE s.tenant_id = $1
            AND s.partner_carrier_id IS NOT NULL
            AND ($2::uuid IS NULL OR s.partner_carrier_id = $2)
            AND s.status <> 'cancelled'
            AND s.fee_currency IS NOT NULL
            AND (s.fee_breakdown->>'points_discount_cents')::bigint > 0
            AND to_char(p.picked_up_at AT TIME ZONE
                    CASE s.fee_currency WHEN 'AED' THEN 'Asia/Dubai' WHEN 'PHP' THEN 'Asia/Manila' ELSE 'UTC' END,
                    'YYYY-MM') = $4
          ORDER BY s.partner_carrier_id, s.fee_currency, p.picked_up_at, s.id",
    )
    .bind(tenant_id)
    .bind(only_partner)
    .bind(&COLLECTED[..])
    .bind(month)
    .fetch_all(pool)
    .await?;

    let mut owed: Vec<PartnerOwed> = Vec::new();
    for row in rows {
        let carrier_id: Uuid = row.try_get("partner_carrier_id")?;
        let currency: String = row.try_get("fee_currency")?;
        let booking = OwedBooking {
            shipment_id: row.try_get("id")?,
            tracking_number: row.try_get("tracking_number")?,
            picked_up_at: row.try_get("picked_up_at")?,
            points_cents: row.try_get("points_cents")?,
        };
        match owed.last_mut() {
            Some(last) if last.carrier_id == carrier_id && last.currency == currency => {
                last.total_cents += booking.points_cents;
                last.bookings.push(booking);
            }
            _ => owed.push(PartnerOwed {
                carrier_id,
                currency,
                total_cents: booking.points_cents,
                bookings: vec![booking],
            }),
        }
    }
    Ok(owed)
}
