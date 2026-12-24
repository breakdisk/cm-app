use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::domain::entities::{Fulfilment, LegStatus, Order, OrderSource, OrderStatus, PaymentMethod, PaymentStatus, VendorLeg};
use crate::domain::repositories::OrderRepository;

pub struct PgOrderRepository { pool: PgPool }

impl PgOrderRepository {
    pub fn new(pool: PgPool) -> Self { Self { pool } }
}

fn order_status(s: &str) -> anyhow::Result<OrderStatus> {
    Ok(match s {
        "placed"           => OrderStatus::Placed,
        "awaiting_courier" => OrderStatus::AwaitingCourier,
        "collecting"       => OrderStatus::Collecting,
        "delivering"       => OrderStatus::Delivering,
        "delivered"        => OrderStatus::Delivered,
        "cancelled"        => OrderStatus::Cancelled,
        "failed"           => OrderStatus::Failed,
        other => anyhow::bail!("unknown order status in database: {other}"),
    })
}

fn payment_method(s: &str) -> anyhow::Result<PaymentMethod> {
    Ok(match s {
        "cod"    => PaymentMethod::Cod,
        "online" => PaymentMethod::Online,
        other => anyhow::bail!("unknown payment method in database: {other}"),
    })
}

fn payment_status(s: &str) -> anyhow::Result<PaymentStatus> {
    Ok(match s {
        "pending"    => PaymentStatus::Pending,
        "authorized" => PaymentStatus::Authorized,
        "captured"   => PaymentStatus::Captured,
        "voided"     => PaymentStatus::Voided,
        "failed"     => PaymentStatus::Failed,
        "refund_pending" => PaymentStatus::RefundPending,
        "refunded"   => PaymentStatus::Refunded,
        other => anyhow::bail!("unknown payment status in database: {other}"),
    })
}

/// Reads `orders.fulfilment`, defaulting to `Delivery` for a row written before
/// the column existed. `try_get` rather than `get`, so a pre-migration read is
/// a default rather than a panic.
fn fulfilment_of(r: &sqlx::postgres::PgRow) -> anyhow::Result<Fulfilment> {
    let raw: String = r.try_get("fulfilment").unwrap_or_else(|_| "delivery".into());
    Fulfilment::from_wire(&raw).ok_or_else(|| anyhow::anyhow!("unknown order fulfilment: {raw}"))
}

/// `app` for a row read before migration 0039.
fn source_of(r: &sqlx::postgres::PgRow) -> anyhow::Result<OrderSource> {
    let raw: String = r.try_get("source").unwrap_or_else(|_| "app".into());
    match raw.as_str() {
        "app" => Ok(OrderSource::App),
        "web" => Ok(OrderSource::Web),
        other => anyhow::bail!("unknown order source in database: {other}"),
    }
}

fn leg_status(s: &str) -> anyhow::Result<LegStatus> {
    LegStatus::from_wire(s).ok_or_else(|| anyhow::anyhow!("unknown leg status: {s}"))
}

#[async_trait]
impl OrderRepository for PgOrderRepository {
    async fn save(&self, o: &Order) -> anyhow::Result<()> {
        // One transaction: an order without its legs is an unsettleable order,
        // and legs without their order are orphaned money.
        let mut tx = self.pool.begin().await?;

        sqlx::query(
            r#"
            INSERT INTO omnideliv.orders (
                id, tenant_id, customer_id, basket_id, plan_id, status,
                goods_total_cents, delivery_fee_cents, tip_cents, grand_total_cents,
                courier_trip_cents, courier_task_id, placed_at, delivered_at,
                delivery_lat, delivery_lng, customer_name, customer_phone, courier_user_id,
                delivery_note, payment_method, payment_status, payment_intent_id,
                prepaid_amount_cents, payment_authorized_at, pending_offer_card,
                payment_checkout_url, fulfilment,
                exception_open_at, refunded_cents, failure_reason, exception_open_id,
                source
            ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,
                      $21,$22,$23,$24,$25,$26,$27,$28,$29,$30,$31,$32,$33)
            ON CONFLICT (id) DO UPDATE SET
                -- An ended order stays ended: a writer that read it earlier must
                -- not reopen it. The payment columns below still move, so money
                -- taken in that gap is recorded and the sweep can return it.
                status          = CASE
                    WHEN omnideliv.orders.status IN ('cancelled', 'failed', 'delivered')
                     AND EXCLUDED.status NOT IN ('cancelled', 'failed', 'delivered')
                    THEN omnideliv.orders.status
                    ELSE EXCLUDED.status END,
                courier_task_id = EXCLUDED.courier_task_id,
                delivered_at    = EXCLUDED.delivered_at,
                -- COALESCE, not a plain assignment: an order loaded from before
                -- migration 0013 carries NULL coordinates, and saving it after a
                -- status change must not erase a destination that was set since.
                delivery_lat    = COALESCE(EXCLUDED.delivery_lat, omnideliv.orders.delivery_lat),
                delivery_lng    = COALESCE(EXCLUDED.delivery_lng, omnideliv.orders.delivery_lng),
                -- Same reasoning, same trap: the recovery sweep and the courier
                -- consumer both save orders they loaded, and neither knows a
                -- contact. A plain assignment would erase the customer's phone
                -- on the first status change after checkout.
                customer_name   = COALESCE(EXCLUDED.customer_name, omnideliv.orders.customer_name),
                delivery_note   = COALESCE(EXCLUDED.delivery_note, omnideliv.orders.delivery_note),
                customer_phone  = COALESCE(EXCLUDED.customer_phone, omnideliv.orders.customer_phone),
                courier_user_id = COALESCE(EXCLUDED.courier_user_id, omnideliv.orders.courier_user_id),
                -- Mutable after creation — the payment.intent.authorized
                -- consumer, the courier-milestone capture, and the recovery
                -- sweep's void all advance these on an already-persisted order.
                -- `payment_method`, `prepaid_amount_cents` and `source` are
                -- deliberately absent from this list: they are fixed at checkout
                -- and never change again, like `goods_total_cents` above them.
                payment_status         = EXCLUDED.payment_status,
                payment_intent_id      = EXCLUDED.payment_intent_id,
                payment_authorized_at  = EXCLUDED.payment_authorized_at,
                -- Failure and refund bookkeeping. `exception_open_at` is a plain
                -- assignment because clearing it is the point (ops resolved the
                -- exception); the other two only ever gain a value, so a stale
                -- load that predates them must not erase what a later save wrote.
                exception_open_at = EXCLUDED.exception_open_at,
                exception_open_id = EXCLUDED.exception_open_id,
                refunded_cents    = COALESCE(EXCLUDED.refunded_cents, omnideliv.orders.refunded_cents),
                failure_reason    = COALESCE(EXCLUDED.failure_reason, omnideliv.orders.failure_reason)
            "#,
        )
        .bind(o.id).bind(o.tenant_id).bind(o.customer_id).bind(o.basket_id).bind(o.plan_id)
        .bind(o.status.as_str())
        .bind(o.goods_total_cents).bind(o.delivery_fee_cents).bind(o.tip_cents)
        .bind(o.grand_total_cents).bind(o.courier_trip_cents)
        .bind(o.courier_task_id).bind(o.placed_at).bind(o.delivered_at)
        .bind(o.delivery_lat).bind(o.delivery_lng)
        .bind(&o.customer_name).bind(&o.customer_phone).bind(o.courier_user_id)
        .bind(&o.delivery_note)
        .bind(o.payment_method.as_str()).bind(o.payment_status.as_str())
        .bind(o.payment_intent_id).bind(o.prepaid_amount_cents).bind(o.payment_authorized_at)
        .bind(&o.pending_offer_card)
        .bind(&o.payment_checkout_url)
        .bind(o.fulfilment.as_str())
        .bind(o.exception_open_at).bind(o.refunded_cents).bind(&o.failure_reason)
        .bind(o.exception_open_id)
        .bind(o.source.as_str())
        .execute(&mut *tx).await?;

        for l in &o.legs {
            sqlx::query(
                r#"
                INSERT INTO omnideliv.order_vendor_legs (
                    id, order_id, tenant_id, vendor_id, goods_subtotal_cents,
                    commission_bps, commission_cents, payout_cents, status,
                    picked_up_at, created_at
                ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
                ON CONFLICT (id) DO UPDATE SET
                    -- A refusal is final, and a collected leg does not go back
                    -- to waiting: a writer that read the leg before either must
                    -- not undo it.
                    status       = CASE
                        WHEN omnideliv.order_vendor_legs.status = 'rejected'
                          OR (omnideliv.order_vendor_legs.status = 'picked_up'
                              AND EXCLUDED.status IN ('pending', 'accepted', 'preparing', 'ready'))
                        THEN omnideliv.order_vendor_legs.status
                        ELSE EXCLUDED.status END,
                    picked_up_at = COALESCE(EXCLUDED.picked_up_at,
                                            omnideliv.order_vendor_legs.picked_up_at)
                "#,
            )
            .bind(l.id).bind(l.order_id).bind(l.tenant_id).bind(l.vendor_id)
            .bind(l.goods_subtotal_cents).bind(l.commission_bps)
            .bind(l.commission_cents).bind(l.payout_cents)
            .bind(l.status.as_str()).bind(l.picked_up_at).bind(l.created_at)
            .execute(&mut *tx).await?;
        }

        tx.commit().await?;
        Ok(())
    }

    async fn find_awaiting_courier(&self) -> anyhow::Result<Vec<Order>> {
        // Legs are not loaded: the sweep only reads status and placed_at, and
        // fetching every leg for every stuck order would make an operational
        // sweep proportional to basket size for no benefit.
        let rows = sqlx::query(
            // `fulfilment = 'delivery'` is load-bearing, not a tidy-up: a
            // dine-in order is never awaiting a courier, and without this the
            // recovery sweep would re-offer couriers for food already sitting
            // on a table — and eventually escalate or void it for never being
            // collected.
            "SELECT * FROM omnideliv.orders
              WHERE fulfilment = 'delivery'
                AND status IN ('placed', 'awaiting_courier')
              ORDER BY placed_at ASC
              LIMIT 500",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            out.push(order_from_row(r, Vec::new())?);
        }
        Ok(out)
    }

    async fn find_refund_outstanding(&self) -> anyhow::Result<Vec<Order>> {
        // Legs are not loaded, for the same reason as `find_awaiting_courier`:
        // the retry only reads status, payment fields and the intent id.
        let rows = sqlx::query(
            "SELECT * FROM omnideliv.orders
              WHERE status IN ('failed', 'cancelled')
                AND (payment_status IN ('captured', 'refund_pending')
                     OR (payment_status = 'authorized' AND payment_method = 'online'))
                AND payment_intent_id IS NOT NULL
              ORDER BY placed_at ASC
              LIMIT 200",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            out.push(order_from_row(r, Vec::new())?);
        }
        Ok(out)
    }

    async fn set_authorization_owed(&self, tenant_id: Uuid, order_id: Uuid) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE omnideliv.orders SET stores_untold = TRUE, offer_owed = TRUE
              WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(order_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn claim_store_notice(&self, tenant_id: Uuid, order_id: Uuid) -> anyhow::Result<bool> {
        let claimed = sqlx::query(
            "UPDATE omnideliv.orders SET stores_untold = FALSE
              WHERE tenant_id = $1 AND id = $2 AND stores_untold",
        )
        .bind(tenant_id)
        .bind(order_id)
        .execute(&self.pool)
        .await?;
        Ok(claimed.rows_affected() == 1)
    }

    async fn offer_owed(&self, tenant_id: Uuid, order_id: Uuid) -> anyhow::Result<bool> {
        let owed: Option<bool> = sqlx::query_scalar(
            "SELECT offer_owed FROM omnideliv.orders WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(order_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(owed.unwrap_or(false))
    }

    async fn record_offer(
        &self,
        tenant_id: Uuid,
        order_id:  Uuid,
        task_id:   Option<Uuid>,
    ) -> anyhow::Result<bool> {
        let status: Option<String> = sqlx::query_scalar(
            "UPDATE omnideliv.orders
                SET offer_owed      = FALSE,
                    courier_task_id = CASE WHEN status = 'placed' THEN $3 ELSE courier_task_id END,
                    status          = CASE WHEN status = 'placed' AND $3::uuid IS NOT NULL
                                           THEN 'awaiting_courier' ELSE status END
              WHERE tenant_id = $1 AND id = $2
          RETURNING status",
        )
        .bind(tenant_id)
        .bind(order_id)
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(matches!(status.as_deref(), Some("cancelled" | "failed")))
    }

    async fn find_authorization_owed(&self) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        let rows = sqlx::query_as(
            "SELECT tenant_id, id FROM omnideliv.orders
              WHERE (stores_untold OR offer_owed)
                AND status = 'placed'
                AND payment_status = 'authorized'
              ORDER BY placed_at ASC
              LIMIT 200",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn claim_reoffer(
        &self,
        tenant_id:   Uuid,
        order_id:    Uuid,
        grace_mins:  i64,
        window_mins: i64,
    ) -> anyhow::Result<bool> {
        // A concurrent caller waits on the row, then fails the lease condition.
        // The lease is shorter than the sweep's minute and longer than an offer.
        let taken = sqlx::query(
            "UPDATE omnideliv.orders SET reoffer_claimed_at = NOW()
              WHERE tenant_id = $1 AND id = $2
                AND fulfilment = 'delivery' AND status = 'placed' AND courier_task_id IS NULL
                AND payment_method = 'online' AND payment_status = 'authorized'
                AND NOT offer_owed
                AND COALESCE(payment_authorized_at, placed_at) <= NOW() - make_interval(mins => $3::int)
                AND COALESCE(payment_authorized_at, placed_at) >  NOW() - make_interval(mins => $4::int)
                AND (reoffer_claimed_at IS NULL OR reoffer_claimed_at < NOW() - INTERVAL '50 seconds')",
        )
        .bind(tenant_id)
        .bind(order_id)
        .bind(grace_mins)
        .bind(window_mins)
        .execute(&self.pool)
        .await?;
        Ok(taken.rows_affected() == 1)
    }

    async fn set_offer_withdrawal_pending(
        &self,
        tenant_id: Uuid,
        order_id:  Uuid,
        pending:   bool,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "UPDATE omnideliv.orders SET offer_withdrawal_pending = $3
              WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(order_id)
        .bind(pending)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn find_offer_withdrawals_pending(&self) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        let rows = sqlx::query_as(
            "SELECT tenant_id, id FROM omnideliv.orders
              WHERE offer_withdrawal_pending
              ORDER BY placed_at ASC
              LIMIT 200",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn find_dine_in_unsettled(
        &self,
        after: Option<(chrono::DateTime<chrono::Utc>, Uuid)>,
        limit: i64,
    ) -> anyhow::Result<Vec<crate::domain::repositories::UnsettledTable>> {
        // `fulfilment = 'dine_in'` is load-bearing: the delivery path settles
        // through courier events, and a delivery leg at `served` cannot exist.
        // Keyset paging on (placed_at, id): an OFFSET would skip or repeat rows
        // as earlier orders settle mid-sweep.
        let (after_at, after_id) = match after {
            Some((at, id)) => (Some(at), Some(id)),
            None => (None, None),
        };
        let rows = sqlx::query(
            r#"
            SELECT o.tenant_id, o.id, o.placed_at
              FROM omnideliv.orders o
             WHERE o.fulfilment = 'dine_in'
               AND o.status NOT IN ('cancelled', 'failed')
               AND (
                    (o.payment_method = 'online' AND o.payment_status = 'authorized')
                 OR EXISTS (SELECT 1 FROM omnideliv.order_vendor_legs l
                             WHERE l.order_id = o.id AND l.status = 'served')
               )
               AND ($1::timestamptz IS NULL OR (o.placed_at, o.id) > ($1, $2::uuid))
             ORDER BY o.placed_at ASC, o.id ASC
             LIMIT $3
            "#,
        )
        .bind(after_at)
        .bind(after_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| crate::domain::repositories::UnsettledTable {
                tenant_id: r.get("tenant_id"),
                order_id:  r.get("id"),
                placed_at: r.get("placed_at"),
            })
            .collect())
    }

    async fn settle_table_payment(
        &self,
        tenant_id: Uuid,
        order_id:  Uuid,
        to:        PaymentStatus,
        cancel:    bool,
    ) -> anyhow::Result<bool> {
        let r = sqlx::query(
            r#"
            UPDATE omnideliv.orders
               SET payment_status = $3,
                   status         = CASE WHEN $4 THEN 'cancelled' ELSE status END
             WHERE id             = $1
               AND tenant_id      = $2
               AND fulfilment     = 'dine_in'
               AND payment_status = 'authorized'
            "#,
        )
        .bind(order_id)
        .bind(tenant_id)
        .bind(to.as_str())
        .bind(cancel)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    async fn find_delivery_all_refused(&self, limit: i64) -> anyhow::Result<Vec<(Uuid, Uuid)>> {
        // "Every leg refused" is: at least one leg, and no leg that is not
        // rejected or failed. Statuses match `LegStatus::declined`.
        let rows = sqlx::query(
            r#"
            SELECT o.tenant_id, o.id
              FROM omnideliv.orders o
             WHERE o.fulfilment = 'delivery'
               AND (o.status IN ('placed', 'awaiting_courier')
                    OR (o.status = 'collecting' AND o.payment_method = 'cod'))
               AND (o.payment_method = 'cod' OR o.payment_status = 'authorized')
               AND EXISTS (SELECT 1 FROM omnideliv.order_vendor_legs l
                            WHERE l.order_id = o.id)
               AND NOT EXISTS (SELECT 1 FROM omnideliv.order_vendor_legs l
                                WHERE l.order_id = o.id
                                  AND l.status NOT IN ('rejected', 'failed'))
             ORDER BY o.placed_at ASC
             LIMIT $1
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(|r| (r.get("tenant_id"), r.get("id"))).collect())
    }

    async fn cancel_refused_delivery(
        &self,
        tenant_id: Uuid,
        order_id:  Uuid,
        voided:    bool,
    ) -> anyhow::Result<bool> {
        let r = sqlx::query(
            r#"
            UPDATE omnideliv.orders
               SET status         = 'cancelled',
                   payment_status = CASE WHEN $3 THEN 'voided' ELSE payment_status END,
                   exception_open_at = NULL,
                   exception_open_id = NULL
             WHERE id         = $1
               AND tenant_id  = $2
               AND fulfilment = 'delivery'
               AND (status IN ('placed', 'awaiting_courier')
                    OR (status = 'collecting' AND payment_method = 'cod'))
               AND (NOT $3 OR payment_status = 'authorized')
            "#,
        )
        .bind(order_id)
        .bind(tenant_id)
        .bind(voided)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    async fn list_summaries_for_customer(
        &self,
        tenant_id:   Uuid,
        customer_id: Uuid,
        limit:       i64,
    ) -> anyhow::Result<Vec<crate::domain::repositories::OrderSummary>> {
        // Every column is qualified. `orders`, `order_vendor_legs` and
        // `vendors` all carry tenant_id/created_at, and an unqualified name
        // across a three-way join is rejected outright as ambiguous.
        //
        // LEFT JOINs so an order with no legs still appears — a broken order is
        // exactly the one a customer needs to see.
        let rows = sqlx::query(
            r#"
            SELECT o.id                AS id,
                   o.basket_id         AS basket_id,
                   o.status            AS status,
                   o.goods_total_cents  AS goods_total_cents,
                   o.delivery_fee_cents AS delivery_fee_cents,
                   o.tip_cents          AS tip_cents,
                   o.grand_total_cents AS grand_total_cents,
                   o.payment_method    AS payment_method,
                   o.payment_status    AS payment_status,
                   o.prepaid_amount_cents AS prepaid_amount_cents,
                   o.placed_at         AS placed_at,
                   o.delivered_at      AS delivered_at,
                   COALESCE(SUM(l.goods_subtotal_cents)
                            FILTER (WHERE l.status IN ('rejected', 'failed')), 0)::BIGINT
                       AS refused_goods_cents,
                   COALESCE(BOOL_AND(l.status IN ('rejected', 'failed')), FALSE) AS every_leg_declined,
                   COUNT(l.id)         AS stops_total,
                   COALESCE(STRING_AGG(DISTINCT v.name, ', '), '') AS vendor_names
              FROM omnideliv.orders o
              LEFT JOIN omnideliv.order_vendor_legs l ON l.order_id  = o.id
              LEFT JOIN omnideliv.vendors          v ON v.id        = l.vendor_id
             WHERE o.tenant_id = $1 AND o.customer_id = $2
             GROUP BY o.id
             ORDER BY o.placed_at DESC
             LIMIT $3
            "#,
        )
        .bind(tenant_id)
        .bind(customer_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .iter()
            .map(|r| crate::domain::repositories::OrderSummary {
                id:                r.get("id"),
                basket_id:         r.get("basket_id"),
                status:            r.get("status"),
                goods_total_cents:  r.get("goods_total_cents"),
                delivery_fee_cents: r.get("delivery_fee_cents"),
                tip_cents:          r.get("tip_cents"),
                grand_total_cents: r.get("grand_total_cents"),
                payment_method:    r.get("payment_method"),
                payment_status:    r.get("payment_status"),
                prepaid_amount_cents: r.get("prepaid_amount_cents"),
                cod_amount_cents:  cash_due_of(r),
                stops_total:       r.get("stops_total"),
                vendor_names:      r.get("vendor_names"),
                placed_at:         r.get("placed_at"),
                delivered_at:      r.get("delivered_at"),
            })
            .collect())
    }

    async fn count_open_cash(&self, tenant_id: Uuid, customer_id: Uuid) -> anyhow::Result<i64> {
        let n = sqlx::query_scalar(
            "SELECT COUNT(*) FROM omnideliv.orders
              WHERE tenant_id = $1 AND customer_id = $2
                AND payment_method = 'cod' AND fulfilment = 'delivery'
                AND status NOT IN ('delivered', 'cancelled', 'failed')",
        )
        .bind(tenant_id)
        .bind(customer_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(n)
    }

    async fn mark_escalated(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<bool> {
        // `escalated_at IS NULL` makes this the once-only gate; the status
        // guard keeps a stamp from landing on an order that was claimed
        // between the sweep's read and this write.
        let res = sqlx::query(
            "UPDATE omnideliv.orders
                SET escalated_at = NOW()
              WHERE id = $1 AND tenant_id = $2
                AND escalated_at IS NULL
                AND status IN ('placed', 'awaiting_courier')",
        )
        .bind(id).bind(tenant_id)
        .execute(&self.pool).await?;
        Ok(res.rows_affected() == 1)
    }

    async fn list_escalated(&self, tenant_id: Uuid)
        -> anyhow::Result<Vec<crate::domain::repositories::EscalatedOrder>>
    {
        // Qualified columns and LEFT JOINs for the same reasons as
        // `list_summaries_for_customer`. Bounded: a queue a human reads.
        let rows = sqlx::query(
            r#"
            SELECT o.id AS id, o.placed_at AS placed_at, o.escalated_at AS escalated_at,
                   o.status AS status, o.payment_method AS payment_method,
                   o.payment_status AS payment_status,
                   o.grand_total_cents AS grand_total_cents,
                   o.prepaid_amount_cents AS prepaid_amount_cents,
                   o.delivery_lat AS delivery_lat, o.delivery_lng AS delivery_lng,
                   COALESCE(SUM(l.goods_subtotal_cents)
                            FILTER (WHERE l.status IN ('rejected', 'failed')), 0)::BIGINT
                       AS refused_goods_cents,
                   COALESCE(BOOL_AND(l.status IN ('rejected', 'failed')), FALSE) AS every_leg_declined,
                   COUNT(l.id) AS stops_total,
                   COALESCE(STRING_AGG(DISTINCT v.name, ', '), '') AS vendor_names,
                   (SELECT MAX(t.server_timestamp)
                      FROM omnideliv.order_telemetry_logs t
                     WHERE t.order_id = o.id AND t.tenant_id = o.tenant_id
                       AND t.event_type = 'courier.reoffered') AS last_reoffered_at
              FROM omnideliv.orders o
              LEFT JOIN omnideliv.order_vendor_legs l ON l.order_id = o.id
              LEFT JOIN omnideliv.vendors          v ON v.id       = l.vendor_id
             WHERE o.tenant_id = $1
               AND o.escalated_at IS NOT NULL
               AND o.status IN ('placed', 'awaiting_courier')
             GROUP BY o.id
             ORDER BY o.placed_at ASC
             LIMIT 200
            "#,
        )
        .bind(tenant_id)
        .fetch_all(&self.pool).await?;

        Ok(rows.iter().map(|r| crate::domain::repositories::EscalatedOrder {
            id:                r.get("id"),
            placed_at:         r.get("placed_at"),
            escalated_at:      r.get("escalated_at"),
            status:            r.get("status"),
            payment_method:    r.get("payment_method"),
            payment_status:    r.get("payment_status"),
            grand_total_cents: r.get("grand_total_cents"),
            cod_amount_cents:  cash_due_of(r),
            delivery_lat:      r.get("delivery_lat"),
            delivery_lng:      r.get("delivery_lng"),
            stops_total:       r.get("stops_total"),
            vendor_names:      r.get("vendor_names"),
            last_reoffered_at: r.get("last_reoffered_at"),
        }).collect())
    }

    async fn list_held(&self, tenant_id: Uuid, min_minutes: i64)
        -> anyhow::Result<Vec<crate::domain::repositories::HeldOrder>>
    {
        // The claim time is on the timeline, not the order. MIN, because a
        // redelivered claim appends another row. Without one the age falls back
        // to `placed_at`, so the order is still listed.
        let rows = sqlx::query(
            r#"
            SELECT o.id AS id, o.placed_at AS placed_at, o.status AS status,
                   o.payment_method AS payment_method, o.payment_status AS payment_status,
                   o.grand_total_cents AS grand_total_cents,
                   o.prepaid_amount_cents AS prepaid_amount_cents,
                   o.delivery_lat AS delivery_lat, o.delivery_lng AS delivery_lng,
                   COALESCE(SUM(l.goods_subtotal_cents)
                            FILTER (WHERE l.status IN ('rejected', 'failed')), 0)::BIGINT
                       AS refused_goods_cents,
                   COALESCE(BOOL_AND(l.status IN ('rejected', 'failed')), FALSE) AS every_leg_declined,
                   o.exception_open_at IS NOT NULL AS exception_open,
                   claim.at AS claimed_at,
                   COUNT(l.id) AS stops_total,
                   COALESCE(STRING_AGG(DISTINCT v.name, ', '), '') AS vendor_names
              FROM omnideliv.orders o
              LEFT JOIN LATERAL (
                   SELECT MIN(t.server_timestamp) AS at
                     FROM omnideliv.order_telemetry_logs t
                    WHERE t.order_id = o.id AND t.tenant_id = o.tenant_id
                      AND t.event_type = 'courier.claimed'
              ) claim ON TRUE
              LEFT JOIN omnideliv.order_vendor_legs l ON l.order_id = o.id
              LEFT JOIN omnideliv.vendors          v ON v.id       = l.vendor_id
             WHERE o.tenant_id = $1
               AND o.fulfilment = 'delivery'
               AND o.status IN ('collecting', 'delivering')
               AND COALESCE(claim.at, o.placed_at) <= NOW() - make_interval(mins => $2)
             GROUP BY o.id, claim.at
             ORDER BY COALESCE(claim.at, o.placed_at) ASC
             LIMIT 200
            "#,
        )
        .bind(tenant_id)
        .bind(i32::try_from(min_minutes)?)
        .fetch_all(&self.pool).await?;

        Ok(rows.iter().map(|r| crate::domain::repositories::HeldOrder {
            id:                r.get("id"),
            placed_at:         r.get("placed_at"),
            status:            r.get("status"),
            payment_method:    r.get("payment_method"),
            payment_status:    r.get("payment_status"),
            grand_total_cents: r.get("grand_total_cents"),
            cod_amount_cents:  cash_due_of(r),
            delivery_lat:      r.get("delivery_lat"),
            delivery_lng:      r.get("delivery_lng"),
            stops_total:       r.get("stops_total"),
            vendor_names:      r.get("vendor_names"),
            exception_open:    r.get("exception_open"),
            claimed_at:        r.get("claimed_at"),
        }).collect())
    }

    async fn find_by_id(&self, tenant_id: Uuid, id: Uuid) -> anyhow::Result<Option<Order>> {
        let Some(r) = sqlx::query("SELECT * FROM omnideliv.orders WHERE tenant_id = $1 AND id = $2")
            .bind(tenant_id).bind(id)
            .fetch_optional(&self.pool).await?
        else {
            return Ok(None);
        };

        let leg_rows = sqlx::query(
            "SELECT * FROM omnideliv.order_vendor_legs WHERE order_id = $1 ORDER BY created_at, id",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;

        let mut legs = Vec::with_capacity(leg_rows.len());
        for lr in &leg_rows {
            let st: String = lr.get("status");
            legs.push(VendorLeg {
                id:                   lr.get("id"),
                order_id:             lr.get("order_id"),
                tenant_id:            lr.get("tenant_id"),
                vendor_id:            lr.get("vendor_id"),
                goods_subtotal_cents: lr.get("goods_subtotal_cents"),
                commission_bps:       lr.get("commission_bps"),
                commission_cents:     lr.get("commission_cents"),
                payout_cents:         lr.get("payout_cents"),
                status:               leg_status(&st)?,
                picked_up_at:         lr.get("picked_up_at"),
                accepted_at:          lr.get("accepted_at"),
                ready_at:             lr.get("ready_at"),
                ready_in_minutes:     lr.get("ready_in_minutes"),
                created_at:           lr.get("created_at"),
            });
        }

        Ok(Some(order_from_row(&r, legs)?))
    }
}

/// The cash due for a list row, by the same rule as `Order::cod_amount_cents`.
fn cash_due_of(r: &sqlx::postgres::PgRow) -> i64 {
    crate::domain::entities::order::cod_amount_cents(
        r.get("grand_total_cents"), r.get("prepaid_amount_cents"),
        r.get("refused_goods_cents"), r.get("every_leg_declined"),
    )
}

/// One `orders` row, with whatever legs the caller loaded. The single place the
/// column list is mapped, so a new column cannot be read by one query and
/// forgotten by another.
fn order_from_row(r: &sqlx::postgres::PgRow, legs: Vec<VendorLeg>) -> anyhow::Result<Order> {
    let status: String = r.get("status");
    let pm: String = r.get("payment_method");
    let ps: String = r.get("payment_status");
    Ok(Order {
        id:                 r.get("id"),
        tenant_id:          r.get("tenant_id"),
        customer_id:        r.get("customer_id"),
        basket_id:          r.get("basket_id"),
        plan_id:            r.get("plan_id"),
        status:             order_status(&status)?,
        fulfilment:         fulfilment_of(r)?,
        source:             source_of(r)?,
        delivery_lat:       r.get("delivery_lat"),
        delivery_lng:       r.get("delivery_lng"),
        courier_user_id:    r.get("courier_user_id"),
        customer_name:      r.get("customer_name"),
        delivery_note:      r.get("delivery_note"),
        customer_phone:     r.get("customer_phone"),
        goods_total_cents:  r.get("goods_total_cents"),
        delivery_fee_cents: r.get("delivery_fee_cents"),
        tip_cents:          r.get("tip_cents"),
        grand_total_cents:  r.get("grand_total_cents"),
        courier_trip_cents: r.get("courier_trip_cents"),
        courier_task_id:    r.get("courier_task_id"),
        legs,
        placed_at:          r.get("placed_at"),
        delivered_at:       r.get("delivered_at"),
        payment_method:        payment_method(&pm)?,
        payment_status:        payment_status(&ps)?,
        payment_intent_id:     r.get("payment_intent_id"),
        prepaid_amount_cents:  r.get("prepaid_amount_cents"),
        payment_authorized_at: r.get("payment_authorized_at"),
        pending_offer_card:    r.get("pending_offer_card"),
        payment_checkout_url:  r.get("payment_checkout_url"),
        exception_open_at:     r.get("exception_open_at"),
        exception_open_id:     r.get("exception_open_id"),
        refunded_cents:        r.get("refunded_cents"),
        failure_reason:        r.get("failure_reason"),
        escalated_at:          r.get("escalated_at"),
    })
}
