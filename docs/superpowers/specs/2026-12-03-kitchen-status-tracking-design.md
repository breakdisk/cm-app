# Kitchen status on customer tracking — design

**Date:** 2026-12-03
**Status:** approved in conversation (approach A, generic refusal message); written up for planning
**Services/apps:** `services/omnideliv`, `apps/omnideliv-app`, `apps/landing` (`/t/[token]`)

## Why

A restaurant's work on an order is invisible to the person waiting for it.

- **Home delivery (OmniDeliv app, `app/track/[id].tsx`):** the screen tracks the
  courier only. A kitchen accepting, promising "ready in 20 min", finishing, or
  refusing never reaches the customer. Until a courier claims the order they
  read "Finding you a courier", even if the kitchen refused 10 minutes ago.
- **Table (QR web page, `apps/landing/src/app/t/[token]/page.tsx`):** after
  checkout the page shows a fixed "Order sent to the kitchen" screen and never
  updates. Refreshing loses even that, because the placed order lives only in
  React state.

The data already exists. `omnideliv.order_vendor_legs` (entity `VendorLeg`)
records each restaurant's part of the order: `status`, `accepted_at`,
`ready_in_minutes` (the store's promise), `ready_at` (when it was actually
marked ready), `picked_up_at` and `rejected_reason`. The tracking response
(`services/omnideliv/src/api/http/tracking.rs`, `GET /v1/omnideliv/orders/:id/track`)
simply does not include it.

## Goals

1. The tracking response carries one kitchen-status entry per restaurant in the
   order.
2. The app's track screen shows, for each restaurant: waiting for the
   restaurant / accepted, ready in about N min (with a ready-by time) /
   ready / collected / refused.
3. The table page keeps tracking after checkout: each stall's status, updated
   by polling, surviving a page refresh, for every order placed in that table
   session.
4. A refusal shows a generic, customer-safe message. The staff-typed reason is
   never sent to customers.

## Non-goals

- Push notifications, SMS or WhatsApp to the customer about kitchen status.
- Changing the vendor console or the leg state machine.
- A structured or customer-facing refusal reason. That was option 3 and was
  not chosen.
- Tracking a table order after its table session expires (default 120 min,
  `TABLE_SESSION_MINS`).
- Courier-side changes, the map or the ETA.

## Anti-goals (failure even if it "works")

- **Leaking `rejected_reason`** to any customer or diner client. It was written
  for ops.
- **Showing a guessed time as a promise.** Only the store's own
  `ready_in_minutes` produces a ready-by time. Never fall back to the static
  `vendors.prep_time_minutes`.
- **A frozen screen that looks live.** If polling fails or the session ends,
  say so; don't keep rendering the last state as if it were current.
- **Widening the diner principal.** No new gateway allowlist entries:
  `diner_may_reach` already allows `GET /v1/omnideliv/orders` and
  `GET /v1/omnideliv/orders/:id/track`.

## Approaches considered

- **A. Extend the existing tracking response with a per-restaurant `kitchen`
  list. CHOSEN.** One server change feeds both clients. Both already poll (or
  can poll) this endpoint. No security surface changes. The reason is never
  serialised, so it can't leak.
- B. Write kitchen events into the telemetry timeline and have clients render
  them. Rejected: a promised ready time is a changing value, not an event;
  clients would have to replay events to derive current state; and the
  timeline feeds SLA reporting, which shouldn't carry promises.
- C. A separate kitchen-status endpoint. Rejected: two polls instead of one, a
  new route to open to diners, and a second response shape to keep in step,
  for nothing over A.

## Decided design

### Server: `services/omnideliv`

1. **`rejected_reason` is not loaded.** Nothing here needs it, so `VendorLeg`
   is unchanged. The no-leak test asserts on the serialised response shape:
   no `rejected_reason` / `reason` key.
2. **`TrackResponse` gains `kitchen: Vec<KitchenView>`**, one per leg, in leg
   order:

   ```rust
   pub struct KitchenView {
       pub vendor_name:       String,          // "" -> client shows "Restaurant"
       pub status:            &'static str,    // customer-facing, see mapping
       pub accepted_at:       Option<DateTime<Utc>>,
       pub ready_in_minutes:  Option<i32>,
       pub expected_ready_at: Option<DateTime<Utc>>, // accepted_at + ready_in_minutes
       pub ready_at:          Option<DateTime<Utc>>, // actual
       pub goods_subtotal_cents: i64,         // this stall's share; for the table bill
   }
   ```

   **Status mapping** (from `LegStatus`; a pure function with unit tests):

   | `LegStatus` | `kitchen.status` |
   |---|---|
   | `Pending` | `waiting` |
   | `Accepted`, `Preparing` | `preparing` |
   | `Ready` | `ready` |
   | `PickedUp` | `collected` |
   | `Served` | `served` |
   | `Settled` | `served` for dine-in, `collected` for delivery (settled is a money state, not a kitchen state) |
   | `Rejected` | `refused` |
   | `Failed` | `problem` |

   `Failed` is an **operator** action reachable from any live status, including
   after pickup or service (`leg_repo::predecessors_of`). It is not a kitchen
   refusal, so it gets its own customer status and wording.

   `expected_ready_at` is only set when both `accepted_at` and
   `ready_in_minutes` are present, and is dropped once the status is past
   `preparing`.
3. **The vendor name lookup is shared** with the existing `stops` code (one
   `find_by_ids` call). A vendor lookup failure degrades to an empty name,
   never a failed response, matching how `stops` degrades today.
4. **Tests:** unit tests for the mapping and `expected_ready_at`, and an
   assertion that the serialised `TrackResponse` contains no
   `rejected_reason` key (and no reason text) for a refused leg.

### App: `apps/omnideliv-app`

1. `src/api/tracking.ts`: add `KitchenView` and `kitchen: KitchenView[]` to
   `TrackResponse`. Also add the missing `"failed"` to the `status` union (the
   server's `OrderStatus` has `Failed`; it's missing today).
2. `app/track/[id].tsx`: a **Kitchen** section shown while the order is
   `placed` / `awaiting_courier` / `collecting`, one row per restaurant:
   - `waiting`: "Waiting for {name} to accept"
   - `preparing`: "{name} is preparing it · ready about {h:mm}" (time from
     `expected_ready_at`; omit the time if absent)
   - `ready`: "Ready at {name}"
   - `collected`: "Collected from {name}"
   - `refused`: "{name} couldn't take this part of your order"
   - `problem`: "There was a problem with {name}'s part of your order. We'll be in touch."
   For a single-restaurant order, the headline sub-line also reflects the
   kitchen: e.g. "The restaurant is preparing your order" instead of "Finding
   you a courier" while no courier has claimed it.
   The section is also shown on `cancelled` / `failed` orders whenever any
   stall is `refused` or `problem`, so the customer can see which part went
   wrong. *(My call, from the builder check.)*
3. The existing poll schedule (`pollIntervalMs`) is unchanged.

### Table page: `apps/landing/src/app/t/[token]/page.tsx`

1. **After checkout**, the page switches to a tracking view instead of the
   static "Order sent to the kitchen" screen.
2. **Source of truth is the server, not the browser.** On load, with a live
   cached table session, the page calls `GET /v1/omnideliv/orders` (the
   diner's token identifies the table session, so this lists exactly this
   session's orders). If the session has any orders, it opens the tracking
   view. This is what makes a refresh safe. No order id needs to be stored.
   Verified: `Claims::for_table_session` sets `user_id = session_id`, and the
   basket (whose `customer_id` the order inherits) is created with
   `claims.user_id` (`baskets.rs`). Each phone's scan opens its own session, so
   diners at one table do not see each other's orders.
   **"Finished" is derived from stall statuses, never order status.** A
   dine-in order stays `placed` for its whole life: `Delivered` needs a
   courier, and only an online all-refused order is ever cancelled (by
   `table_settlement`). An order is finished when every stall is `served`,
   `refused` or `problem`.
   **Loading:** one `GET /orders`, then one `track` call per *unfinished*
   order. The session cap (8 sessions/table, 120 min) keeps this small, so no
   `kitchen` field is added to the list item.
3. **Tracking view:** each order in the session, newest first. For each,
   each stall's status, using the same wording as the app (with "Served" for
   `served`).
   **Bill (decided: reduced amount).** For a pay-at-table (COD) order, "Pay
   staff ₱X" shows `grand_total_cents` minus the `goods_subtotal_cents` of
   every `refused` stall. Each refused stall gets a line: "{name} couldn't
   take its part, so it's not on your bill." This matches settlement, which
   records money only for served stalls (`table_settlement`, `cash_held`).
   A `problem` stall is *not* deducted (ops may act after it was served); it
   shows "Staff will sort out {name}'s part of your bill." *(My call.)*
   Online-paid table orders show no "pay staff" line (online is currently off).
   The amount is computed in one pure, unit-tested function.
   Polls `GET .../orders/:id/track` every 10 s for each unfinished order.
   It stops when every order is finished.
4. **"Order more"** button returns to the menu with a fresh basket. *My call:*
   the tracking view would otherwise be a dead end for a second round of
   drinks, and the session already allows more orders.
5. **Session end / errors:**
   - On 401 or session-ended, show the last known state labelled
     "Updates stopped. Ask a member of staff", and stop polling.
   - On a network error, keep polling with backoff and show a quiet
     "Reconnecting…" note. Never silently freeze.
6. **Online-paid table orders:** they return from the hosted checkout to the
   same page; rule 2 then finds the order. Online payment is currently off
   (`online_payment_enabled`), so this path is not testable live.

## Constraints

- Tenant and customer scoping of `track` is unchanged (`customer_id ==
  claims.user_id`, NotFound otherwise).
- No new Kafka events, migrations, dependencies or gateway changes.
- Server stays `cargo clippy --workspace --all-targets --all-features -- -D warnings`
  clean. Frontends: `tsc --noEmit` and eslint clean (an eslint *error* skips
  the frontend CI job's later stages).
- Mobile-first: the table page is used on phones at 360 dp.
- i18n: strings go through whatever each app already uses; no new framework.

## Verification expected

- Server unit tests (mapping, ready-by, no-reason serialisation).
- App: the track screen rendered against a response with mixed stall states
  (Jest if a harness exists for that screen, otherwise an emulator check).
- Table page: a browser run against a local omnideliv with a seeded venue,
  table and order, driving stall states from the vendor console API: refresh
  mid-order, a refusal, session expiry.
- Production: deploy omnideliv, then confirm `kitchen` appears in a real
  track response.

## Left to the builder

- Exact visual styling within each app's existing design tokens.
- Component split and file layout.
- Whether to share the status-wording table between the app and the web page.
  They're separate apps with no shared package, so a copy is acceptable.
