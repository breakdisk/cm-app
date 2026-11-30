# OmniDeliv gap closure: deploy and data runbook

Spec: `docs/superpowers/specs/2026-11-30-omnideliv-gap-closure-design.md`.

## Stuck orders

Three live orders have no courier and have been escalating every minute since
they aged past the retry window. This section identifies them and resolves
them. It needs the omnideliv build that includes migration `0031`
(`orders.escalated_at`) and the `/admin/orders` routes. After that deploy the
sweep raises each stuck order **once** and stops.

### 1. Identify them

Run against the omnideliv database. The ids start `30059b79`, `75217c87` and
`76d9a08a`, and the grand totals should sum to 38900 cents.

```sql
SELECT id,
       status,
       payment_method,
       payment_status,
       grand_total_cents,
       placed_at,
       NOW() - placed_at AS waiting,
       delivery_lat,
       delivery_lng,
       escalated_at
  FROM omnideliv.orders
 WHERE id::text LIKE '30059b79%'
    OR id::text LIKE '75217c87%'
    OR id::text LIKE '76d9a08a%'
 ORDER BY placed_at;

-- Cross-check: expect 38900.
SELECT SUM(grand_total_cents) AS total_cents
  FROM omnideliv.orders
 WHERE id::text LIKE '30059b79%'
    OR id::text LIKE '75217c87%'
    OR id::text LIKE '76d9a08a%';
```

**Confirm `payment_method` before acting.** An `online` order that has been
authorized is voided and cancelled automatically by `handle_online` after 30
minutes, so an order that keeps escalating is not one of those. These three
should be `payment_method = 'cod'` with `payment_status = 'pending'`: nothing
was taken from the customer, whatever the old log line said. If any of them
shows `online` with `payment_status` of `authorized` or `captured`, stop and
handle it as a money case (void or refund through payments) before using
either action below.

`status` should be `awaiting_courier` (or `placed`). If it is anything else the
order has moved on and needs no action.

### 2. Decide

| What you know | Action |
|---|---|
| The delivery point is set and the customer still wants the order | **Re-offer** (3a). Widen the radius if couriers are scarce. |
| The delivery point is NULL (pre-0013 order) | Re-offer is refused with `409`. **Cancel** (3b), or contact the customer. |
| No courier is reachable even at 30 km, or the customer no longer wants it | **Cancel** (3b). |
| The customer cannot be reached and the order is hours old | **Cancel** (3b). |

Re-offering is safe to repeat: field-ops keys the courier's credit on the
order, so a courier cannot be paid twice however often it is offered.

### 3a. Re-offer

`radius_km` is optional. It defaults to 12 and is clamped to 1-30.

```bash
# The queue, oldest first.
curl -sS https://os-api.cargomarket.net/v1/omnideliv/admin/orders/escalated \
  -H "Authorization: Bearer $ADMIN_TOKEN"

# Re-offer at the default 12 km.
curl -sS -X POST \
  https://os-api.cargomarket.net/v1/omnideliv/admin/orders/<ORDER_ID>/reoffer \
  -H "Authorization: Bearer $ADMIN_TOKEN"

# Re-offer wider.
curl -sS -X POST \
  https://os-api.cargomarket.net/v1/omnideliv/admin/orders/<ORDER_ID>/reoffer \
  -H "Authorization: Bearer $ADMIN_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"radius_km": 25}'
```

Responses:

| Status | Meaning |
|---|---|
| `200` `{offered_to, radius_km}` | Offered. `offered_to: 0` means nobody was in range, so widen the radius or cancel. Either way the order **stays** in the queue until a courier claims it or it is cancelled. |
| `404` | Unknown id, or the order belongs to another tenant. |
| `409` | The order is not awaiting a courier (already claimed, delivered or cancelled), is an unpaid online order, or has no delivery point. |
| `502` | field-ops (dispatch) was unreachable. Retry. |

The token must carry the vendors-manage permission, the same gate as
`/v1/omnideliv/admin/vendors`.

A re-offer does not clear `escalated_at` and does not re-alert: the order stays
in the queue until a courier claims it or it is cancelled. The queue's
`last_reoffered_at` shows when the latest re-offer happened; if it is old and
the order is still there, re-offer wider or cancel.

### 3b. Cancel

`POST /v1/omnideliv/admin/orders/:id/cancel` is built by the refund workstream
(spec section 1, `order_resolution.rs`) and ships separately; check it is
deployed before relying on it. Behaviour per the spec: a `Pending` COD order
cancels with no money movement, `Authorized` voids then cancels, `Captured`
cancels and refunds, and `Delivered` or `Failed` returns `409`.

```bash
curl -sS -X POST \
  https://os-api.cargomarket.net/v1/omnideliv/admin/orders/<ORDER_ID>/cancel \
  -H "Authorization: Bearer $ADMIN_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"reason": "no courier available; customer notified"}'
```

### 4. Verify

```sql
-- Escalated once, not every minute: expect exactly one order.escalated row
-- per order since the 0031 deploy (rows from before it are the old spam).
SELECT order_id, event_type, COUNT(*)
  FROM omnideliv.order_telemetry_logs
 WHERE event_type IN ('order.escalated', 'courier.reoffered')
   AND order_id::text LIKE ANY (ARRAY['30059b79%', '75217c87%', '76d9a08a%'])
 GROUP BY order_id, event_type;
```

