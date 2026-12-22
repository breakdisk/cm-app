# Marketplace Booking Dispatch & Completion Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A vehicle-marketplace booking can be dispatched to one of the carrier's own drivers, finishes as `delivered` (driver app or portal), can be disputed by the merchant and resolved by admin, and its shipment is never dispatched twice.

**Architecture:** Dispatch owns the shipment: a new `held` queue state reserves it for a booking, and new internal routes validate/assign a carrier-chosen driver through the existing `quick_dispatch_paying` path. Carrier owns the booking: new entity transitions, a dispatch client called synchronously at create/accept, sweepers for retry, and a `KafkaConsumer` that turns driver-ops task completions into booking transitions. Engagement emails merchant and carrier from new marketplace events.

**Tech Stack:** Rust (Axum, SQLx, rdkafka, `logisticos-events` KafkaConsumer + RetryPolicy), PostgreSQL migrations, Next.js portals (TypeScript).

**Spec:** `docs/superpowers/specs/2026-12-21-marketplace-booking-completion-design.md` (approved 2026-12-21). Read it before any task.

## Global Constraints

- Work only in worktree `D:\LogisticOS\.claude\worktrees\marketplace-completion`, branch `feat/carrier/marketplace-booking-completion`. Never touch the main checkout.
- Before every cargo command: `export CARGO_INCREMENTAL=0`. If `link.exe` fails with 1318/1180/1140 the disk is full: delete `C:\cargo-target-logisticos\debug\incremental` and retry; use `cargo check` when only types need verifying.
- Package names: `logisticos-carrier`, `logisticos-dispatch`, `logisticos-events`; read engagement's package name from `services/engagement/Cargo.toml`.
- Zero `unwrap()`/`expect()` in production paths; errors via `AppError`/`anyhow`. Tests may unwrap.
- Every internal HTTP call sends `logisticos_auth::internal::HEADER` with `logisticos_auth::internal::secret()` on the request (copy `services/carrier/src/infrastructure/payments_client.rs`). Every internal route is inside `logisticos_auth::internal::protect(...)`.
- `tenant_id` sent to dispatch is always the booking's `tenant_id` (from the JWT at creation), never client input.
- New Kafka topics: add `create_topic` lines under "Marketplace (spot truck) bookings" in `scripts/create-kafka-topics.sh`, and a `create_dlq_topic` line for every topic read through `KafkaConsumer`. Add every new topic constant to the inline array in `libs/events/src/topics.rs` test `all_topics_are_lowercase_dot_separated`.
- Dispute window config: `MARKETPLACE__DISPUTE_WINDOW_HOURS`, default `48`.
- Text bounds: dispute `reason` 1..=1000 chars, `resolution_notes` 1..=2000, `received_by` ≤ 200, delivery `notes` ≤ 1000 (trimmed; empty after trim counts as absent / invalid where required).
- Dispatch reason codes (exact strings, returned as `{"error":{"code": "<CODE>", ...}}` through the service's existing AppError envelope): hold → `ALREADY_BOOKED`, `ALREADY_DISPATCHED`, `SHIPMENT_CANCELLED`, `NOT_IN_DISPATCH` (HTTP 409); validate/assign → `DRIVER_NOT_FOUND`, `DRIVER_NOT_CARRIERS`, `DRIVER_INACTIVE`, `DRIVER_NOT_COMPLIANT`, `DRIVER_BUSY`, `HOLD_MISSING` (HTTP 422).
- Truck jobs: `payout_cents = Some(0)` on both legs; no gig offer broadcast for a held/marketplace row.
- Portals: marketplace pages today are hardcoded English with no `useTranslations`; follow that existing convention (the spec's i18n line is a pre-existing gap for these pages, not part of this change). Portal gates: `npm run lint`, `npm run typecheck`, `npm test` in the portal directory — an eslint *error* (e.g. unescaped `'` in JSX) fails CI even when `tsc` passes.
- Commit after each task with a conventional message ending in `Co-Authored-By: Claude Sonnet 5.5 <noreply@anthropic.com>`. Use `git commit -F <file>` if the message has special characters.

**Deviation from spec §5.4/§5.9 (planner's call):** dispatch's existing `emit_assignment_events` mints task ids internally, so carrier matches completion events by **`shipment_id`** (a held shipment can carry only one live booking) instead of by stored task ids. Columns `pickup_task_id`/`delivery_task_id` are dropped from the migration; `dispatch_assignment_id` stays. Lookup: booking with that `shipment_id`, `driver_id IS NOT NULL`, status in (`accepted`,`in_transit`,`disputed`,`delivered`,`cancelled`), most recent first.

## Review Focus

1. **Redelivered `SHIPMENT_CREATED` for a held shipment** — dispatch's `upsert` must keep `status='held'` and `marketplace_booking_id`; otherwise the 90 s sweeper auto-assigns a platform driver to a booked shipment. (Task 2 test `upsert_keeps_a_held_row_held`.)
2. **Two merchants book the same shipment at once** — the hold is one conditional UPDATE; the second gets `ALREADY_BOOKED`, and no booking row is left `pending` for it. (Task 2 `second_hold_for_another_booking_is_refused`, Task 5 `refused_hold_cancels_the_booking_and_returns_409`.)
3. **Partner double-clicks Accept with a driver** — exactly one assignment; the repeat assign returns the same `assignment_id`. (Task 3 `assign_is_idempotent_per_booking`, Task 6 `accept_twice_does_not_assign_twice`.)
4. **Driver completion events for ordinary shipments and redeliveries** — acked with no write; a redelivered delivery event on a `delivered` booking changes nothing. (Task 7 `unrelated_shipment_event_is_ignored`, `redelivered_delivery_is_a_noop`.)
5. **Dispute at the window edge or twice** — allowed at exactly `delivered_at + 48h`, refused one second later, refused after a resolution. (Task 4 `dispute_window_edges`, `a_resolved_booking_cannot_be_disputed_again`.)

---

### Task 1: Marketplace events (libs/events + topic script)

**Files:**
- Modify: `libs/events/src/topics.rs`, `libs/events/src/payloads.rs`, `scripts/create-kafka-topics.sh`

**Interfaces:**
- Produces (topics): `MARKETPLACE_BOOKING_DELIVERED = "logisticos.carrier.marketplace.booking.delivered"`, `MARKETPLACE_BOOKING_CANCELLED = "logisticos.carrier.marketplace.booking.cancelled"`, `MARKETPLACE_BOOKING_DISPUTED = "logisticos.carrier.marketplace.booking.disputed"`, `MARKETPLACE_BOOKING_DISPUTE_RESOLVED = "logisticos.carrier.marketplace.booking.dispute_resolved"`.
- Produces (payloads, all `Debug, Clone, Serialize, Deserialize`):
  - `MarketplaceBookingRef { booking_id, listing_id, carrier_id, tenant_id, shipment_id: Uuid, awb, pickup_label, dropoff_label: String, merchant_user_id: Option<Uuid>, merchant_email: Option<String>, carrier_email: Option<String> }` — all `Option` fields `#[serde(default)]`.
  - Each event struct holds `#[serde(flatten)] pub booking: MarketplaceBookingRef` plus:
    - `MarketplaceBookingRequested { quoted_price_cents: i64, pickup_at: String, requested_at: String }` (new struct)
    - `MarketplaceBookingAccepted { driver_id: Option<Uuid>, accepted_at: String }` (replace existing fields with flatten + these)
    - `MarketplaceBookingRejected { rejected_at: String }`
    - `MarketplacePickupRecorded { source: String /* "driver_app"|"portal" */, picked_up_by: Option<String>, pickup_notes: Option<String>, picked_up_at: String }`
    - `MarketplaceBookingDelivered { source: String, delivered_at: String, pod_id: Option<Uuid> }`
    - `MarketplaceBookingCancelled { reason: String /* "merchant"|"expired"|"payment_failed"|"hold_refused" */, cancelled_at: String }`
    - `MarketplaceBookingDisputed { reason: String, disputed_at: String }`
    - `MarketplaceBookingDisputeResolved { outcome: String /* "delivered"|"cancelled" */, refund_due: bool, resolution_notes: String, resolved_at: String }`

- [ ] **Step 1: Write failing tests** in `libs/events/src/payloads.rs` `#[cfg(test)]`:
  - `marketplace_ref_is_flattened_into_the_event`: serialize a `MarketplaceBookingDelivered` → JSON has top-level `"merchant_email"`, `"shipment_id"`, `"source"`, and no `"booking"` key.
  - `old_accepted_payload_without_new_fields_still_parses`: `{"booking_id":..,"listing_id":..,"carrier_id":..,"tenant_id":..,"shipment_id":..,"awb":"A","pickup_label":"P","dropoff_label":"D","accepted_at":"t"}` deserializes, `driver_id == None`, `merchant_email == None`.
  - Add the four new constants to the `all_topics_are_lowercase_dot_separated` array.
- [ ] **Step 2: Run** `cargo test -p logisticos-events` — expect compile failure (types missing).
- [ ] **Step 3: Implement** the constants and structs above. Fix every compile error in services that construct the changed `MarketplaceBookingAccepted/Rejected/PickupRecorded` (only `services/carrier/src/application/services/marketplace.rs`): build the `MarketplaceBookingRef` via a new carrier helper `fn booking_ref(b: &MarketplaceBooking, carrier_email: Option<String>) -> MarketplaceBookingRef` in that file (carrier_email `None` for now; Task 5 fills it).
- [ ] **Step 4: Topic script.** Add `create_topic` lines for the four new topics; add `create_dlq_topic` lines for `logisticos.driver.pickup.completed` and `logisticos.driver.delivery.completed` (consumed via `KafkaConsumer` in Task 7). Run `bash -n scripts/create-kafka-topics.sh` → no output.
- [ ] **Step 5: Run** `cargo test -p logisticos-events && cargo check -p logisticos-carrier` → pass.
- [ ] **Step 6: Commit** `feat(events): marketplace booking lifecycle topics and payloads`.

---

### Task 2: Dispatch `held` queue state

**Files:**
- Create: `services/dispatch/migrations/0021_marketplace_hold.sql`
- Modify: `services/dispatch/src/infrastructure/db/dispatch_queue_repo.rs`
- Test: `services/dispatch/tests/marketplace_hold_db.rs` (real-DB test, copy the scratch-database harness of `services/dispatch/tests/assignment_close_db.rs`, including its skip-when-`DATABASE_URL`-unset / panic-when-`CI` behaviour)

**Interfaces:**
- Produces on `DispatchQueueRepository` (trait, with Pg impl; give in-memory test doubles a default or explicit impl):
  - `async fn place_marketplace_hold(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> anyhow::Result<HoldOutcome>`
  - `async fn release_marketplace_hold(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> anyhow::Result<bool>` (true = released)
- `pub enum HoldOutcome { Held, AlreadyBooked, AlreadyDispatched, ShipmentCancelled, NotInDispatch }` in the same file.
- `DispatchQueueRow` gains `#[serde(default)] pub marketplace_booking_id: Option<Uuid>`.

- [ ] **Step 1: Migration** `0021_marketplace_hold.sql`: drop and re-add the `dispatch_queue` status CHECK as `('pending','dispatched','cancelled','held')` (look up the constraint name in 0003 / `pg_constraint`; use `DROP CONSTRAINT IF EXISTS`), `ADD COLUMN IF NOT EXISTS marketplace_booking_id UUID NULL`, partial index `WHERE marketplace_booking_id IS NOT NULL`.
- [ ] **Step 2: Write failing DB tests** in `marketplace_hold_db.rs` (insert a pending row via `upsert` first):
  - `hold_moves_pending_to_held`: outcome `Held`, row status `held`, `marketplace_booking_id = booking`.
  - `hold_is_idempotent_for_the_same_booking`: second call → `Held`.
  - `second_hold_for_another_booking_is_refused`: → `AlreadyBooked`, row still owned by the first booking.
  - `hold_refuses_dispatched_and_cancelled_and_missing`: → `AlreadyDispatched` / `ShipmentCancelled` / `NotInDispatch`.
  - `hold_for_wrong_tenant_is_not_in_dispatch`.
  - `upsert_keeps_a_held_row_held`: hold, then `upsert` the same shipment again (redelivered SHIPMENT_CREATED) → still `held`, booking id kept.
  - `reset_to_pending_does_not_unhold`: `reset_to_pending` on a held row → still `held`.
  - `list_all_pending_skips_held`.
  - `release_returns_held_row_to_pending`: → `true`, status `pending`, booking id NULL; release by another booking id → `false`, unchanged.
  - `hold_cancels_open_offers`: an open `task_offers` row for the shipment (see `0012_task_offers.sql` for columns/states) is no longer open after the hold.
- [ ] **Step 3: Run** `DATABASE_URL=<local postgis url> cargo test -p logisticos-dispatch --test marketplace_hold_db` → FAIL (methods missing). If no local Postgres+PostGIS is available, say so in the task report; the tests must still compile (`cargo test -p logisticos-dispatch --no-run`).
- [ ] **Step 4: Implement.** Hold = one `UPDATE ... SET status='held', marketplace_booking_id=$3 WHERE shipment_id=$2 AND tenant_id=$1 AND status='pending' RETURNING`; if no row updated, read the row to classify (same booking + held → `Held`; other booking → `AlreadyBooked`; `dispatched`; `cancelled`, or present in `shipment_cancellations` → `ShipmentCancelled`; absent → `NotInDispatch`). Cancel open offers in the same transaction, reusing the SQL `cancel_for_shipment` uses for offers. `upsert`'s ON CONFLICT must leave `status` and `marketplace_booking_id` untouched when the existing status is `held`. `reset_to_pending` adds `AND status <> 'held'`. Add `marketplace_booking_id` to every SELECT column list and to the row literal in `shipment_consumer.rs::handle_shipment_created` (`None`).
- [ ] **Step 5: Status readers.** Grep `services/dispatch` and `apps/admin-portal/src` for queue status literals (`"pending"`, `"dispatched"`, `"cancelled"`, status unions/filters). Code that must not act on held rows (offer re-broadcast, any sweeper, admin assign) must skip `held`; the admin dispatch queue view labels `held` as "Held for truck booking". List every reader you checked in the task report.
- [ ] **Step 6: Run** the DB tests (if Postgres available) and `cargo test -p logisticos-dispatch` → PASS.
- [ ] **Step 7: Commit** `feat(dispatch): held queue state for marketplace bookings`.

---

### Task 3: Dispatch marketplace internal routes

**Files:**
- Create: `services/dispatch/src/api/http/marketplace_internal.rs`
- Modify: `services/dispatch/src/api/http/mod.rs` (internal_router), `services/dispatch/src/application/services/driver_assignment_service.rs`, `services/dispatch/src/domain/repositories/mod.rs` + `services/dispatch/src/infrastructure/db/driver_avail_repo.rs`
- Test: `services/dispatch/tests/unit/main.rs` (in-memory, existing style) for the service logic; route wiring test in the same file if the existing unit harness builds a Router.

**Interfaces:**
- Consumes: Task 2 `place_marketplace_hold`, `release_marketplace_hold`, `HoldOutcome`.
- Produces (routes, JSON body for all: `MarketplaceDispatchRequest { tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid, carrier_id: Option<Uuid>, driver_id: Option<Uuid> }`):
  - `POST /v1/internal/marketplace/holds` → 200 `{"data":{"status":"held"}}` or 409 with a hold reason code.
  - `POST /v1/internal/marketplace/holds/release` → 200 `{"data":{"released": bool}}`.
  - `POST /v1/internal/marketplace/assignments/validate` (needs carrier_id + driver_id) → 200 `{"data":{"ok":true}}` or 422 with a driver reason code.
  - `POST /v1/internal/marketplace/assignments` (same) → 200 `{"data":{"assignment_id": Uuid}}` or 422.
- Produces (service, on `DriverAssignmentService`):
  - `pub async fn validate_marketplace_driver(&self, tenant_id: TenantId, req: &MarketplaceDispatchRequest) -> Result<(), MarketplaceRefusal>`
  - `pub async fn assign_marketplace_driver(&self, tenant_id: TenantId, req: &MarketplaceDispatchRequest) -> Result<Uuid /*assignment_id*/, MarketplaceAssignError>` where `MarketplaceAssignError::{Refused(MarketplaceRefusal), Other(AppError)}`.
  - `pub enum MarketplaceRefusal { DriverNotFound, DriverNotCarriers, DriverInactive, DriverNotCompliant, DriverBusy, HoldMissing }` with `fn code(&self) -> &'static str` returning the Global-Constraints strings.
- Produces (repo, `DriverAvailabilityRepository` or whichever trait owns `carrier_id`): `async fn marketplace_driver(&self, driver_id: &DriverId) -> anyhow::Result<Option<MarketplaceDriverRow>>`, `MarketplaceDriverRow { tenant_id: Uuid, carrier_id: Option<Uuid>, is_active: bool }` from `SELECT tenant_id, carrier_id, is_active FROM driver_ops.drivers WHERE user_id = $1` (verify the column names against driver-ops migrations; adjust and note).

- [ ] **Step 1: Write failing tests** (mock repos as the unit harness does):
  - `validate_refuses_a_driver_of_another_carrier` → `DriverNotCarriers`; another tenant → `DriverNotFound`; inactive → `DriverInactive`; compliance cache says not assignable → `DriverNotCompliant`; driver with active assignment → `DriverBusy`; queue row not `held` by this booking → `HoldMissing`; all good → `Ok`.
  - `assign_creates_one_assignment_with_zero_payout`: emitted `TaskAssigned` legs carry `payout_cents == Some(0)`, `driver_id` = requested driver; queue row becomes `dispatched`; no offer broadcast called.
  - `assign_is_idempotent_per_booking`: second call returns the same `assignment_id` and emits nothing new.
- [ ] **Step 2: Run** `cargo test -p logisticos-dispatch --test unit` → FAIL.
- [ ] **Step 3: Implement.** `assign_marketplace_driver`: if the row is `dispatched` and `marketplace_booking_id == booking_id`, return the shipment's active assignment id (`assignment_repo` lookup by shipment); else run `validate_marketplace_driver`, then reuse the body of `quick_dispatch_paying` with `preferred_driver_id = Some(driver)`, `agreed_payout_cents = Some(0)`, accepting status `held` (owned by this booking) instead of `pending`. Extract the shared part of `quick_dispatch_paying` into a private fn rather than duplicating it; do not change `quick_dispatch`'s behaviour for `pending` rows. Handlers parse `MarketplaceDispatchRequest`, map `HoldOutcome`/`MarketplaceRefusal` to 409/422 with `code`, other errors to the existing AppError mapping.
- [ ] **Step 4: Run** `cargo test -p logisticos-dispatch` → PASS; `cargo clippy -p logisticos-dispatch --all-targets -- -W warnings` → no new warnings in touched files.
- [ ] **Step 5: Commit** `feat(dispatch): internal marketplace hold, validate and assign routes`.

---

### Task 4: Carrier booking entity, migration and repository

**Files:**
- Create: `services/carrier/migrations/0008_booking_completion.sql`
- Modify: `services/carrier/src/domain/entities/mod.rs`, `services/carrier/src/domain/repositories/mod.rs`, `services/carrier/src/infrastructure/db/mod.rs`, `services/carrier/src/test_support.rs` (`Market`), `services/carrier/src/application/services/marketplace.rs` (`FakeRepo` only)
- Test: entity tests in `services/carrier/src/domain/entities/mod.rs` new `#[cfg(test)] mod booking_lifecycle_tests`

**Interfaces:**
- Produces fields on `MarketplaceBooking` (all `Option`, `None` from `place`): `driver_id: Option<Uuid>`, `dispatch_error: Option<String>`, `dispatch_assignment_id: Option<Uuid>`, `dispatched_at`, `hold_placed_at`, `hold_released_at`, `delivered_at: Option<DateTime<Utc>>`, `delivered_by: Option<String>`, `delivery_notes: Option<String>`, `pop_id`, `pod_id: Option<Uuid>`, `booked_by_email: Option<String>`, `dispute_reason: Option<String>`, `disputed_at`, `disputed_by: Option<Uuid>`, `dispute_outcome: Option<DisputeOutcome>`, `dispute_resolution_notes: Option<String>`, `dispute_resolved_at`, `dispute_resolved_by: Option<Uuid>`.
- `pub enum DisputeOutcome { Delivered, Cancelled }` (`as_str` → `"delivered"|"cancelled"`, `from_str`).
- `pub enum CompletionSource { DriverApp, Portal }` (`as_str` → `"driver_app"|"portal"`).
- Methods (all `-> anyhow::Result<()>` unless stated):
  - `accept(&mut self, driver_id: Option<Uuid>)` — replaces `accept()`; update its callers.
  - `record_pickup(&mut self, source: CompletionSource, picked_up_by: Option<String>, notes: Option<String>, at: DateTime<Utc>, pop_id: Option<Uuid>)` — `Accepted → InTransit`; `Portal` refused when `driver_id.is_some()`.
  - `mark_delivered(&mut self, source: CompletionSource, at: DateTime<Utc>, pod_id: Option<Uuid>, delivered_by: Option<String>, notes: Option<String>)` — `InTransit → Delivered`; `Accepted → Delivered` only for `DriverApp` (sets `picked_up_at = at` if `None`); `Portal` refused when `driver_id.is_some()`.
  - `dispute(&mut self, by: Uuid, reason: String, now: DateTime<Utc>, window_hours: i64)` — from `InTransit`, or `Delivered` with `now <= delivered_at + window_hours`; refused if `disputed_at.is_some()`.
  - `resolve_dispute(&mut self, by: Uuid, outcome: DisputeOutcome, notes: String, now: DateTime<Utc>)` — `Disputed → Delivered` (set `delivered_at = now` if `None`) or `→ Cancelled`.
  - `record_late_evidence(&mut self, pop_id: Option<Uuid>, pod_id: Option<Uuid>, at: DateTime<Utc>) -> bool` — stores ids/`delivered_at` only where `None`, never changes status; returns whether anything changed.
  - `change_driver(&mut self, driver_id: Option<Uuid>)` — only `Accepted` with `dispatched_at == None`; clears `dispatch_error`.
  - `pub fn is_refused_for_portal(&self) -> bool { self.driver_id.is_some() }`.
- Produces on `MarketplaceRepository`:
  - `async fn find_booking_for_driver_event(&self, shipment_id: Uuid) -> anyhow::Result<Option<MarketplaceBooking>>` (lookup rule in Global Constraints deviation note)
  - `async fn list_bookings_awaiting_dispatch(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>>` (`accepted`, `driver_id` NOT NULL, `dispatched_at` NULL, `dispatch_error` NULL)
  - `async fn list_bookings_awaiting_hold_release(&self, limit: i64) -> anyhow::Result<Vec<MarketplaceBooking>>` (`rejected|cancelled`, `hold_placed_at` NOT NULL, `hold_released_at` NULL)
  - Existing `save_booking`/`transition_booking` persist every new mutable column.

- [ ] **Step 1: Migration** adds the columns above (`TIMESTAMPTZ` for times; `dispute_outcome TEXT CHECK (dispute_outcome IN ('delivered','cancelled'))`), a `CHECK` on `status` with the seven values, an index on `shipment_id`, and the two partial indexes matching the sweeper queries.
- [ ] **Step 2: Write failing entity tests** (`booking_lifecycle_tests`), building bookings with `MarketplaceBooking::place(...)` (copy the argument list from `marketplace.rs` tests):
  - `accept_with_driver_stores_it`
  - `portal_pickup_and_delivery_are_refused_when_a_driver_is_assigned`
  - `driver_app_delivery_may_skip_a_lost_pickup` (Accepted → Delivered, `picked_up_at` set)
  - `portal_delivery_requires_in_transit`
  - `dispute_window_edges`: `delivered_at = T`; dispute at `T+48h` OK; on a fresh copy at `T+48h+1s` refused.
  - `dispute_from_in_transit_is_allowed`; `dispute_from_accepted_is_refused`
  - `a_resolved_booking_cannot_be_disputed_again`
  - `resolve_as_cancelled_keeps_payment_untouched` (`payment_status` unchanged)
  - `late_evidence_never_changes_status` (on `Disputed` and on `Cancelled`)
  - `driver_can_change_only_before_dispatch`
- [ ] **Step 3: Run** `cargo test -p logisticos-carrier --lib booking_lifecycle` → FAIL.
- [ ] **Step 4: Implement** entity, repo trait, Pg impl (`MarketplaceBookingRow`, `TryFrom`, `BOOKING_COLS`, INSERT, both UPDATEs), `Market` and `FakeRepo` (make `find_booking_by_id`/`save_booking` real in `Market` if Task 5–8 HTTP tests need them). Keep existing callers compiling with unchanged behaviour: service `accept_booking` calls `accept(None)`; service `record_pickup` calls `record_pickup(CompletionSource::Portal, .., Utc::now(), None)`.
- [ ] **Step 5: Run** `cargo test -p logisticos-carrier` → PASS.
- [ ] **Step 6: Commit** `feat(carrier): booking completion, dispute and driver fields`.

---

### Task 5: Carrier dispatch client, hold at booking, release on every exit

**Files:**
- Create: `services/carrier/src/infrastructure/dispatch_client.rs`
- Modify: `services/carrier/src/config.rs`, `services/carrier/src/bootstrap.rs`, `services/carrier/src/application/services/marketplace.rs`, `services/carrier/src/api/http/mod.rs` (create handler passes `claims.email`), compose env for carrier (find where `SERVICES__PAYMENTS_URL` is set for carrier and add `SERVICES__DISPATCH_URL` next to it)

**Interfaces:**
- Produces trait in `marketplace.rs`:
  ```rust
  #[async_trait::async_trait]
  pub trait MarketplaceDispatch: Send + Sync {
      async fn place_hold(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError>;
      async fn release_hold(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid) -> Result<(), DispatchCallError>;
      async fn validate_driver(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid, carrier_id: Uuid, driver_id: Uuid) -> Result<(), DispatchCallError>;
      async fn assign_driver(&self, tenant_id: Uuid, shipment_id: Uuid, booking_id: Uuid, carrier_id: Uuid, driver_id: Uuid) -> Result<Uuid, DispatchCallError>;
  }
  pub enum DispatchCallError { Refused(String /*code*/), Unavailable(anyhow::Error) }
  ```
- `DispatchClient::new(base_url: impl Into<String>) -> Self` implements it against Task 3's routes (409/422 → `Refused(code)`, anything else → `Unavailable`).
- `ServicesConfig.dispatch_url: String` (`#[serde(default)]`, empty = not configured).
- `MarketplaceService::with_dispatch(self, d: Arc<dyn MarketplaceDispatch>) -> Self` and `with_carriers(self, repo: Arc<dyn CarrierRepository>) -> Self` (used to read `contact_email` for `carrier_email` in event refs; replace Task 1's `None`).
- `create_booking(&self, tenant_id, booked_by_user_id, booked_by_email: Option<String>, cmd)` — new parameter.
- `CancelReason` gains `PaymentFailed`, `HoldRefused`; `pub async fn sweep_hold_releases(&self) -> anyhow::Result<usize>`.

- [ ] **Step 1: Write failing service tests** (in `marketplace.rs` tests with a `FakeDispatch` recording calls and scripted outcomes):
  - `booking_places_a_hold_before_it_is_visible`: hold called with the booking's id; booking saved with `hold_placed_at` set; `booked_by_email` stored.
  - `refused_hold_cancels_the_booking_and_returns_409` (`Refused("ALREADY_DISPATCHED")` → `AppError::Conflict` carrying the code; no payment authorize call).
  - `dispatch_unavailable_fails_closed_with_503`; `dispatch_not_configured_fails_closed_with_503`.
  - `reject_cancel_expire_and_payment_failure_release_the_hold` (each sets `hold_released_at` after a successful release call).
  - `failed_release_is_retried_by_the_sweeper`.
  - `cancelled_event_is_published_with_reason` for merchant cancel and expiry.
  - `requested_is_published_for_online_bookings_on_authorization` (via `booking_payment_consumer`'s authorized handler; assert the publish happens — use the MockCluster producer or extract a testable `fn` as needed).
- [ ] **Step 2: Run** `cargo test -p logisticos-carrier --lib marketplace` → FAIL.
- [ ] **Step 3: Implement.** Order in `create_booking`: existing checks → `place()` → `place_hold` → persist with `hold_placed_at` (if persist fails, attempt `release_hold` once, return error) → payment as today. `Refused` → persist the booking as `Cancelled` with reason `HoldRefused`, publish cancelled, return `Conflict(code)`. Release in reject, merchant cancel, `void_hold_and_cancel` (expiry), and `booking_payment_consumer::handle_failed`; failure leaves `hold_released_at` NULL for the sweeper. Wire `DispatchClient` in `bootstrap.rs` when `dispatch_url` non-empty; add `sweep_hold_releases` to the existing 60 s sweeper tick. Update existing tests' `service(...)` helper and `test_support::app_state` to supply a permissive `FakeDispatch`.
- [ ] **Step 4: Run** `cargo test -p logisticos-carrier` → PASS.
- [ ] **Step 5: Commit** `feat(carrier): hold the shipment in dispatch for the life of a booking`.

---

### Task 6: Accept with a driver, change driver, dispatch sweeper

**Files:**
- Modify: `services/carrier/src/application/services/marketplace.rs`, `services/carrier/src/api/http/mod.rs`, `services/carrier/src/bootstrap.rs`

**Interfaces:**
- Consumes: Task 5 `MarketplaceDispatch`, Task 4 `accept(driver)`, `change_driver`.
- Produces:
  - `pub struct AcceptBookingInput { #[serde(default)] pub driver_id: Option<Uuid> }`
  - `accept_booking(&self, booking_id: Uuid, carrier_id: Uuid, input: AcceptBookingInput) -> AppResult<AcceptedBooking>`, `pub struct AcceptedBooking { #[serde(flatten)] pub booking: MarketplaceBooking, pub dispatch_pending: bool }` (HTTP returns this bare, keeping today's no-envelope shape plus the flag).
  - `pub async fn change_driver(&self, booking_id: Uuid, carrier_id: Uuid, driver_id: Option<Uuid>) -> AppResult<AcceptedBooking>`; route `POST /v1/marketplace/bookings/:booking_id/driver` (`CARRIERS_READ`, carrier by email as in accept).
  - `pub async fn sweep_pending_dispatch(&self) -> anyhow::Result<usize>`.

- [ ] **Step 1: Write failing tests:**
  - `accept_with_driver_validates_before_capturing`: validate `Refused("DRIVER_NOT_CARRIERS")` → 422-class `AppError::Validation` with the code; `FakePayments.capture` not called; booking still `Pending`.
  - `accept_with_driver_assigns_and_records_it`: `dispatch_assignment_id`, `dispatched_at` set; `dispatch_pending == false`; accepted event carries `driver_id`.
  - `accept_succeeds_when_assign_is_unavailable`: booking `Accepted`, `dispatch_pending == true`.
  - `accept_without_driver_calls_no_dispatch`.
  - `accept_twice_does_not_assign_twice` (second accept refused by state; assign called once).
  - `sweeper_retries_assign_and_stores_refusal`: `Unavailable` → retried next tick; `Refused("DRIVER_INACTIVE")` → `dispatch_error = "DRIVER_INACTIVE"`, not retried again.
  - `sweeper_marks_dispatch_unavailable_after_30_minutes` (accepted more than 30 min ago, still `Unavailable` → `dispatch_error = "DISPATCH_UNAVAILABLE"`).
  - `change_driver_revalidates_and_assigns`; `change_driver_to_none_switches_to_outside_driver`; `change_driver_after_dispatch_is_refused`.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement** per spec §5.3 (validate → capture → CAS accept with driver → assign → publish). HTTP accept handler takes `Option<Json<AcceptBookingInput>>` so an empty body still means outside driver. Add `sweep_pending_dispatch` to the 60 s tick.
- [ ] **Step 4: Run** `cargo test -p logisticos-carrier` → PASS.
- [ ] **Step 5: Commit** `feat(carrier): accept a booking with one of the carrier's drivers`.

---

### Task 7: Completion consumer and portal deliver

**Files:**
- Create: `services/carrier/src/infrastructure/booking_task_consumer.rs`
- Modify: `services/carrier/src/application/services/marketplace.rs`, `services/carrier/src/api/http/mod.rs`, `services/carrier/src/bootstrap.rs`, `services/carrier/src/infrastructure/mod.rs`

**Interfaces:**
- Consumes: `logisticos_events::payloads::TaskCompleted`, `topics::{PICKUP_COMPLETED, DELIVERY_COMPLETED}`, Task 4 `find_booking_for_driver_event`, `record_pickup`, `mark_delivered`, `record_late_evidence`.
- Produces:
  - `pub async fn apply_driver_event(&self, kind: DriverEventKind, ev: &TaskCompleted) -> anyhow::Result<DriverEventOutcome>` on `MarketplaceService`; `pub enum DriverEventKind { Pickup, Delivery }`; `pub enum DriverEventOutcome { NotMarketplace, Applied, Evidence, Noop }`.
  - `pub async fn start_booking_task_consumer(brokers: &str, group_id: &str, svc: Arc<MarketplaceService>) -> anyhow::Result<()>` using `KafkaConsumer::new(brokers, &format!("{group_id}-booking-tasks"), &[PICKUP_COMPLETED, DELIVERY_COMPLETED])?.with_retry(RetryPolicy::idempotent())`; undecodable payload → `Permanent`.
  - `pub struct DeliverBookingInput { pub received_by: Option<String>, pub notes: Option<String> }`; `pub async fn deliver_by_portal(&self, booking_id: Uuid, carrier_id: Uuid, input: DeliverBookingInput) -> AppResult<MarketplaceBooking>`; route `POST /v1/marketplace/bookings/:booking_id/deliver` (`CARRIERS_READ`).
  - `record_pickup` service fn: refuse (`AppError::Conflict("DRIVER_ASSIGNED")`) when a driver is assigned; switch to `transition_booking` CAS.

- [ ] **Step 1: Write failing tests** (service-level, `FakeRepo`):
  - `pickup_event_moves_accepted_to_in_transit` (stores `pop_id`, `picked_up_at = completed_at`, publishes `pickup.recorded` with `source = "driver_app"`).
  - `delivery_event_moves_in_transit_to_delivered` (stores `pod_id`, `delivered_at`, publishes delivered).
  - `delivery_before_pickup_event_still_delivers`.
  - `unrelated_shipment_event_is_ignored` → `NotMarketplace`, no write, no publish.
  - `redelivered_delivery_is_a_noop` → `Noop`.
  - `delivery_while_disputed_is_kept_as_evidence` and `delivery_after_cancelled_is_kept_as_evidence` → `Evidence`, status unchanged.
  - `portal_pickup_is_refused_with_a_driver`; `portal_deliver_requires_in_transit_and_no_driver`; `portal_deliver_bounds_text` (`received_by` of 201 chars → `Validation`).
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement**; spawn the consumer in `bootstrap.rs` like the other carrier consumers (`tokio::spawn`, log on error). A CAS conflict returns `Err` (retryable); refusals by state are `Evidence`/`Noop`, never `Err`.
- [ ] **Step 4: Run** `cargo test -p logisticos-carrier` → PASS.
- [ ] **Step 5: Commit** `feat(carrier): complete bookings from driver-app proof of pickup and delivery`.

---

### Task 8: Disputes and admin resolution (carrier)

**Files:**
- Modify: `services/carrier/src/application/services/marketplace.rs`, `services/carrier/src/api/http/mod.rs`, `services/carrier/src/api/http/admin_marketplace.rs`, `services/carrier/src/config.rs`

**Interfaces:**
- Produces:
  - `pub struct DisputeBookingInput { pub reason: String }`; `pub async fn dispute_booking(&self, booking_id: Uuid, tenant_id: Uuid, user_id: Uuid, input: DisputeBookingInput) -> AppResult<MarketplaceBooking>`; route `POST /v1/marketplace/bookings/:booking_id/dispute` (`MARKETPLACE_BOOK`; not the booker → `NotFound`, same as merchant cancel).
  - `pub struct ResolveDisputeInput { pub outcome: DisputeOutcome, pub resolution_notes: String }` (`outcome` deserializes from `"delivered"|"cancelled"`); `pub async fn resolve_dispute(&self, booking_id: Uuid, tenant_id: Uuid, admin_user_id: Uuid, input: ResolveDisputeInput) -> AppResult<MarketplaceBooking>`; route `POST /v1/marketplace/bookings/:booking_id/resolve-dispute` (`CARRIERS_MANAGE`, tenant-scoped; other tenant → `NotFound`).
  - `MarketplaceConfig { dispute_window_hours: i64 }` (default 48) passed via `MarketplaceService::with_dispute_window(hours)`.

- [ ] **Step 1: Write failing tests:**
  - `merchant_disputes_a_delivered_booking` (publishes disputed with reason; `carrier_email` filled from the carrier repo).
  - `dispute_by_another_user_is_not_found`; `dispute_reason_is_bounded` (empty and 1001 chars → `Validation`).
  - `admin_resolves_as_delivered` and `admin_resolves_as_cancelled_with_refund_due` (event `refund_due == true` only for cancelled; delivered outcome also publishes `booking.delivered`).
  - `resolve_requires_carriers_manage` (HTTP test via `test_support::app_state` with only `CARRIERS_READ` → 403).
  - `resolve_for_another_tenant_is_not_found`.
- [ ] **Step 2: Run** → FAIL.
- [ ] **Step 3: Implement** with `transition_booking` CAS; route `resolve-dispute` lives in `admin_marketplace.rs` next to the other admin routes.
- [ ] **Step 4: Run** `cargo test -p logisticos-carrier` and `cargo clippy -p logisticos-carrier --all-targets -- -W warnings` → PASS, no new warnings.
- [ ] **Step 5: Commit** `feat(carrier): merchant disputes and admin resolution for bookings`.

---

### Task 9: Engagement emails

**Files:**
- Modify: `services/engagement/src/application/services/event_consumer.rs`, `services/engagement/src/bootstrap.rs` (subscribe array)

**Interfaces:**
- Consumes: Task 1 topics and flattened payload field names (`merchant_email`, `carrier_email`, `awb`, `pickup_label`, `dropoff_label`, plus per-event fields).
- Produces mappings, all `channels: &["email"]`, priority `High` for disputed/dispute_resolved/cancelled, `Normal` otherwise:

| Topic const | template_id | Recipient field |
|---|---|---|
| `MARKETPLACE_BOOKING_REQUESTED` | `marketplace_booking_requested` | `carrier_email` |
| `MARKETPLACE_BOOKING_ACCEPTED` | `marketplace_booking_accepted` | `merchant_email` |
| `MARKETPLACE_BOOKING_REJECTED` | `marketplace_booking_rejected` | `merchant_email` |
| `MARKETPLACE_PICKUP_RECORDED` | `marketplace_pickup_recorded` | `merchant_email` |
| `MARKETPLACE_BOOKING_DELIVERED` | `marketplace_booking_delivered` | `merchant_email` |
| `MARKETPLACE_BOOKING_CANCELLED` | `marketplace_booking_cancelled` | `merchant_email` (skip when `reason == "merchant"`: the merchant did it) |
| `MARKETPLACE_BOOKING_DISPUTED` | `marketplace_booking_disputed` | `carrier_email` |
| `MARKETPLACE_BOOKING_DISPUTE_RESOLVED` | `marketplace_dispute_resolved` | `merchant_email` and `carrier_email` (two sends) |

- [ ] **Step 1: Write failing tests** in the file's `mod tests`: `each_marketplace_event_maps_to_an_email_template` (loop the 8 topics, assert template id and `channels == ["email"]`); `a_marketplace_event_without_the_recipient_email_is_skipped` (extract the recipient resolution into a pure `fn marketplace_recipients(event_type: &str, data: &serde_json::Value) -> Vec<String>` and test: missing `merchant_email` → empty; resolved → both addresses; cancelled with `reason:"merchant"` → empty).
- [ ] **Step 2: Run** engagement tests → FAIL.
- [ ] **Step 3: Implement** arms, recipient branch (audit UUID = `booking_id`), and template bodies. Copy (subjects exact; bodies use `{{awb}}`, `{{pickup_label}}`, `{{dropoff_label}}` and the event's own fields):
  - requested: "New truck booking {{awb}} needs your answer" · accepted: "Your truck booking {{awb}} was accepted" · rejected: "Your truck booking {{awb}} was declined" · pickup: "Cargo for {{awb}} has been collected" · delivered: "Truck booking {{awb}} delivered" (body says a dispute can be raised within 48 hours) · cancelled: "Truck booking {{awb}} was cancelled" (body states the reason in words: expired / payment failed / shipment already had a driver) · disputed: "Dispute raised on truck booking {{awb}}" (body includes `{{reason}}`) · resolved: "Dispute on truck booking {{awb}} resolved" (body includes outcome and `{{resolution_notes}}`).
- [ ] **Step 4: Run** engagement tests → PASS.
- [ ] **Step 5: Commit** `feat(engagement): email merchants and carriers about truck bookings`.

---

### Task 10: Partner portal

**Files:**
- Modify: `apps/partner-portal/src/lib/api/marketplace.ts`, `apps/partner-portal/src/app/(dashboard)/marketplace/page.tsx`, `apps/partner-portal/src/components/marketplace/PickupModal.tsx`
- Create: `apps/partner-portal/src/components/marketplace/AcceptBookingModal.tsx`, `apps/partner-portal/src/components/marketplace/DeliverModal.tsx`

**Interfaces:**
- Consumes: carrier routes from Tasks 6–7; driver list `GET ${DRIVER_OPS_URL}/v1/drivers` (as `drivers/page.tsx` does), filtered to `is_active`.
- Produces in `marketplace.ts`: `acceptBooking(id: string, driverId: string | null)`, `changeBookingDriver(id: string, driverId: string | null)`, `deliverBooking(id: string, input: { received_by?: string; notes?: string })`, `fetchCarrierDrivers(): Promise<CarrierDriver[]>`; `MarketplaceBooking` type gains `driver_id`, `dispatch_error`, `dispatched_at`, `dispatch_pending?`, `delivered_at`, `dispute_reason`, `dispute_outcome`.

- [ ] **Step 1: Write failing jest test** `src/lib/api/__tests__/marketplace.test.ts` (or the portal's existing test location): `acceptBooking` posts `{"driver_id": "<id>"}` and `{"driver_id": null}`; `deliverBooking` posts to `/deliver`.
- [ ] **Step 2: Run** `npm test` → FAIL.
- [ ] **Step 3: Implement** API fns, Accept modal (driver select + "Outside driver (not on the app)"), driver/badge display ("Dispatch pending" when accepted with driver and no `dispatched_at`; `dispatch_error` shown with a "Change driver" action reusing the modal), "Record pickup"/"Mark delivered" only when `driver_id` is null, dispute reason shown on disputed rows. Remove the inaccurate `shipment.picked_up` comment in `PickupModal.tsx`.
- [ ] **Step 4: Run** `npm run lint && npm run typecheck && npm test` → PASS.
- [ ] **Step 5: Commit** `feat(partner-portal): accept truck bookings with a driver and mark delivered`.

---

### Task 11: Merchant portal

**Files:**
- Modify: `apps/merchant-portal/src/lib/api/marketplace.ts`, `apps/merchant-portal/src/app/(dashboard)/marketplace/page.tsx`, `apps/merchant-portal/src/components/marketplace/ReceiptModal.tsx`
- Create: `apps/merchant-portal/src/components/marketplace/DisputeModal.tsx`

**Interfaces:**
- Produces: `disputeBooking(id: string, reason: string): Promise<MarketplaceBooking>`; `canDispute(b: MarketplaceBooking, now: Date, windowHours = 48): boolean` (in transit, or delivered with `now <= delivered_at + windowHours`, and no `dispute_reason`).

- [ ] **Step 1: Write failing jest tests** for `canDispute` (in transit → true; delivered 47h ago → true; 49h ago → false; already disputed → false) and `disputeBooking` request shape.
- [ ] **Step 2: Run** `npm test` → FAIL.
- [ ] **Step 3: Implement**; "Raise dispute" button uses `canDispute`; reason textarea limited to 1000 chars; booking creation shows the 409 codes as text: `ALREADY_DISPATCHED` → "This shipment already has a driver.", `ALREADY_BOOKED` → "This shipment is already booked on a truck.", `SHIPMENT_CANCELLED` → "This shipment was cancelled.", `NOT_IN_DISPATCH` → "This shipment isn't ready to book yet. Try again in a minute."; ReceiptModal shows delivered time, dispute reason and outcome.
- [ ] **Step 4: Run** `npm run lint && npm run typecheck && npm test` → PASS.
- [ ] **Step 5: Commit** `feat(merchant-portal): dispute truck bookings`.

---

### Task 12: Admin portal

**Files:**
- Modify: `apps/admin-portal/src/lib/api/marketplace.ts`, `apps/admin-portal/src/app/(dashboard)/marketplace/page.tsx` (`DisputeResolutionModal`)

**Interfaces:**
- Produces: `resolveBookingDispute(id: string, outcome: "delivered" | "cancelled", resolutionNotes: string): Promise<MarketplaceBooking>` (POST `/v1/marketplace/bookings/${id}/resolve-dispute`).

- [ ] **Step 1: Write failing jest test** for `resolveBookingDispute` request body `{ outcome, resolution_notes }`.
- [ ] **Step 2: Run** `npm test` → FAIL.
- [ ] **Step 3: Implement**; the modal gets a required outcome choice (Delivered / Cancelled — "refund handled separately"), notes 1..2000 chars, and calls the new fn instead of the inline `authFetch`.
- [ ] **Step 4: Run** `npm run lint && npm run typecheck && npm test` → PASS.
- [ ] **Step 5: Commit** `feat(admin-portal): resolve truck booking disputes with an outcome`.

---

### Task 13: Branch verification and rollout runbook

**Files:**
- Create: `docs/runbooks/marketplace-booking-completion-rollout.md`

- [ ] **Step 1: Run the full gates** and paste the tail of each output in the task report:
  `cargo test -p logisticos-events -p logisticos-dispatch -p logisticos-carrier -p <engagement pkg>`; the CI clippy command from `.github/workflows/ci-rust-quickcheck.yml` scoped to those packages; `npm run lint && npm run typecheck && npm test` in each of the three portals.
- [ ] **Step 2: Grep checks** (Git Bash, `export MSYS_NO_PATHCONV=1`): no `unwrap()`/`expect(` added outside `#[cfg(test)]` in the diff (`git diff origin/master -- services libs | grep '^+' | grep -E 'unwrap\(\)|expect\('`) — review each hit; every new `/v1/internal/marketplace` route is inside `internal::protect`.
- [ ] **Step 2b: Delivery PIN finding.** Read how pod's POD submit obtains the delivery PIN (`otp_repo.find_active_by_shipment`, `PinRequirement`) and how order-intake issues it; state in the runbook whether a marketplace shipment gets a PIN or is waived on photo evidence, and whether `RefuseNotIssued` could block a truck delivery.
- [ ] **Step 3: Write the runbook** with spec §5.11 order: create topics (`scripts/create-kafka-topics.sh`, then `scripts/check-kafka-partitions.sh`); set `SERVICES__DISPATCH_URL` on carrier; deploy dispatch → carrier → engagement → portals; trigger a full image build after the final merge (`gh workflow run build-images.yml --ref master -f build_all=true`) because back-to-back merges cancel queued builds; the smoke test from spec §5.11 step 4 as a checklist; rollback = previous images (migrations are additive except the two CHECK constraints, safe with 0 bookings).
- [ ] **Step 4: Commit** `docs(runbooks): marketplace booking completion rollout`.
