//! Box orders in Postgres. Every query is for one tenant.

use chrono::{DateTime, Utc};
use sqlx::{postgres::PgRow, PgPool, Row};
use uuid::Uuid;

use crate::application::services::box_order_payment::{paid_by_card, PaymentFacts};
use crate::application::services::box_order_service::{
    BoxOrderRecord, BoxOrderRepository, BoxRow, Claim, NewBoxPrice, OrderFilter, PackingShipment, RepriceFacts,
};
use crate::domain::entities::shipment::PaymentRequirement;
use crate::domain::value_objects::box_offer::{OfferFrom, OfferTo};

pub struct PgBoxOrderRepository {
    pub pool: PgPool,
}

const SELECT: &str = "SELECT b.*, s.awb AS packing_awb, s.status AS packing_status,
        s.payment_status, s.fee_cents, s.booking_amount_cents, s.checkout_url, s.created_at AS booked_at,
        EXISTS (SELECT 1 FROM order_intake.shipment_events e
                 WHERE e.shipment_id = s.id AND e.to_status IN ('picked_up', 'in_transit', 'at_hub', 'out_for_delivery',
                       'delivery_attempted', 'delivered', 'partial_delivery', 'piece_exception', 'customs_hold')) AS picked_up
   FROM order_intake.box_orders b
   LEFT JOIN order_intake.shipments s ON s.id = b.packing_shipment_id AND s.tenant_id = b.tenant_id";

/// `domain::value_objects::box_order::derive_state`, for filtering in the database.
const STATE: &str = "CASE
    WHEN b.cancelled_at IS NOT NULL THEN 'cancelled'
    WHEN b.closed_at IS NOT NULL THEN 'closed'
    WHEN NOT EXISTS (SELECT 1 FROM order_intake.box_order_boxes x
                       LEFT JOIN order_intake.shipments bs ON bs.id = x.shipment_id AND bs.tenant_id = x.tenant_id
                      WHERE x.order_id = b.id AND x.tenant_id = b.tenant_id
                        AND (x.shipment_id IS NULL OR bs.status = 'cancelled')) THEN 'shipped'
    WHEN NOT b.has_packing OR s.status = 'delivered' THEN 'with_customer'
    WHEN s.status IN ('failed','returned') THEN 'packing_failed'
    WHEN s.status = 'cancelled' THEN 'cancelled'
    ELSE 'packing_ordered' END";

fn requirement(stored: &str) -> anyhow::Result<PaymentRequirement> {
    PaymentRequirement::parse(stored).ok_or_else(|| anyhow::anyhow!("unrecognized payment_status {stored:?}"))
}

/// The money columns of a joined shipment.
fn payment(r: &PgRow, shipment_id: Uuid, status: String) -> anyhow::Result<PaymentFacts> {
    Ok(PaymentFacts {
        shipment_id,
        status,
        requirement: requirement(&r.try_get::<String, _>("payment_status")?)?,
        fee_cents: r.try_get("fee_cents")?,
        charge_cents: r.try_get("booking_amount_cents")?,
        checkout_url: r.try_get("checkout_url")?,
        booked_at: r.try_get("booked_at")?,
        picked_up: r.try_get("picked_up")?,
    })
}

fn record(r: &PgRow) -> anyhow::Result<BoxOrderRecord> {
    let packing = (
        r.try_get::<Option<Uuid>, _>("packing_shipment_id")?,
        r.try_get::<Option<String>, _>("packing_awb")?,
        r.try_get::<Option<String>, _>("packing_status")?,
    );
    let packing_shipment = match packing {
        (Some(id), Some(tracking_number), Some(status)) => Some(PackingShipment {
            tracking_number,
            payment: payment(r, id, status.clone())?,
            status,
        }),
        _ => None,
    };
    Ok(BoxOrderRecord {
        id: r.try_get("id")?,
        tenant_id: r.try_get("tenant_id")?,
        account_id: r.try_get("account_id")?,
        carrier_id: r.try_get("carrier_id")?,
        carrier_name: r.try_get("carrier_name")?,
        origin_name: r.try_get("origin_name")?,
        currency: r.try_get("currency")?,
        rate_version: r.try_get("rate_version")?,
        has_packing: r.try_get("has_packing")?,
        taken_off_shipping: r.try_get("taken_off_shipping")?,
        customer_name: r.try_get("customer_name")?,
        customer_phone: r.try_get("customer_phone")?,
        customer_email: r.try_get("customer_email")?,
        address: serde_json::from_value(r.try_get("address")?)?,
        visit_on: r.try_get("visit_on")?,
        packing_total_cents: r.try_get("packing_total_cents")?,
        packing_rows: serde_json::from_value(r.try_get("packing_rows")?)?,
        packing_shipment_id: r.try_get("packing_shipment_id")?,
        idempotency_key: r.try_get("idempotency_key")?,
        created_at: r.try_get("created_at")?,
        cancelled_at: r.try_get("cancelled_at")?,
        closed_at: r.try_get("closed_at")?,
        packing_shipment,
        boxes: Vec::new(),
    })
}

impl PgBoxOrderRepository {
    async fn with_boxes(&self, tenant_id: Uuid, rows: Vec<PgRow>) -> anyhow::Result<Vec<BoxOrderRecord>> {
        let mut orders = rows.iter().map(record).collect::<anyhow::Result<Vec<_>>>()?;
        let ids: Vec<Uuid> = orders.iter().map(|o| o.id).collect();
        let boxes = sqlx::query(
            "SELECT x.id, x.order_id, x.size_id, x.size_name, x.credit_cents, s.id AS shipment_id, s.awb,
                    s.status, s.payment_status, s.fee_cents, s.booking_amount_cents, s.checkout_url,
                    s.created_at AS booked_at,
                    EXISTS (SELECT 1 FROM order_intake.shipment_events e
                             WHERE e.shipment_id = s.id AND e.to_status IN ('picked_up', 'in_transit', 'at_hub', 'out_for_delivery',
                       'delivery_attempted', 'delivered', 'partial_delivery', 'piece_exception', 'customs_hold')) AS picked_up
               FROM order_intake.box_order_boxes x
               LEFT JOIN order_intake.shipments s ON s.id = x.shipment_id AND s.tenant_id = x.tenant_id
              WHERE x.tenant_id = $1 AND x.order_id = ANY($2)
              ORDER BY x.position",
        )
        .bind(tenant_id)
        .bind(&ids)
        .fetch_all(&self.pool)
        .await?;
        for b in boxes {
            let order_id: Uuid = b.try_get("order_id")?;
            if let Some(order) = orders.iter_mut().find(|o| o.id == order_id) {
                let shipment = match (
                    b.try_get::<Option<Uuid>, _>("shipment_id")?,
                    b.try_get::<Option<String>, _>("status")?,
                ) {
                    (Some(id), Some(status)) => Some(payment(&b, id, status)?),
                    _ => None,
                };
                // A cancelled shipment sent nothing: the box is free again.
                let sent = shipment.as_ref().is_some_and(|p| p.status != "cancelled");
                order.boxes.push(BoxRow {
                    id: b.try_get("id")?,
                    size_id: b.try_get("size_id")?,
                    size_name: b.try_get("size_name")?,
                    credit_cents: b.try_get("credit_cents")?,
                    shipment_id: shipment.as_ref().filter(|_| sent).map(|p| p.shipment_id),
                    tracking_number: b.try_get::<Option<String>, _>("awb")?.filter(|_| sent),
                    payment: shipment.filter(|p| sent || p.requirement != PaymentRequirement::NotRequired),
                });
            }
        }
        Ok(orders)
    }

    async fn one(&self, tenant_id: Uuid, rows: Vec<PgRow>) -> anyhow::Result<Option<BoxOrderRecord>> {
        Ok(self.with_boxes(tenant_id, rows).await?.pop())
    }
}

type Fut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<T>> + Send + 'a>>;

impl BoxOrderRepository for PgBoxOrderRepository {
    fn insert<'a>(&'a self, o: &'a BoxOrderRecord) -> Fut<'a, bool> {
        Box::pin(async move {
            let mut tx = self.pool.begin().await?;
            let inserted = sqlx::query(
                "INSERT INTO order_intake.box_orders
                     (id, tenant_id, account_id, carrier_id, carrier_name, origin_name, currency, rate_version,
                      has_packing, taken_off_shipping, customer_name, customer_phone, customer_email, address,
                      visit_on, packing_total_cents, packing_rows, idempotency_key, created_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)
                 ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
            )
            .bind(o.id)
            .bind(o.tenant_id)
            .bind(o.account_id)
            .bind(o.carrier_id)
            .bind(&o.carrier_name)
            .bind(&o.origin_name)
            .bind(&o.currency)
            .bind(o.rate_version)
            .bind(o.has_packing)
            .bind(o.taken_off_shipping)
            .bind(&o.customer_name)
            .bind(&o.customer_phone)
            .bind(o.customer_email.as_deref())
            .bind(serde_json::to_value(&o.address)?)
            .bind(o.visit_on)
            .bind(o.packing_total_cents)
            .bind(serde_json::to_value(&o.packing_rows)?)
            .bind(&o.idempotency_key)
            .bind(o.created_at)
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() == 0 {
                return Ok(false);
            }
            for (position, b) in o.boxes.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO order_intake.box_order_boxes
                         (id, tenant_id, order_id, position, size_id, size_name, credit_cents)
                     VALUES ($1,$2,$3,$4,$5,$6,$7)",
                )
                .bind(b.id)
                .bind(o.tenant_id)
                .bind(o.id)
                .bind(i32::try_from(position)?)
                .bind(&b.size_id)
                .bind(&b.size_name)
                .bind(b.credit_cents)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok(true)
        })
    }

    fn find_by_key<'a>(&'a self, tenant_id: Uuid, key: &'a str) -> Fut<'a, Option<BoxOrderRecord>> {
        Box::pin(async move {
            let rows = sqlx::query(&format!("{SELECT} WHERE b.tenant_id = $1 AND b.idempotency_key = $2"))
                .bind(tenant_id)
                .bind(key)
                .fetch_all(&self.pool)
                .await?;
            self.one(tenant_id, rows).await
        })
    }

    fn get<'a>(&'a self, tenant_id: Uuid, id: Uuid) -> Fut<'a, Option<BoxOrderRecord>> {
        Box::pin(async move {
            let rows = sqlx::query(&format!("{SELECT} WHERE b.tenant_id = $1 AND b.id = $2"))
                .bind(tenant_id)
                .bind(id)
                .fetch_all(&self.pool)
                .await?;
            self.one(tenant_id, rows).await
        })
    }

    fn list<'a>(&'a self, f: &'a OrderFilter) -> Fut<'a, (Vec<BoxOrderRecord>, i64)> {
        Box::pin(async move {
            let filter = format!(
                "WHERE b.tenant_id = $1
                   AND ($2::uuid IS NULL OR b.account_id = $2)
                   AND ($3::uuid IS NULL OR b.carrier_id = $3)
                   AND ($4::text IS NULL OR b.customer_phone = $4)
                   AND ($5::text IS NULL OR {STATE} = $5)"
            );
            let count = format!(
                "SELECT COUNT(*) FROM order_intake.box_orders b
                   LEFT JOIN order_intake.shipments s ON s.id = b.packing_shipment_id AND s.tenant_id = b.tenant_id
                 {filter}"
            );
            let total: i64 = sqlx::query_scalar(&count)
                .bind(f.tenant_id)
                .bind(f.account_id)
                .bind(f.carrier_id)
                .bind(f.phone.as_deref())
                .bind(f.state.as_deref())
                .fetch_one(&self.pool)
                .await?;
            let page = format!("{SELECT} {filter} ORDER BY b.created_at DESC, b.id LIMIT $6 OFFSET $7");
            let rows = sqlx::query(&page)
                .bind(f.tenant_id)
                .bind(f.account_id)
                .bind(f.carrier_id)
                .bind(f.phone.as_deref())
                .bind(f.state.as_deref())
                .bind(f.limit)
                .bind(f.offset)
                .fetch_all(&self.pool)
                .await?;
            Ok((self.with_boxes(f.tenant_id, rows).await?, total))
        })
    }

    fn set_packing_shipment<'a>(&'a self, tenant_id: Uuid, id: Uuid, shipment_id: Uuid) -> Fut<'a, ()> {
        Box::pin(async move {
            sqlx::query("UPDATE order_intake.box_orders SET packing_shipment_id = $3 WHERE tenant_id = $1 AND id = $2")
                .bind(tenant_id)
                .bind(id)
                .bind(shipment_id)
                .execute(&self.pool)
                .await?;
            Ok(())
        })
    }

    fn delete<'a>(&'a self, tenant_id: Uuid, id: Uuid) -> Fut<'a, ()> {
        Box::pin(async move {
            sqlx::query("DELETE FROM order_intake.box_orders WHERE tenant_id = $1 AND id = $2 AND packing_shipment_id IS NULL")
                .bind(tenant_id)
                .bind(id)
                .execute(&self.pool)
                .await?;
            Ok(())
        })
    }

    fn claim<'a>(&'a self, tenant_id: Uuid, order_id: Uuid, box_ids: &'a [Uuid], key: &'a str) -> Fut<'a, Claim> {
        Box::pin(async move {
            let mut tx = self.pool.begin().await?;
            // The order row first: a claim and a cancel or close cannot cross.
            let open: Option<bool> = sqlx::query_scalar(
                "SELECT cancelled_at IS NULL AND closed_at IS NULL FROM order_intake.box_orders
                  WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
            )
            .bind(tenant_id)
            .bind(order_id)
            .fetch_optional(&mut *tx)
            .await?;
            // A box whose shipment was cancelled reads as neither held nor sent.
            let boxes: Vec<(Option<String>, Option<Uuid>)> = sqlx::query_as(
                "SELECT CASE WHEN s.status = 'cancelled' THEN NULL ELSE x.claimed_by END,
                        CASE WHEN s.status = 'cancelled' THEN NULL ELSE x.shipment_id END
                   FROM order_intake.box_order_boxes x
                   LEFT JOIN order_intake.shipments s ON s.id = x.shipment_id AND s.tenant_id = x.tenant_id
                  WHERE x.tenant_id = $1 AND x.order_id = $2 AND x.id = ANY($3) FOR UPDATE OF x",
            )
            .bind(tenant_id)
            .bind(order_id)
            .bind(box_ids)
            .fetch_all(&mut *tx)
            .await?;
            let free = boxes
                .iter()
                .all(|(claimed, sent)| sent.is_none() && claimed.as_deref().is_none_or(|c| c == key));
            if open != Some(true) || boxes.len() != box_ids.len() || !free {
                return Ok(Claim::Taken);
            }
            // One key, one set of boxes.
            let elsewhere: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM order_intake.box_order_boxes
                  WHERE tenant_id = $1 AND order_id = $2 AND claimed_by = $3 AND NOT (id = ANY($4)))",
            )
            .bind(tenant_id)
            .bind(order_id)
            .bind(key)
            .bind(box_ids)
            .fetch_one(&mut *tx)
            .await?;
            let fresh = boxes.iter().all(|(claimed, _)| claimed.is_none());
            // Held by `key` in part: that request was for fewer boxes.
            let in_part = !fresh && boxes.iter().any(|(claimed, _)| claimed.is_none());
            if elsewhere || in_part {
                return Ok(Claim::Taken);
            }
            sqlx::query(
                "UPDATE order_intake.box_order_boxes SET claimed_by = $4, claimed_at = NOW(), shipment_id = NULL
                  WHERE tenant_id = $1 AND order_id = $2 AND id = ANY($3)",
            )
            .bind(tenant_id)
            .bind(order_id)
            .bind(box_ids)
            .bind(key)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(if fresh { Claim::Fresh } else { Claim::Resumed })
        })
    }

    fn stale_claims<'a>(
        &'a self,
        tenant_id: Uuid,
        order_id: Uuid,
        box_ids: &'a [Uuid],
        before: DateTime<Utc>,
    ) -> Fut<'a, Vec<(String, Vec<Uuid>)>> {
        Box::pin(async move {
            Ok(sqlx::query_as(
                "SELECT claimed_by, array_agg(id) FROM order_intake.box_order_boxes
                  WHERE tenant_id = $1 AND order_id = $2 AND shipment_id IS NULL
                    AND claimed_by IN (SELECT claimed_by FROM order_intake.box_order_boxes
                          WHERE tenant_id = $1 AND order_id = $2 AND id = ANY($3)
                            AND shipment_id IS NULL AND claimed_at < $4)
                  GROUP BY claimed_by",
            )
            .bind(tenant_id)
            .bind(order_id)
            .bind(box_ids)
            .bind(before)
            .fetch_all(&self.pool)
            .await?)
        })
    }

    fn release<'a>(&'a self, tenant_id: Uuid, order_id: Uuid, key: &'a str, box_ids: &'a [Uuid]) -> Fut<'a, ()> {
        Box::pin(async move {
            sqlx::query(
                "UPDATE order_intake.box_order_boxes SET claimed_by = NULL, claimed_at = NULL
                  WHERE tenant_id = $1 AND order_id = $2 AND claimed_by = $3 AND id = ANY($4)
                    AND shipment_id IS NULL",
            )
            .bind(tenant_id)
            .bind(order_id)
            .bind(key)
            .bind(box_ids)
            .execute(&self.pool)
            .await?;
            Ok(())
        })
    }

    fn attach<'a>(
        &'a self,
        tenant_id: Uuid,
        order_id: Uuid,
        key: &'a str,
        box_ids: &'a [Uuid],
        shipment_id: Uuid,
    ) -> Fut<'a, u64> {
        Box::pin(async move {
            let done = sqlx::query(
                "UPDATE order_intake.box_order_boxes SET shipment_id = $4
                  WHERE tenant_id = $1 AND order_id = $2 AND claimed_by = $3 AND id = ANY($5)
                    AND (shipment_id IS NULL OR shipment_id = $4)",
            )
            .bind(tenant_id)
            .bind(order_id)
            .bind(key)
            .bind(shipment_id)
            .bind(box_ids)
            .execute(&self.pool)
            .await?;
            Ok(done.rows_affected())
        })
    }

    fn mark_cancelled<'a>(&'a self, tenant_id: Uuid, id: Uuid) -> Fut<'a, ()> {
        Box::pin(async move {
            sqlx::query(
                "UPDATE order_intake.box_orders SET cancelled_at = COALESCE(cancelled_at, NOW())
                  WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
            Ok(())
        })
    }

    fn mark_closed<'a>(&'a self, tenant_id: Uuid, id: Uuid) -> Fut<'a, ()> {
        Box::pin(async move {
            sqlx::query(
                "UPDATE order_intake.box_orders SET closed_at = COALESCE(closed_at, NOW())
                  WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
            Ok(())
        })
    }

    fn reprice_facts<'a>(&'a self, shipment_id: Uuid) -> Fut<'a, Option<RepriceFacts>> {
        Box::pin(async move {
            let row = sqlx::query(
                "SELECT tenant_id, partner_carrier_id, partner_rate_version, partner_origin, service_type,
                        freight_mode, status, payment_status, booking_amount_cents, fee_cents, fee_currency, fee_breakdown,
                        origin_city, origin_country_code, dest_city, dest_province, dest_country_code
                   FROM order_intake.shipments WHERE id = $1",
            )
            .bind(shipment_id)
            .fetch_optional(&self.pool)
            .await?;
            let Some(r) = row else { return Ok(None) };
            let tenant_id: Uuid = r.try_get("tenant_id")?;
            let weights: Vec<i32> = sqlx::query_scalar(
                "SELECT declared_weight_g FROM order_intake.shipment_pieces
                  WHERE shipment_id = $1 AND tenant_id = $2 ORDER BY piece_number",
            )
            .bind(shipment_id)
            .bind(tenant_id)
            .fetch_all(&self.pool)
            .await?;
            let (credit_cents, taken_off_shipping): (i64, bool) = sqlx::query_as(
                "SELECT COALESCE(SUM(x.credit_cents), 0)::bigint, COALESCE(BOOL_OR(o.taken_off_shipping), FALSE)
                   FROM order_intake.box_order_boxes x
                   JOIN order_intake.box_orders o ON o.id = x.order_id AND o.tenant_id = x.tenant_id
                  WHERE x.shipment_id = $1 AND x.tenant_id = $2",
            )
            .bind(shipment_id)
            .bind(tenant_id)
            .fetch_one(&self.pool)
            .await?;
            Ok(Some(RepriceFacts {
                tenant_id,
                carrier_id: r.try_get("partner_carrier_id")?,
                rate_version: r.try_get("partner_rate_version")?,
                origin_name: r.try_get("partner_origin")?,
                service_type: r.try_get("service_type")?,
                freight_mode: r.try_get("freight_mode")?,
                status: r.try_get("status")?,
                paid_cents: paid_by_card(
                    requirement(&r.try_get::<String, _>("payment_status")?)?,
                    r.try_get("booking_amount_cents")?,
                ),
                fee_cents: r.try_get("fee_cents")?,
                fee_currency: r.try_get("fee_currency")?,
                breakdown: r.try_get::<Option<serde_json::Value>, _>("fee_breakdown")?.unwrap_or_default(),
                weights: weights.into_iter().map(u32::try_from).collect::<Result<_, _>>()?,
                from: OfferFrom {
                    country_code: r.try_get("origin_country_code")?,
                    city: Some(r.try_get("origin_city")?),
                },
                to: OfferTo {
                    country_code: r.try_get("dest_country_code")?,
                    city: Some(r.try_get("dest_city")?),
                    province: Some(r.try_get("dest_province")?),
                },
                credit_cents,
                taken_off_shipping,
            }))
        })
    }

    fn store_box_price<'a>(&'a self, p: &'a NewBoxPrice) -> Fut<'a, bool> {
        Box::pin(async move {
            let mut tx = self.pool.begin().await?;
            let row = sqlx::query(
                "SELECT status, payment_status, fee_cents, fee_breakdown FROM order_intake.shipments
                  WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
            )
            .bind(p.shipment_id)
            .bind(p.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(r) = row else { return Ok(false) };
            let status: String = r.try_get("status")?;
            let waiting = matches!(status.as_str(), "pending" | "confirmed" | "pickup_assigned");
            let settled = matches!(
                requirement(&r.try_get::<String, _>("payment_status")?)?,
                PaymentRequirement::NotRequired | PaymentRequirement::Paid
            );
            if !waiting || !settled {
                return Ok(false);
            }
            let old: Option<i64> = r.try_get("fee_cents")?;
            let breakdown: Option<serde_json::Value> = r.try_get("fee_breakdown")?;
            let same_sizes = breakdown.is_some_and(|b| b["size_ids"] == serde_json::json!(p.size_ids));
            if old == Some(p.total_cents) && same_sizes {
                return Ok(true);
            }
            sqlx::query(
                "UPDATE order_intake.shipments SET fee_cents = $3, fee_breakdown = $4, updated_at = NOW()
                  WHERE id = $1 AND tenant_id = $2",
            )
            .bind(p.shipment_id)
            .bind(p.tenant_id)
            .bind(p.total_cents)
            .bind(&p.breakdown)
            .execute(&mut *tx)
            .await?;
            // Born published: the status did not change.
            sqlx::query(
                "INSERT INTO order_intake.shipment_events
                     (tenant_id, shipment_id, event_type, from_status, to_status, actor_id, actor_type, metadata, published_at)
                 VALUES ($1, $2, 'box_repriced', $3, $3, $4, 'driver', $5, NOW())",
            )
            .bind(p.tenant_id)
            .bind(p.shipment_id)
            .bind(status)
            .bind(p.actor_id)
            .bind(serde_json::json!({
                "old_total_cents": old,
                "new_total_cents": p.total_cents,
                "size_ids": p.size_ids,
            }))
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(true)
        })
    }
}
