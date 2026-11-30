# OmniDeliv gap closure: design (2026-11-30)

**Status:** Accepted for implementation on `claude/keen-tesla-v5y1dr`.
**Scope:** the eight open items from the 2026-11-30 gap review. Each item below
gives what the audit found in the code, then the decision, then the contract.
Workstreams that run in parallel share only the contracts written here.

## 0. Audit: the list compared with the code

| # | Item as reported | What the code says on `b3bf731` | Disposition |
|---|---|---|---|
| 1 | Refund trap | Confirmed. Capture happens on `Assigned` (`omnideliv/.../courier_consumer.rs:185`). `ExceptionRaised` is logged and dropped (`:144-148`). OmniDeliv has no refund method, payments has no refund route, and `OrderStatus` has no failure state. | **Build** (§1) |
| 2 | 3 paid orders with no courier, logged every minute | Confirmed. The sweep's `Escalate` arm (`recovery_service.rs:180`) has no `escalated_at` guard, so it fires every 60 s forever. The arm only handles non-`Online` orders (the `Online` path voids at 30 min), so the three 389.00 orders are cash-on-delivery or pre-payment orders, and the log line's word "paid" is wrong. No ops endpoint can act on them. | **Build** (§2) plus runbook |
| 3 | Courier APK: GPS fix sent empty | Confirmed. `ManifestViewModel.reportIssue` calls `recordException(id, draft)` without a fix (`ManifestRoute.kt:222`). No device run is possible from here. | **Build** (§3). A device run is still owed. |
| 4 | NI credentials are placeholders; partial capture unverified | Confirmed. `docker-compose.yml:973-979` defaults to `sandbox-*`, and boot accepts them. Partial capture is sent as `amount.value`, which has not been checked against a live NI sandbox. | **Build** a boot guard (§4). The live check is owed by whoever holds NI credentials. |
| 5a | Re-offer on `Recovery::Retry` | **Already built** (`recovery_service.rs:110-170`, 12 km radius, telemetry), with tests at `:316`/`:354`. | Close |
| 5b | Vendor push, WhatsApp and SMS | Confirmed. `vendor.leg.received` has no consumer, `Vendor` has no `contact_phone`, and there is no FCM. | **Build** WhatsApp/SMS (§5b). FCM is deferred until FCM credentials exist. |
| 5c | Per-product gateway (deployment plan Tasks 1-2, "Plan 11") | Confirmed. `api-gateway/src/proxy/mod.rs` still routes with an `if starts_with` chain, and `infra/gateways/` does not exist. | **Build** (§5c) |
| 5d | Plan 10 Task 4 (events for engagement) | Partly built. 2 of the plan's 5 events publish (`placed`, `delivered`). `BasketProposed`, `VendorLegPickedUp` and `VendorPayoutAccrued` are missing. §1 adds `cancelled`, `failed` and `refunded`. | **Build** (§5d) |
| 5e | Plan 9 Task 5 (Postgres integration test) | Confirmed. `services/omnideliv/tests/mesh_run.rs` does not exist. | **Build** (§5e) |
| 6 | PR #128 not merged; #155 merged but not deployed | **#128 was merged 2026-08-17** and #155 on 2026-09-03. Both are on `master`. Deployment is a VPS step this environment cannot reach. | Runbook (§6) |
| 7 | `MeshToolBox` takes tenant and location from config | **Already fixed.** `MeshRunner::tools_for(tenant_id, lat, lng)` builds the box per run from the JWT tenant and the request's delivery point (`runner.rs:184-194`). What remains is dead config (`default_tenant_id/lat/lng`) and a stale "KNOWN LIMITATION" comment. | **Remove** the dead config (§7) |
| 8 | Vendor TLS needs a list of verified domains | Confirmed, and worse than reported. `custom_domain` is shape-checked only, ownership is never proven, and storefront lookup serves any claimed domain. | **Build** (§8) |

Found in passing, not in scope: a real Android signing keystore is still
committed as `apps/driver-app-android/{keystore-base64,google_services_json,maps_api_key}.txt`.
PR #128 flagged it, and it needs rotating plus a history purge.

---

## 1. The refund trap: courier exceptions Phases 2 and 3

### Decisions

- **R1. The capture point stays at courier claim.** ADR-0017's acceptance
  barrier and the vendor's production cost are why it is there. Moving capture
  to delivery is a product change for another day. The fix here is a reversal
  path, not a different capture point.
- **R2. Money moves only on an ops decision.** This preserves D2 from the
  Phase 1 plan. `ExceptionRaised` flags the order and changes nothing else.
- **R3. The courier side is resolved in field-ops; the customer side in
  OmniDeliv.** field-ops is product-agnostic (ADR-0015). It decides the
  assignment's fate and the courier's attempt fee. OmniDeliv decides the order's
  fate and the customer's money, and reacts to field-ops' resolution event.
- **R4. A failed delivery refunds the full captured amount by default.**
  Charging for goods that never arrived is the riskier error, with chargebacks
  and consumer-law exposure. The vendor credited at `Collected` keeps that
  credit, so the platform absorbs the loss. A reason-dependent partial policy
  (for example a customer no-show) is a business decision that becomes the
  config knob `failed_delivery_refund_policy`. Its only value today is `full`.
- **R5. The attempt fee is per product, like `trip_cents`.** OmniDeliv sends
  `attempt_fee_cents` on the offer, computed as
  `courier_trip_cents * failed_attempt_fee_bps / 10_000`.
  `failed_attempt_fee_bps` defaults to `5000` (50%). **This default is a business
  number that needs sign-off.**
- **R6. Deploy consumers before producers.** A `CourierEvent` variant that the
  consumer cannot deserialize fails every message on its partition. OmniDeliv's
  mirror enum gains a `#[serde(other)] Unknown` arm, and **OmniDeliv deploys
  before field-ops publishes `ExceptionResolved`.**

### Contract: field-ops (workstream A1)

- Migration `services/field-ops/migrations/0012_exception_resolution.sql`:
  - add `failed` to the `courier_assignments.status` CHECK;
  - add `courier_assignments.attempt_fee_cents BIGINT NOT NULL DEFAULT 0 CHECK (>= 0)`.
  - The `resolved_at/resolved_by/resolution` columns on `assignment_exceptions`
    already exist. Constrain `resolution` to `('retry','failed')`.
- `AssignmentStatus::Failed` is terminal, and it releases the courier's single
  live claim.
- The offer request gains an optional `attempt_fee_cents: i64` (default 0),
  stored on the assignment.
- New route `POST /v1/field-ops/admin/exceptions/:id/resolve`. It uses the same
  role gate as `GET /v1/field-ops/admin/exceptions`.
  - Body: `{ "resolution": "retry" | "failed", "note": string? }`, with the note
    at most 500 characters.
  - `retry`: the exception is closed and the assignment stays `Claimed`. No
    money moves.
  - `failed`: the assignment must be `Claimed` and becomes `Failed`. The courier
    is credited `attempt_fee_cents` as its own ledger entry kind
    (`attempt_fee`), idempotent on `(external_ref, kind)` exactly like the trip
    credit. A zero fee writes no entry. COD is not debited, because nothing was
    collected.
  - The exception row (`resolved_at = now()`, `resolved_by = caller`,
    `resolution`) is written in the same transaction as the assignment change.
  - Idempotency: the same resolution again returns `200` and changes nothing; a
    different resolution returns `409`. An unknown id returns `404`.
  - Publishes:
    ```rust
    CourierEvent::ExceptionResolved {
        tenant_id: Uuid, product: String, external_ref: Uuid, courier_id: Uuid,
        exception_id: Uuid, assignment_id: Uuid,
        resolution: String,      // "retry" | "failed"
        reason: String,          // the original ExceptionReason wire string
        attempt_fee_cents: i64,  // 0 for retry
    }
    ```
    keyed on `external_ref` like the other variants.

### Contract: payments (workstream A2)

- New mesh-internal route
  `POST /v1/internal/payments/intents/:id/refund { "amount_cents": i64?, "reason": string }`,
  mounted beside `capture` and `void`.
  - It reuses `PaymentIntentService::refund` and its `Refunding` claim, plus the
    `sweep_pending_refunds` retry.
  - `amount_cents` defaults to captured minus already-refunded, and is clamped to
    that.
  - `200` when the refund is accepted or already done; `409` when the intent is
    not `Captured`/`Refunding`/`Refunded`.
- On success it publishes `logisticos.payments.intent.refunded`
  (`topics::PAYMENT_INTENT_REFUNDED`) with
  `{ intent_id, tenant_id, refunded_cents, total_refunded_cents, gateway_ref }`.
  The `sweep_pending_refunds` success path publishes it too.

### Contract: OmniDeliv (workstream A2)

- Migration `services/omnideliv/migrations/0030_order_failure_and_refund.sql`:
  - add `failed` to the order status CHECK;
  - add `refund_pending` and `refunded` to the payment status CHECK;
  - add the columns `exception_open_at TIMESTAMPTZ`, `refunded_cents BIGINT` and
    `failure_reason TEXT`.
- `OrderStatus::Failed` is terminal. `PaymentStatus::RefundPending` and
  `PaymentStatus::Refunded` are new; `Captured → RefundPending → Refunded`.
- `OrderPayments::refund(intent_id, amount_cents: Option<i64>, reason)` calls
  the payments route.
- Consumer arms:
  - `ExceptionRaised` sets `exception_open_at`, adds a timeline entry, and does
    nothing else.
  - `ExceptionResolved{retry}` clears `exception_open_at` and adds a timeline
    entry.
  - `ExceptionResolved{failed}` sets the order to `Failed` with
    `failure_reason = reason`. If the payment is `Captured`, it requests a
    refund. If it is `Authorized`, it voids. COD needs nothing. It then
    publishes `omnideliv.order.failed`.
  - Refund-request failure is retried by the recovery sweep for orders with
    `status = failed AND payment_status = captured`.
- `payment_consumer` handles `PAYMENT_INTENT_REFUNDED`: `RefundPending →
  Refunded`, record `refunded_cents`, then publish `omnideliv.order.refunded`.
- An ops cancel endpoint, `POST /v1/omnideliv/admin/orders/:id/cancel { "reason": string }`,
  lives in a **new file `src/api/http/order_resolution.rs`**.
  - `Pending` cancels.
  - `Authorized` voids, then cancels.
  - `Captured` cancels and refunds through the same path.
  - `Delivered` or `Failed` returns `409`.
  - It publishes `omnideliv.order.cancelled`. The no-courier void in the sweep
    publishes it too.
- Engagement adds `event_consumer.rs` match arms for `omnideliv.order.cancelled`,
  `.failed` and `.refunded`, to notify the customer.

## 2. Stuck orders (workstream B)

- Migration `services/omnideliv/migrations/0031_order_escalated_at.sql`: add
  `orders.escalated_at TIMESTAMPTZ`, with a partial index on unescalated
  awaiting orders.
- The sweep's `Escalate` arm logs, appends `ORDER_ESCALATED` and stamps
  `escalated_at` **once**, guarded by `escalated_at IS NULL`, mirroring
  `leg_recovery.rs`. The log line names `payment_method` and drops "paid".
- `GET /v1/omnideliv/admin/orders/escalated` lists the queue, oldest first:
  id, placed_at, minutes waiting, payment method and status, grand total, legs
  and delivery point.
- `POST /v1/omnideliv/admin/orders/:id/reoffer { "radius_km": f64? }` (default
  12, clamped to 1-30) re-offers through `CourierDispatch::offer`, appends
  `COURIER_REOFFERED`, and clears `escalated_at` so the ladder can escalate
  again if nobody takes it.
- Both routes live in a **new file `src/api/http/admin_orders.rs`**. They use the
  existing OmniDeliv admin role gate (`vendors.rs` admin routes).
- The three live orders: §6 runbook.

## 3. Courier "Report an issue" GPS fix (workstream G)

`ManifestViewModel` gets a location source. On the "Send report" tap it takes
`getCurrentLocation(PRIORITY_HIGH_ACCURACY)` with a 5 s timeout, falls back to
`lastLocation`, and falls back again to no fix. The fix is never blocked on, and
a missing fix is still sent; the server accepts that. `device_timestamp` is still
taken at the tap, as now. A missing permission sends no fix and never crashes.

## 4. NI credentials (workstream G)

- Payments refuses to boot in a production environment if any NI value is
  empty or starts with `sandbox-`. Every other environment logs a loud
  warning.
- `docs/runbooks/ni-partial-capture-verification.md` holds the sandbox
  procedure for confirming partial capture, refund and void behaviour, with
  the findings from NI's public docs.

## 5b. Vendor WhatsApp/SMS (wave 2)

`vendors.contact_phone` (E.164, verified flag) and an engagement consumer of
`omnideliv.vendor.leg.received` using the existing SMS and WhatsApp adapters,
gated on a verified phone (ADR-0017 tier 2). FCM (tier 1) waits for an FCM
project.

As built (migration `0033`, its own PR):

- The phone reaches engagement on the event: `vendor_name`, `contact_phone` and
  `contact_phone_verified` on `leg.received`, read when the leg is published. An
  unverified number is left off the event, and engagement checks the flag again.
- The verified flag is `contact_phone_verified_at`. An operator sets it after
  ringing the store, and the method and the operator are recorded. Identity's OTP
  path is not used: while `AUTH__ALLOW_DEV_OTP` is on it proves nothing.
- Each leg is texted once per channel, because the leg sweep republishes
  `leg.received` every minute.
- Not built: accept/reject quick replies, the `onboarding → active` phone
  precondition, and the console banner for stores without a phone (ADR-0017 §4).

## 5c. Per-product gateway (workstream P)

Deployment plan Tasks 1-2: config-driven prefix→upstream routing loaded from
`infra/gateways/*.routes.toml`. **With no routes file configured, the behaviour
is byte-for-byte today's routing**, and a test asserts the old table.

## 5d / 5e (wave 2)

Publish `BasketProposed`, `VendorLegPickedUp` and `VendorPayoutAccrued` on the
topics added to `libs/events/src/topics.rs`. Add `tests/mesh_run.rs`, which
skips when `DATABASE_URL` is unset.

## 6. Deploy and data runbook

See `docs/runbooks/omnideliv-gap-closure-deploy.md`.

## 7. Mesh tenancy (workstream B)

Delete `default_tenant_id`, `default_lat` and `default_lng` from
`services/omnideliv/src/config.rs` and its env examples, plus the stale comment.
Add a runner test proving that two runs with different tenants and points reach
the catalog with their own values.

## 8. Vendor TLS: verified domains only (workstream T)

- Migration `services/omnideliv/migrations/0032_vendor_domain_verification.sql`:
  `vendors.custom_domain_verified_at TIMESTAMPTZ` and
  `vendors.custom_domain_token TEXT`.
- Setting or changing `custom_domain` resets `verified_at` and mints a new
  token.
- `POST /v1/omnideliv/vendors/me/domain/verify` looks up the TXT record
  `_omnideliv-challenge.<domain>`, which must contain the token. The lookup is
  behind a trait so tests need no DNS.
- Storefront lookup by domain matches only **verified** domains. Lookup by slug
  is unchanged.
- `GET /v1/omnideliv/internal/tls/domains` returns the list of verified,
  `public_enabled` domains. `GET /v1/omnideliv/internal/tls/ask?domain=` answers
  `200` or `404`, the Caddy `on_demand_tls ask` contract. Both are service-token
  only.
- `scripts/edge/render-vendor-routers.sh` renders one Traefik router per
  verified domain (`Host()` rule, `letsencrypt`) into a dynamic-config file. It
  never renders a `HostRegexp` catch-all.

## Migration numbers (reserved)

field-ops `0012`; payments: none (the refund columns exist); omnideliv `0030` (A2),
`0031` (B), `0032` (T), `0033` (5b).
