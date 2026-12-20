# Marketplace truck booking: dispatch and completion (T1/T2) — design

**Date:** 2026-12-21 · **Status:** Draft for owner approval · **Products:** On-Demand Trucking (vehicle marketplace in `services/carrier`)
**Roadmap items:** T1 (a booking can never finish), T2 (accepting a booking dispatches nobody), T7 (admin "resolve dispute" calls a missing route) from `docs/superpowers/plans/2026-12-05-pending-gaps-roadmap.md` §L-B.

---

## 1. Intent

On-Demand Trucking cannot launch because a booking is a dead end: once a carrier accepts, no driver is told, and once cargo is picked up nothing can mark it delivered or let the merchant complain. This change makes a booking finishable end to end:

> merchant books → carrier accepts **and picks one of its own drivers** → the driver gets pickup and delivery tasks in the driver app → proof of pickup moves the booking to `in_transit` → proof of delivery moves it to `delivered` → the merchant can dispute within a window → admin resolves.

Carriers whose crew is not on the driver app ("outside driver") use portal buttons for pickup and delivery instead.

## 2. Goals, non-goals, anti-goals

**Goals**
- G1. A booking reaches `delivered` (driver app or portal) or `disputed`, and a dispute can be resolved by admin.
- G2. Accepting with a driver creates a real dispatch assignment with pickup + delivery tasks in that driver's app.
- G3. A booked shipment is never dispatched twice (platform auto-dispatch and the truck).
- G4. The merchant and the carrier are told of every step that concerns them (email).
- G5. The admin portal "Resolve dispute" button works.

**Non-goals (explicitly out of scope; tracked elsewhere)**
- Money after accept: commission, carrier payout, invoicing pay-by-invoice bookings, refunds on a dispute (T3). A dispute resolved as `cancelled` only records `refund_due`.
- Vehicle calendar / double-booking / dead-man's switch (T4), advance booking (T5), distance verification (T6), Move-app booking (T8).
- Reassigning a different driver once dispatch has succeeded; assigning a driver later to an "outside driver" booking. (Before dispatch succeeds, the carrier may change the driver: §5.3.)
- Truck legs to addresses other than the shipment's own origin and destination (hub-to-hub legs). `pickup_label`/`dropoff_label` stay display text; the merchant portal pre-fills them from the shipment.
- Reacting to a shipment cancelled in order-intake while a booking is open (dispatch/driver-ops already cancel the tasks; the booking is left for admin). Follow-up.
- Failed delivery attempts (`DELIVERY_FAILED`) on a booking: the booking stays `in_transit`; the merchant can dispute. Follow-up.
- Extracting `services/marketplace` (ADR-0014 Phase 1). This design keeps the code in `carrier` and keeps topic names, so the extraction can move it later unchanged.

**Anti-goals (a failure even if it "works")**
- A booking with an app driver marked delivered without proof of delivery.
- A shipment carried by both a platform driver and the truck.
- A carrier assigning a driver that is not its own, or from another tenant.
- A suspended / non-compliant driver getting a truck job that the normal dispatch gate would refuse.
- Lost state: a captured payment on an accepted booking whose driver never gets the tasks, with no retry.

## 3. Constraints (from the codebase, verified on master `d423db00`)

- Booking statuses `delivered` and `disputed` exist in `BookingStatus` but are never set; `status` is a free TEXT column (no CHECK) in `carrier.marketplace_bookings`.
- A booking holds `shipment_id` + `awb` of an existing order-intake shipment, chosen by the merchant. `create_booking` validates neither existence nor status; the merchant list of bookable shipments includes ones already assigned.
- Dispatch inserts a `dispatch_queue` row on `SHIPMENT_CREATED` and may auto-dispatch it immediately. Queue status CHECK is `pending|dispatched|cancelled`; there is no hold. Cancellation is unusable as a hold (it blocks and cancels the shipment's tasks everywhere).
- driver-ops creates tasks from `TaskAssigned` (topic `TASK_ASSIGNED`) with no driver accept step; `task_id` insert is idempotent. Completion publishes `TaskCompleted` (has `task_id`, `shipment_id`, `pod_id`/`pop_id`; no `task_type`) on `PICKUP_COMPLETED` / `DELIVERY_COMPLETED`.
- POP and POD need no dispatch assignment, only a same-tenant order-intake shipment and task coordinates. POD may require a delivery PIN (waived on photo evidence when no live PIN reached the recipient).
- order-intake `status_consumer` flips the shipment to `picked_up` / `delivered` on those topics using only `shipment_id`, so tracking works unchanged.
- driver-ops drivers carry `carrier_id` (migration 0007). Partners already list their own riders via `GET /v1/drivers` (partner-scoped by the `pid` claim).
- dispatch's database is `svc_driver_ops` (shared with driver-ops by design; see memory note `migrations_never_verified`), so dispatch can read `driver_ops.drivers` directly.
- Internal calls must send `logisticos_auth::internal::HEADER` per request; server routes wrap with `logisticos_auth::internal::protect` (PR #199).
- New Kafka consumers should use `libs/events` `KafkaConsumer::with_retry` (ADR-0020 retry + `.dlq`). Every new topic and its `.dlq` must be added to `scripts/create-kafka-topics.sh` and created on the broker before deploy.
- Engagement's Kafka path uses inline `match` arms and inline templates in `event_consumer.rs`; DB template rows have no effect there.
- Production channels: FCM is unset and Twilio sends from a test number (roadmap L5/L6); email is the only channel reliably reaching people.
- 0 marketplace bookings exist in production, so no data backfill is needed.

## 4. Approaches considered

| | Approach | Trade-off | Verdict |
|---|---|---|---|
| **A** | **Dispatch makes the assignment.** Carrier calls dispatch synchronously over internal routes: place a hold at booking, validate the driver before accept, assign after accept. Dispatch reuses its assignment path to emit `TaskAssigned` legs. | Two services change; needs an idempotent assign call and a retry sweeper. Gains: jobs visible in the dispatch console, compliance gate applies, shipment-cancel teardown works, hold lives where the queue lives, matches ADR-0014 ("marketplace does not execute dispatch"). | **Chosen by the owner, 2026-12-21.** |
| B | Carrier emits `TaskAssigned` itself after fetching the shipment from order-intake. | Fewer moving parts, but no dispatch assignment (invisible to ops, no compliance gate), dispatch must change anyway for the hold, contradicts ADR-0014. | Rejected. |
| C | Portal-only completion, no driver app. | Cheapest, but no proof of pickup/delivery from the driver. | Rejected by the owner ("driver app + fallback"). |

## 5. Design

### 5.1 Booking lifecycle (carrier)

```
                 reject / cancel / expire / payment failed
   Pending ─────────────────────────────────────────────► Rejected | Cancelled
      │ accept (driver | outside)
      ▼
   Accepted ──pickup (POP event | portal)──► InTransit ──delivery (POD event | portal)──► Delivered
      │                                         │                                          │
      └──── delivery event (pickup event lost) ─┼──────────────────────────────────────────┘
                                                │ merchant dispute                         │ merchant dispute ≤ 48 h
                                                ▼                                          ▼
                                             Disputed ──admin resolve──► Delivered | Cancelled (refund_due)
```

New entity methods on `MarketplaceBooking`, each a guarded transition persisted with the existing compare-and-set `transition_booking` (switch `record_pickup` to it as well — today it uses plain `save_booking`):
- `accept(driver: Option<DriverId>)` — stores `driver_id`.
- `record_pickup(source)` — `Accepted → InTransit`. Source `driver_app` (from POP event, stores `pop_id`) or `portal` (existing fields).
- `mark_delivered(source)` — `InTransit → Delivered`; also `Accepted → Delivered` for the driver-app source only (Kafka topics are not ordered against each other; sets `picked_up_at` if null). Stores `delivered_at`, `pod_id` or portal `delivered_by`/notes.
- `dispute(by, reason)` — from `InTransit`, or from `Delivered` while `now ≤ delivered_at + window` (config `MARKETPLACE__DISPUTE_WINDOW_HOURS`, default 48), and only if never disputed before.
- `resolve_dispute(by, outcome, notes)` — `Disputed → Delivered` (sets `delivered_at = now` if null) or `Disputed → Cancelled`. Records outcome; a resolved booking cannot be disputed again.

Rule: **when `driver_id` is set, the portal pickup and deliver routes are refused (409)** — those bookings complete only through the driver app's POP/POD.

### 5.2 Dispatch hold, validate, assign (dispatch, new internal routes)

All under `/v1/internal/marketplace/*`, wrapped with `internal::protect`, body carries `tenant_id` (taken by carrier from the caller's JWT, never from the client).

1. **Place hold** — `POST /v1/internal/marketplace/holds` `{tenant_id, shipment_id, booking_id}`. Called by carrier inside `create_booking`, before the booking is persisted as visible.
   - Queue row `pending` → set `status='held'`, `marketplace_booking_id=booking_id`, cancel any open gig offers for the shipment. 200.
   - Already held by the same booking → 200 (idempotent).
   - Held by another booking → 409 `ALREADY_BOOKED`. `dispatched` → 409 `ALREADY_DISPATCHED`. `cancelled` → 409 `SHIPMENT_CANCELLED`. No row → 409 `NOT_IN_DISPATCH` (retry later).
   - Carrier maps 409s to a 409 for the merchant; dispatch unreachable → 503 and no booking is created (fail closed).
2. **Release hold** — `POST /v1/internal/marketplace/holds/release` `{tenant_id, shipment_id, booking_id}`. Called when a booking becomes `Rejected` or `Cancelled` before dispatch. Row `held` by this booking → `pending`, clear `marketplace_booking_id`, then run the same path as the existing `requeue` route (auto-dispatch resumes). Any other state → 200 no-op.
3. **Validate driver** — `POST /v1/internal/marketplace/assignments/validate` `{tenant_id, carrier_id, driver_id, shipment_id, booking_id}`. Read-only: driver exists in `driver_ops.drivers` with same tenant, `carrier_id = carrier_id`, active; passes the same compliance gate normal assignment uses; queue row is `held` by this booking. 200 or 422 with a reason code (`DRIVER_NOT_FOUND`, `DRIVER_NOT_CARRIERS`, `DRIVER_INACTIVE`, `DRIVER_NOT_COMPLIANT`, `HOLD_MISSING`).
4. **Assign** — `POST /v1/internal/marketplace/assignments` same body. Idempotent on `booking_id`: re-validates, creates a normal driver assignment for that driver through dispatch's existing assignment path (so `assignment_events.rs` emits the pickup leg, sequence 1, and the delivery leg, sequence 2, with addresses and coordinates from the queue/shipment data dispatch already holds), sets the row `dispatched`. Returns `{assignment_id, pickup_task_id, delivery_task_id}`; a repeat call returns the same ids without emitting again.
   - `payout_cents = 0` on both legs: the carrier is paid through the booking price and pays its own driver; the platform credits nothing to the driver.
   - Legs use the shipment's origin (pickup) and destination (delivery), the same data normal dispatch uses, so POP/POD coordinates match.
   - Side effects that **must not** fire for a truck job: gig-pool offers/broadcasts, any platform earnings credit for the driver. Side effects that **should** fire: `TaskAssigned` legs, `DRIVER_ASSIGNED` (shipment goes to `pickup_assigned`, consignee message), the driver push driver-ops already sends. If the reused path cannot suppress the forbidden ones, fork a thin variant.

Every path in dispatch that auto-dispatches, offers, quick-dispatches, requeues or manually assigns must skip or refuse `held` rows. The dispatch console shows held rows as "Held for truck booking".

### 5.3 Accept sequence (carrier)

`POST /v1/marketplace/bookings/:id/accept` gains body `{ "driver_id": "<uuid>" | null }` (`null`/absent = outside driver).

1. Load booking, check carrier ownership and `Pending` (as today).
2. If `driver_id`: call dispatch **validate**. Failure → 422 to the partner; nothing captured.
3. Capture the hold (online payments, as today).
4. CAS `Pending → Accepted`, storing `driver_id`.
5. If `driver_id`: call dispatch **assign**; on success store `dispatch_assignment_id`, `pickup_task_id`, `delivery_task_id`, `dispatched_at`. On failure log a warning and respond 200 with `dispatch_pending: true`.
6. Publish `booking.accepted`.

**Dispatch sweeper** (carrier, every 60 s, alongside `sweep_expired_bookings`): for bookings `Accepted` with `driver_id` set and `dispatched_at` null, retry **assign** (idempotent). Transient errors (5xx, timeout) are retried silently. A refusal (422 from dispatch's re-validation, e.g. the driver was deactivated or fell out of compliance after validate) stops retries for that driver and stores `dispatch_error` (reason code) on the booking; after 30 minutes of transient failures `dispatch_error = 'DISPATCH_UNAVAILABLE'` is also stored and an error logged each run.

**Exit when dispatch cannot succeed** — `POST /v1/marketplace/bookings/:id/driver` `{driver_id: uuid | null}` (`CARRIERS_READ`, carrier ownership): allowed only while `Accepted` and `dispatched_at` is null. A new `driver_id` is validated, stored, `dispatch_error` cleared, and assign retried at once; `null` switches the booking to outside driver (portal buttons become available). The partner portal shows `dispatch_error` with a "Change driver" action. Once dispatch has succeeded, the driver cannot be changed (non-goal).

**Release sweeper**: for bookings `Rejected`/`Cancelled` with `hold_placed_at` set and `hold_released_at` null, retry **release**. This also covers Online bookings never paid: `sweep_expired_bookings` already expires a `Pending` booking whose response window (counted from `created_at` when unauthorized) lapses, and `booking_payment_consumer` already cancels on `payment.intent.failed`; both end `Cancelled`, so the hold is released.

### 5.4 Completion consumer (carrier, new)

`booking_task_consumer` on `PICKUP_COMPLETED` and `DELIVERY_COMPLETED`, using `KafkaConsumer::with_retry`, group `"{group_id}-booking-tasks"`.
- Look up a booking by `task_id` (`pickup_task_id` or `delivery_task_id`, both indexed). None → ack and skip (most events are ordinary shipments).
- Pickup topic → `record_pickup(driver_app)`, store `pop_id`, `picked_up_at = completed_at`.
- Delivery topic → `mark_delivered(driver_app)`, store `pod_id`, `delivered_at = completed_at`.
- A transition that already happened is a no-op ack (redelivery). A CAS conflict is retried by the consumer's retry policy.
- Events that arrive for a booking in a state that does not accept them are **recorded, never dead-lettered**:
  - Delivery while `Disputed` → store `pod_id`/`delivered_at` as evidence, status stays `Disputed` (admin sees the POD when resolving).
  - Delivery after `Cancelled` (dispute resolved cancelled) → store `pod_id`/`delivered_at` as evidence, no status change, log at warn.
  - Pickup when already `InTransit`/`Delivered`/`Disputed` → store `pop_id` if null, no status change.
  - Only infrastructure errors (DB down) go through retry → `.dlq`.

### 5.5 Portal fallback routes (carrier)

- `POST /v1/marketplace/bookings/:id/pickup` (existing) — refuse 409 `DRIVER_ASSIGNED` when `driver_id` is set.
- **New** `POST /v1/marketplace/bookings/:id/deliver` `{received_by?: string ≤ 200, notes?: string ≤ 1000}` — `CARRIERS_READ`, carrier ownership, `InTransit` only, refused when `driver_id` set.

### 5.6 Disputes

- **New** `POST /v1/marketplace/bookings/:id/dispute` `{reason: string 1..1000}` — `MARKETPLACE_BOOK`, only the booking's `booked_by_user_id` (same ownership rule as the existing merchant cancel). Rules per §5.1. 409 outside the window or wrong state.
- `carrier_email` everywhere means `carriers.contact_email` (the address partners sign in with), not the accepting user.
- **New** `POST /v1/marketplace/bookings/:id/resolve-dispute` `{outcome: "delivered" | "cancelled", resolution_notes: string 1..2000}` — `CARRIERS_MANAGE` (admin), tenant-scoped. This is the path the admin portal already calls.
- Resolving `cancelled` does not touch payment; the event carries `refund_due: true` for T3. Open driver tasks (dispute raised from `in_transit`) are not auto-cancelled; admin uses the existing task overrides.

### 5.7 Events (`libs/events`)

Typed payloads for every marketplace topic (replace the ad-hoc `json!` for `requested`). Common fields: `booking_id, listing_id, carrier_id, tenant_id, shipment_id, awb, pickup_label, dropoff_label, merchant_user_id, merchant_email (Option), carrier_email`, plus per-event fields:

| Topic (`logisticos.carrier.marketplace.…`) | New? | Published when | Extra fields |
|---|---|---|---|
| `booking.requested` | existing | booking visible to carrier: Invoice at create; **Online at payment authorized (today never)** | `quoted_price_cents, pickup_at` |
| `booking.accepted` | existing | accept | `driver_id?` , `accepted_at` |
| `booking.rejected` | existing | reject | `rejected_at` |
| `pickup.recorded` | existing | `→ InTransit` | `source: driver_app\|portal, picked_up_by?, picked_up_at` |
| `booking.delivered` | **new** | `→ Delivered` (incl. dispute resolved delivered) | `source, delivered_at, pod_id?` |
| `booking.cancelled` | **new** | merchant cancel, expiry, payment failure | `reason: merchant\|expired\|payment_failed` |
| `booking.disputed` | **new** | dispute raised | `reason, disputed_at` |
| `booking.dispute_resolved` | **new** | admin resolves | `outcome, refund_due, resolved_at` |

Publishing stays best-effort after the state change is persisted (existing pattern); the state is the source of truth, events drive notifications only. New topics + `.dlq` go into `scripts/create-kafka-topics.sh`.

`merchant_email` comes from a new `booked_by_email` column filled from the JWT email claim at booking creation.

### 5.8 Notifications (engagement)

New inline mappings in `event_consumer.rs`, **email only** (only reliable channel today), recipients taken from the payload:

| Event | To | Message gist |
|---|---|---|
| requested | carrier_email | New truck booking awaiting your response (pickup, price, respond-by) |
| accepted | merchant_email | Booking accepted; driver assigned / carrier will collect |
| rejected | merchant_email | Booking declined; hold released |
| pickup.recorded | merchant_email | Cargo collected |
| delivered | merchant_email | Delivered; you can raise a dispute within 48 h |
| cancelled (expired / payment_failed) | merchant_email | Booking cancelled and why |
| disputed | carrier_email | Merchant raised a dispute (reason) |
| dispute_resolved | merchant_email and carrier_email | Outcome and notes |

A missing `merchant_email` skips the merchant message (old rows). The driver is already notified by driver-ops when tasks are created.

### 5.9 Data changes

**carrier `0008_booking_completion.sql`** on `carrier.marketplace_bookings`: `driver_id UUID`, `dispatch_error TEXT`, `dispatch_assignment_id UUID`, `pickup_task_id UUID`, `delivery_task_id UUID`, `dispatched_at`, `hold_placed_at`, `hold_released_at`, `delivered_at`, `delivered_by TEXT`, `delivery_notes TEXT`, `pop_id UUID`, `pod_id UUID`, `booked_by_email TEXT`, `dispute_reason TEXT`, `disputed_at`, `disputed_by UUID`, `dispute_outcome TEXT CHECK (delivered|cancelled)`, `dispute_resolution_notes TEXT`, `dispute_resolved_at`, `dispute_resolved_by UUID` (timestamps `TIMESTAMPTZ`); partial unique indexes on `pickup_task_id` and `delivery_task_id`; partial indexes for the two sweepers; a `CHECK` on `status` listing the seven values (safe: 0 rows in production).

**dispatch `0021_marketplace_hold.sql`**: extend `dispatch_queue.status` CHECK with `held`; add `marketplace_booking_id UUID NULL`; partial index on it.

### 5.10 Portals

- **Partner portal:** Accept dialog with a driver picker (existing partner-scoped `GET /v1/drivers`, active drivers only) plus "Outside driver (not on the app)". Booking row shows the driver and a "Dispatch pending" badge when `dispatched_at` is null. "Record pickup" and new "Mark delivered" (received-by, notes) appear only for outside-driver bookings. Disputed bookings show the reason. Remove the inaccurate `shipment.picked_up` comment in `PickupModal.tsx`.
- **Merchant portal:** "Raise dispute" button (in transit, or delivered within the window) with a reason box; delivered/disputed/resolved states shown; booking creation surfaces the new 409 reasons ("already has a driver", "already booked").
- **Admin portal:** dispute modal adds the outcome choice (delivered / cancelled) to the existing notes call; move the inline `authFetch` into `lib/api/marketplace.ts`.
- All new strings go through each portal's existing i18n mechanism (EN, PH).

### 5.11 Rollout

1. Create the new topics and `.dlq`s on the broker (`scripts/create-kafka-topics.sh`), verify partitions.
2. Deploy dispatch (migration 0021 + routes) before carrier (carrier now calls them on booking creation).
3. Deploy carrier (migration 0008, consumer, sweepers), engagement, then portals.
4. Smoke test on the VPS with the demo tenant: listing → booking (hold placed) → accept with a carrier driver → tasks in the driver app → POP → POD → `delivered` → dispute → admin resolve; and an outside-driver booking via portal buttons; and a reject releasing the hold.

## 6. Calls made by the designer (owner may override)

- Hold is placed at booking creation and refuses already-dispatched shipments, rather than overriding an existing platform assignment.
- Validate-then-capture-then-assign order, with an idempotent assign and a retry sweeper, instead of a distributed transaction.
- `payout_cents = 0` for carrier drivers on truck jobs.
- Dispute window 48 h, configurable; disputes allowed from `in_transit` too (so a never-delivered job has recourse); one dispute per booking.
- Resolution outcomes are `delivered` or `cancelled`; refunds deferred to T3 via `refund_due`.
- Email-only notifications until FCM/Twilio are live.
- `Accepted → Delivered` allowed only from the driver-app delivery event, to absorb out-of-order Kafka topics.
- Partner may change the driver (or switch to outside driver) only while dispatch has not succeeded; this is the exit for a permanent assign failure after payment was captured.
- Driver events against a disputed/cancelled booking are kept as evidence, never dead-lettered.
- Truck legs always run shipment origin → destination; only the booking's `booked_by_user_id` may dispute; `carrier_email` = carrier contact email.
- No admin booking-creation path exists (only listings), so every booking goes through `create_booking` and its hold. During the deploy window an old carrier build could create holdless bookings; acceptable with 0 production bookings.

## 7. Left to the builder

- Which existing dispatch function to reuse for **assign** with a fixed driver (the `internal_assign` / `quick_dispatch` path or the driver-assignment service), as long as it emits both legs through `assignment_events.rs` and respects the compliance gate.
- Whether the queue row alone carries enough address, contact and coordinate data for both legs, or dispatch must read more from its own tables.
- Confirm a delivery PIN is issued (or validly waived) for a marketplace shipment so POD submit succeeds; record the finding.
- Every reader of `dispatch_queue.status` (Rust matches, console views, analytics) that must learn the `held` value.
- Every dispatch code path that must skip `held` rows (shipment consumer auto-dispatch, gig broadcast, offer re-broadcast, admin assign, requeue, any stuck-order sweeper).
- Exact HTTP error envelope and reason codes, following each service's existing `AppError` conventions.
- Tests: entity state-machine unit tests for every transition and refusal; dispatch hold/assign tests against the DB (follow the existing DB test harness, and confirm the tests actually run — see memory `rust_dead_test_harness`); consumer handler tests; portal type-check, lint and tests.
