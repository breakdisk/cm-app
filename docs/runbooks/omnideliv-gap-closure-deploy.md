# OmniDeliv gap closure: deploy and data runbook

Spec: `docs/superpowers/specs/2026-11-30-omnideliv-gap-closure-design.md`.

## Deploy order (read first)

The order matters. A `CourierEvent` variant that a consumer cannot deserialize
fails **every** message on its partition. OmniDeliv must therefore be running
with the `ExceptionResolved` / `Unknown` arms before field-ops can publish
`ExceptionResolved`.

PRs #128 (driver app and field-ops security fixes) and #155 (venue lifecycle
controls) are already on `master`. Deploying this branch's images deploys them
too. Nothing separate is owed for them beyond this rollout.

### 0. Before anything

1. **NI credentials (production only).** payments now **refuses to boot** in
   `APP__ENV=production` if any NI value is empty, starts with `sandbox-`, or
   if the base URL is NI's sandbox. Set the real `NETWORK_INTERNATIONAL__*`
   values first, or the payments container will crash-loop. Outside production
   it only logs a warning naming the placeholder keys.

   `docker-compose.yml` **hardcodes**
   `NETWORK_INTERNATIONAL__BASE_URL: https://api-gateway.sandbox.ngenius-payments.com`
   and sets `APP__ENV: development`. The VPS today therefore runs payments against
   NI's sandbox, in development mode. When it moves to `production`, the
   base URL has to be overridden at the same time. Otherwise the guard refuses
   the boot, which is the point of the guard.
2. **Kafka topics.** Run `scripts/create-kafka-topics.sh` against the broker. The
   new topics are:
   - `logisticos.payments.intent.refunded`
   - `omnideliv.order.{cancelled,failed,refunded}`
   - `omnideliv.basket.proposed`
   - `omnideliv.vendor.leg.picked_up`
   - `omnideliv.vendor.payout.accrued`

   A consumer that subscribes before its topic exists stays deaf until it is
   restarted.
3. **Vendor custom domains become unverified.** Migration omnideliv `0032`
   marks every already-claimed `custom_domain` unverified and gives it a fresh
   token. Storefront lookup by domain then stops matching until the vendor
   publishes the TXT record and verifies (see "Vendor domains" below). Lookup by
   slug is unaffected. Warn any vendor serving on its own domain **before** the
   deploy:
   ```sql
   SELECT id, name, custom_domain FROM omnideliv.vendors WHERE custom_domain IS NOT NULL;
   ```
4. **New knobs**, all optional with safe defaults:
   - `FAILED_ATTEMPT_FEE_BPS` defaults to `5000`, meaning a failed attempt pays
     the courier 50% of the trip. **This needs business sign-off.**
   - `FAILED_DELIVERY_REFUND_POLICY` defaults to `full`, which is the only value
     accepted.
   - `GATEWAY__ROUTES_FILE` is unset by default, which keeps today's routing
     exactly.

   **`docker-compose.yml` passes none of these through.** Setting one in the
   VPS `.env` alone has no effect: the default stays live. To change one, add it
   to that service's `environment:` block first, for example
   `FAILED_ATTEMPT_FEE_BPS: ${FAILED_ATTEMPT_FEE_BPS:-5000}` under `omnideliv`.

### 1. Roll out, in this order

On the VPS, in `/etc/dokploy/compose/oscargomarketnet-logisticosbackend-pqfh0u/code/`,
once GHCR has the images built from the merge:

```bash
docker compose pull payments omnideliv engagement field-ops api-gateway
```
```bash
docker compose up -d payments
```
```bash
docker compose up -d --no-deps omnideliv
```
```bash
docker compose up -d engagement
```
```bash
docker compose up -d field-ops
```
```bash
docker compose up -d api-gateway
```

**Keep `--no-deps` on omnideliv.** omnideliv declares `depends_on: field-ops`,
and the first command has already pulled the new field-ops image. A plain
`up -d omnideliv` therefore recreates field-ops **first**, which is the order
this section exists to prevent. The other four services depend only on
Postgres, Redis and Kafka.

| Step | Service | Migrations | Why here |
|---|---|---|---|
| 1 | payments | none | Serves the refund route OmniDeliv calls. Publishes `intent.refunded`. |
| 2 | omnideliv | `0030`-`0032` | Has to understand `ExceptionResolved` before field-ops sends it. |
| 3 | engagement | none | Consumes `omnideliv.order.{cancelled,failed,refunded}`. Before this step those events simply wait in Kafka. Nothing consumes `basket.proposed`, `vendor.leg.picked_up` or `vendor.payout.accrued` yet. |
| 4 | field-ops | `0012` | Starts publishing `ExceptionResolved`. |
| 5 | api-gateway | none | No behaviour change without `GATEWAY__ROUTES_FILE`. |

Check after each step: `/health` and `/ready` are green, and the container log
shows no `migrate` error. The exception is api-gateway: its `/ready` sits behind
auth and answers `401` (it did before this rollout too), so check only `/health`
there.

### 2. Afterwards

- Resolve the three stuck orders (next section).
- Courier APK: install the CI-built `omnideliv-driver-android` debug APK on a
  device. Check that "Report an issue" sends `lat`/`lng`:
  ```sql
  SELECT capture_lat, capture_lng, device_timestamp FROM field_ops.assignment_exceptions
   ORDER BY server_timestamp DESC LIMIT 1;
  ```
  Check it once with location permission and once without. Without permission
  it must still send, with no fix.
- NI partial capture, refund and void: run "NI sandbox verification" at the end
  of this file before relying on partial capture or refunds in production.

### Vendor order texts (spec 5b, omnideliv migration `0033`)

Ships after the rollout above. omnideliv and engagement may be deployed in either
order. An old engagement ignores the new event fields, and an old omnideliv
publishes messages the new engagement drops because they carry no phone. The
topic `omnideliv.vendor.leg.received` is in `scripts/create-kafka-topics.sh`; check it with
`scripts/check-kafka-partitions.sh` before restarting engagement.

Nothing is texted until a store has a **verified** phone, and every store starts
with none:

1. The store sets its number, in international format:
   `PATCH /v1/omnideliv/vendors/me {"contact_phone": "+639171234567"}`.
2. An operator rings that number, confirms it reaches the store, then calls
   `POST /v1/omnideliv/admin/vendors/:id/contact-phone/verify {"phone": "+639171234567"}`
   (needs `vendors:manage`). `GET /v1/omnideliv/admin/vendors` shows each store's
   number and whether it is verified.

Changing the number clears the verification, so repeat step 2.

Each leg is texted once per channel. The unanswered-leg sweep's re-alerts ring the
console only, except that they retry a channel that failed. To check:

```sql
SELECT channel, status, error_message, queued_at FROM engagement.notifications
 WHERE template_id = 'vendor_order_received' ORDER BY queued_at DESC LIMIT 10;
```

Two things make a `sent` row weaker evidence than it looks:

- With `META_WHATSAPP_*` or `TWILIO_*` unset, that channel is the log adapter. It
  records `sent` and reaches nobody. The provider id then starts with `log-`.
- Meta delivers free text only inside 24 hours of the store's last WhatsApp
  message. Outside that window it needs an approved template, which the adapter
  does not send yet. Until then SMS is the channel that arrives.

### Known gaps left by this rollout

- **Ops cannot cancel an order a courier already holds** (`collecting` or
  `delivering`). It returns 409 on purpose. Use the field-ops exception flow, or
  wait for a field-ops assignment-cancel endpoint, which does not exist yet.
- An `Online` order cancelled while its payment is still `pending` can receive
  a late authorization that nothing voids. This predates this branch.
- Vendor alerts (spec 5b: `vendors.contact_phone`, WhatsApp/SMS) are **not in
  this rollout**. They ship separately, with omnideliv migration `0033`, see
  "Vendor order texts" above. Push (FCM) waits for an FCM project.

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

`POST /v1/omnideliv/admin/orders/:id/cancel` (spec section 1,
`order_resolution.rs`) ships in this rollout. Behaviour per the spec: a `Pending` COD order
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


## Vendor domains

Vendors may serve their storefront on their own domain (`menu.kanto.ph`).
Ownership is proved by DNS, and TLS is issued **only** for the list of verified
domains. There is no catch-all router and no `HostRegexp`.

### How a vendor proves a domain

1. Vendor sets `custom_domain` (PATCH `/v1/omnideliv/vendors/me/storefront`).
   This mints a fresh `custom_domain_token` and clears any earlier verification.
2. `GET .../vendors/me/storefront` returns `domain_challenge_name`
   (`_omnideliv-challenge.<domain>`) and `domain_challenge_token`. The vendor
   creates a **TXT** record with that name and the token as its value, and
   CNAMEs the domain at the platform.
3. Vendor calls `POST /v1/omnideliv/vendors/me/domain/verify`.
   `200` verified, `409` no domain set, `422` record missing or mismatched,
   `503` DNS lookup itself failed (retry).

Until verified the domain is not served by the storefront lookup, is absent from
the TLS list, and `public_url` falls back to the `/s/<slug>` link.

Migration `0032` makes every **already-claimed** domain unverified (they never
proved anything) and gives each a token. Expect vendors with live custom domains
to need to add the TXT record and verify; announce this before deploying.

### Edge service token

The two internal endpoints require a JWT carrying the single permission
`omnideliv:tls_domains:read`, signed with the platform JWT secret (same scheme
as the `catalog:ingest` adapter token). They are unreachable through the API
gateway (`/internal/` is refused); the edge script calls the omnideliv container
directly on the Docker network. Mint a token with no roles, that one permission,
and an expiry that suits a rotation schedule (the service validates `exp`), and
store it in `/etc/omnideliv-edge.env` (mode 0600) as `EDGE_SERVICE_TOKEN`.

| Endpoint | Result |
|---|---|
| `GET /v1/omnideliv/internal/tls/domains` | `{"domains":["menu.kanto.ph"]}` (verified and `public_enabled` only) |
| `GET /v1/omnideliv/internal/tls/ask?domain=` | `200` if that domain is verified and published, else `404` |

### Rendering Traefik routers

`scripts/edge/render-vendor-routers.sh` fetches the list and writes one router
per domain (`Host(...)`, `websecure`, `certResolver: letsencrypt`) to a Traefik
file-provider directory. It writes atomically, only when the content changed,
and on any fetch or format failure it exits non-zero and **keeps the previous
file**. Invalid hostnames are skipped with a warning. Traefik hot-reloads the
file; no restart.

`infra/traefik/dynamic/oscargomarketnet-logisticosbackend-pqfh0u.yml` (the
os-api router) is untouched. The vendor file is a separate, generated file.

Verify the script itself any time (no network, no token):

```bash
scripts/edge/render-vendor-routers.sh --self-test
```

Install on the VPS (needs `jq` and `curl`):

```bash
install -m 0755 scripts/edge/render-vendor-routers.sh /usr/local/bin/
cat > /etc/omnideliv-edge.env <<'EOF'
DOMAINS_URL=http://logisticos-omnideliv:<omnideliv-port>/v1/omnideliv/internal/tls/domains
EDGE_SERVICE_TOKEN=<token>
# Optional:
# OUT_FILE=/etc/dokploy/traefik/dynamic/omnideliv-vendor-domains.yml
# LANDING_SERVICE_URL=http://logisticos-landing:3004
EOF
chmod 0600 /etc/omnideliv-edge.env

# every 5 minutes
echo '*/5 * * * * root set -a; . /etc/omnideliv-edge.env; set +a; /usr/local/bin/render-vendor-routers.sh 2>&1 | logger -t omnideliv-edge' \
  > /etc/cron.d/omnideliv-vendor-domains
```

Set `<omnideliv-port>` to the port the omnideliv service listens on in the
compose file. The host running cron must be able to resolve the container name
(attach to the stack network, or use the published address).

### Assumptions to confirm on the VPS

- The landing app (`apps/landing`, port 3004; its middleware maps a vendor
  `Host` to the storefront) is reachable from Traefik as
  `http://logisticos-landing:3004`. It is not in `docker-compose.yml`, so
  override `LANDING_SERVICE_URL` if it is deployed elsewhere.
- Let's Encrypt HTTP-01 needs port 80 reachable for the vendor domain; the
  vendor's CNAME to the platform provides that.
- The verify endpoint has no per-vendor rate limit in the service (each call is
  one DNS query behind a vendor login). Add a limit at the API gateway if abused.

## NI sandbox verification

N-Genius's public docs could not be reached from the build environment. The
behaviour below is therefore **assumed by the code and not yet confirmed**. Run
this once against the NI sandbox with real sandbox credentials. Use a test card
from NI's sandbox documentation.

1. **Partial capture.** Place an `Online` OmniDeliv order and let a courier
   claim it. That is the capture point, and it captures `prepaid_amount_cents`.
   For a foodcourt order where one stall rejected, the accepted subtotal is
   captured (migration `0020`). Then check:
   - the NI portal shows the order `CAPTURED`/`PARTIALLY_CAPTURED` with that
     amount;
   - whether the uncaptured remainder of the hold is **released** or **stays
     held**. If it stays held, a void of the remainder is needed and is not
     implemented;
   - `payments.payment_intents.captured_amount_cents` equals the captured amount.
2. **Refund.** Resolve that order's courier exception as `failed`:
   ```bash
   curl -X POST "$GW/v1/field-ops/admin/exceptions/$EXC_ID/resolve" -H "Authorization: Bearer $ADMIN_TOKEN" -H 'content-type: application/json' -d '{"resolution":"failed","note":"sandbox refund check"}'
   ```
   Confirm all of the following:
   - NI shows a refund of the captured amount;
   - `payment_intents.status = 'refunded'` and `refunded_cents` is set;
   - the order reaches `payment_status = 'refunded'`;
   - `omnideliv.order.refunded` is on the topic.

   If NI's refund endpoint path differs from
   `POST {base}/transactions/{ref}/refund` in `network_international.rs`, this is
   where it shows up.
3. **Void.** Place an `Online` order and let no courier claim it for
   `online_no_courier_timeout_mins` (30). Confirm NI shows the authorization
   reversed and the order is `cancelled`/`voided`. The void endpoint is marked
   unverified in the adapter, and NI documents voids as same-day only.

Record what NI actually did against each step in this file, and correct the
adapter where it differs.
