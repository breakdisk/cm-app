# Kitchen Status on Customer Tracking — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Customers see each restaurant's kitchen status (waiting / preparing + ready-by / ready / collected / served / refused / problem). This covers the OmniDeliv app's track screen and the QR table page, which also keeps tracking after checkout and shows a reduced bill when a stall refuses.

**Architecture:** One server change adds a `kitchen` list to the existing `GET /v1/omnideliv/orders/:id/track` response. The app and the table page each read it with their existing poll pattern. Pure logic (status wording, "finished", bill) lives in small unit-tested modules next to each client. Screens only render.

**Tech Stack:** Rust/axum (`services/omnideliv`), Expo/React Native + jest-expo (`apps/omnideliv-app`), Next.js 14 (`apps/landing`).

**Spec:** `docs/superpowers/specs/2026-12-03-kitchen-status-tracking-design.md`. Read it before any task.

**Worktree / branch:** `D:\LogisticOS\.worktrees\kitchen-status`, `feat/omnideliv/kitchen-status-tracking`.

## Global Constraints

- `rejected_reason` (or any reason text) must never appear in any response or UI. `VendorLeg` is not changed to load it.
- A ready-by time only comes from the store's `ready_in_minutes`. Never use `vendors.prep_time_minutes`.
- No new migrations, Kafka events, dependencies, or gateway/allowlist changes.
- Rust gate: `cargo clippy --workspace --all-targets --all-features -- -D warnings`. Build with `CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=C:/cargo-target-logisticos SQLX_OFFLINE=true`. rdkafka-sys needs cmake on PATH: `/c/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin`. The crate is `logisticos-omnideliv`.
- Frontend gate per app: `tsc --noEmit` **and** eslint with zero errors (an eslint error, e.g. an unescaped `'` in JSX, skips later CI stages). Delete `tsconfig.tsbuildinfo` before `tsc` if present.
- Customer-facing copy, verbatim (`{name}` = vendor name, or "Restaurant" if empty):
  - waiting: `Waiting for {name} to accept`
  - preparing: `{name} is preparing it · ready about {h:mm}` (drop ` · ready about …` when `expected_ready_at` is null)
  - ready: `Ready at {name}`
  - collected: `Collected from {name}`
  - served: `Served by {name}`
  - refused: `{name} couldn't take this part of your order`
  - problem: `There was a problem with {name}'s part of your order. We'll be in touch.`
  - table bill, refused stall: `{name} couldn't take its part, so it's not on your bill.`
  - table bill, problem stall: `Staff will sort out {name}'s part of your bill.`
  - table session over: `Updates stopped. Ask a member of staff.`
- Mobile-first: the table page must work at 360 px wide.

## Review Focus

1. **A refused stall leaking its reason.** A staff reason like "customer rude" must never reach JSON or the screen. Pinned by Task 1's serialisation test.
2. **A table page refreshed mid-order.** It must come back to the tracking view with current statuses, not the menu or a blank screen. Pinned by Task 3's browser check, step "refresh".
3. **A table order where every stall is served or refused, but order status is still `placed`.** It must read as finished, and polling must stop. Pinned by Task 3's `isFinished` cases.
4. **An expired table session while tracking.** The last state stays on screen with "Updates stopped…" and polling stops. No error screen, no infinite 401 loop. Pinned by Task 3's browser check, step "expiry".
5. **The bill when a refused stall had the larger share.** The amount must never go negative, and a `problem` stall is not deducted. Pinned by Task 3's `billCents` cases.

---

### Task 1: Server — `kitchen` on the tracking response

**Files:**
- Modify: `services/omnideliv/src/api/http/tracking.rs` (types near `StopView`; build in `track`; tests in the existing `mod tests`)

**Interfaces:**
- Produces (JSON, consumed by Tasks 2 and 3), a new field on `TrackResponse`:
  ```
  kitchen: Array<{
    vendor_name: string,            // "" if the vendor lookup failed
    status: "waiting"|"preparing"|"ready"|"collected"|"served"|"refused"|"problem",
    accepted_at: string|null,       // RFC 3339
    ready_in_minutes: number|null,
    expected_ready_at: string|null, // accepted_at + ready_in_minutes, only while "preparing"
    ready_at: string|null,          // actual, when marked ready
    goods_subtotal_cents: number
  }>                                // one per leg, in order.legs order
  ```
- Rust: `pub struct KitchenView` (Serialize), `fn kitchen_status(s: LegStatus, f: Fulfilment) -> &'static str`, `fn expected_ready_at(status: &str, accepted_at: Option<DateTime<Utc>>, ready_in_minutes: Option<i32>) -> Option<DateTime<Utc>>`.

- [ ] **Step 1: Write the failing tests** in `mod tests`:
  - `kitchen_status_maps_every_leg_status`: Pending→"waiting"; Accepted and Preparing→"preparing"; Ready→"ready"; PickedUp→"collected"; Served→"served"; Settled→"served" for `Fulfilment::DineIn` and "collected" for `Fulfilment::Delivery`; Rejected→"refused"; Failed→"problem". Iterate `LegStatus::ALL` so a new variant fails to compile or fails the test.
  - `expected_ready_at_is_accept_plus_promise_only_while_preparing`: accepted 12:00 + 20 → 12:20 for "preparing"; `None` for "ready" with the same inputs; `None` when either input is `None`.
  - `a_refused_leg_serialises_no_reason`: serialise a `KitchenView` with status "refused" via `serde_json::to_value`. Assert the object's keys are exactly the 7 above, and none contains "reason".
- [ ] **Step 2:** Run `cargo test -p logisticos-omnideliv --lib tracking` (with the env from Global Constraints). Expect a compile failure because the items are undefined.
- [ ] **Step 3: Implement.** Add `KitchenView`, the two pure fns, and `pub kitchen: Vec<KitchenView>` on `TrackResponse`. In `track`, build it from `order.legs` and reuse the `vendors` already fetched for `stops`. A missing vendor gives `vendor_name: ""` and the leg still appears (unlike `stops`, which skips it). Pass `order.fulfilment` to `kitchen_status`. Check the `Order` field name and the `LegStatus`/`Fulfilment` imports from `crate::domain::entities`.
- [ ] **Step 4:** Re-run the tests and expect them to pass. Then run the clippy gate from Global Constraints and expect it clean.
- [ ] **Step 5: Commit** `feat(omnideliv): kitchen status per restaurant on the track response`.

---

### Task 2: OmniDeliv app — Kitchen section on the track screen

Independent of Task 3. Needs only Task 1's JSON contract, so it can run in parallel with Task 1.

**Files:**
- Modify: `apps/omnideliv-app/src/api/tracking.ts` (types)
- Create: `apps/omnideliv-app/src/components/kitchen.ts` (pure wording/visibility)
- Create: `apps/omnideliv-app/src/components/__tests__/kitchen.test.ts`
- Create: `apps/omnideliv-app/src/components/KitchenSection.tsx`
- Modify: `apps/omnideliv-app/app/track/[id].tsx`

**Interfaces:**
- Consumes: Task 1 JSON.
- Produces (app-internal): `export type KitchenStatus`, `export interface KitchenView` and `kitchen: KitchenView[]` on `TrackResponse`, and `"failed"` added to `TrackResponse["status"]`. `pollIntervalMs` must treat `"failed"` as terminal (`null`). In `kitchen.ts`:
  - `kitchenLine(k: KitchenView, fmtTime: (iso: string) => string): string`, copy from Global Constraints.
  - `showKitchen(status: TrackResponse["status"], kitchen: KitchenView[]): boolean`. True for placed / awaiting_courier / collecting. Also true for cancelled / failed when any stall is refused or problem. Otherwise false, including for an empty list.
  - `headlineSub(status, kitchen): string | null`. Only for a single-stall order in placed / awaiting_courier: waiting → `Waiting for the restaurant to accept`, preparing → `The restaurant is preparing your order`, ready → `Your order is ready. Finding you a courier`. Otherwise `null`, so the screen keeps its existing `SAY[status].sub`.

- [ ] **Step 1: Write failing tests** in `kitchen.test.ts`. Cover every copy line, including the empty-name fallback "Restaurant" and preparing with and without `expected_ready_at` (pass a fixed `fmtTime` like `() => "12:20"`). Cover the `showKitchen` truth table: collecting = true, delivering = false, cancelled + refused = true, cancelled + all served = false, [] = false. Cover `headlineSub` for single-stall preparing, multi-stall preparing (null), and delivering (null). Add `pollIntervalMs("failed") === null` to the existing `src/api/__tests__/tracking.test.ts`.
- [ ] **Step 2:** In `apps/omnideliv-app`, run `npx jest src/components/__tests__/kitchen.test.ts src/api/__tests__/tracking.test.ts`. Expect FAIL.
- [ ] **Step 3: Implement** the types, `kitchen.ts`, and `KitchenSection.tsx`: one row per stall with a status dot coloured from the existing `theme` (cyan preparing, amber waiting, green ready/collected/served, red refused/problem). Format times with `toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })`. In `[id].tsx`, render `<KitchenSection>` above the timeline when `showKitchen(...)`. Use `headlineSub(...) ?? SAY[status].sub` for the sub-line. Add a `SAY` entry for `failed` ("Order failed", "Something went wrong with this order. We'll be in touch.", red), because the union now requires one.
- [ ] **Step 4:** Run `npx jest`, `npm run typecheck` and `npm run lint` in `apps/omnideliv-app`. Expect all to pass with zero errors.
- [ ] **Step 5: Commit** `feat(omnideliv-app): show each restaurant's kitchen status while tracking`.

---

### Task 3: Table page — keep tracking after ordering

Independent of Task 2. Needs only Task 1's JSON contract.

**Files:**
- Create: `apps/landing/src/lib/table-tracking.ts` (types and pure logic; landing has no test runner, so keep all logic here and keep it pure)
- Modify: `apps/landing/src/app/t/[token]/page.tsx`

**Interfaces:**
- Consumes: Task 1 JSON. `GET /v1/omnideliv/orders` returns `OrderListItem[]`: read `order_id` and `status` from `services/omnideliv/src/api/http/tracking.rs` (`OrderListItem`). Also `GET /v1/omnideliv/orders/:id/track`. Both use the existing `call<T>()` helper in the page, which already clears the cached session on a session-ended 401.
- Produces, in `table-tracking.ts`:
  - `export interface KitchenView` (as Task 1), and `export interface TableTrack { order_id; grand_total_cents; payment_method: "cod"|"online"; kitchen: KitchenView[] }`
  - `isFinished(kitchen: KitchenView[]): boolean`: true iff non-empty and every stall is served, refused or problem.
  - `billCents(t: TableTrack): number`: `grand_total_cents` minus the sum of `goods_subtotal_cents` over **refused** stalls only, floored at 0.
  - `kitchenLine(k, fmtTime)`: same copy as Global Constraints.
  - `billNotes(t: TableTrack): string[]`: the refused/problem bill lines from Global Constraints, in leg order.

- [ ] **Step 1: Write `table-tracking.ts`** with the signatures above. Put a `/* Cases: … */` comment block listing the cases the browser check exercises: `isFinished([])` is false; all served is true; served + refused is true; served + preparing is false. `billCents`: no refusal gives the total; one refused 300 of 1000 gives 700; refused 1200 of 1000 gives 0; a problem stall gives the full total.
- [ ] **Step 2: Rework the page.**
  - (a) Once a session is live (cached or freshly scanned), call `GET /v1/omnideliv/orders`. If it returns any orders, show the tracking view, newest first.
  - (b) After a successful COD checkout, show the tracking view instead of the static "Order sent to the kitchen" screen. Keep that heading as the first line for the newest order.
  - (c) Every 10 s, call `track` for each order that isn't `isFinished`. Stop when all are finished.
  - (d) For each order, show stall rows (`kitchenLine`). For COD, show `Pay staff {money(billCents(t))}` plus `billNotes(t)`. For online, show no pay line.
  - (e) Add an "Order more" button that returns to the menu with a new basket (use the existing basket-creation path).
  - (f) When `call()` throws its session-ended error, keep the last state, show `Updates stopped. Ask a member of staff.`, and stop polling.
  - (g) On a network error, show a small "Reconnecting…" note and retry at 10 s → 20 s → 30 s (cap 30 s). Clear the note on success.
- [ ] **Step 3:** In `apps/landing`, run `npx tsc --noEmit` and `npx next lint`. Expect zero errors.
- [ ] **Step 4: Commit** `feat(landing): table page keeps tracking kitchen status after ordering`.

---

### Task 4: End-to-end verification (orchestrator, after Tasks 1–3)

**Files:** none committed (harness lives in the session scratchpad).

- [ ] **Step 1:** Stand up a disposable Postgres (`postgis/postgis:16-3.4` on port 55432). Apply `services/omnideliv/migrations/*.sql` in order. Boot the omnideliv binary with `DATABASE__URL`, `AUTH__JWT_SECRET=<test>`, `CLAUDE_API_KEY=x`. Kafka is absent, which degrades to Noop. Put a ~40-line CORS shim in front, because omnideliv has no CORS layer by design. Seed a tenant venue (open all week), one table, two active vendors linked to it, and catalog items.
- [ ] **Step 2:** Run the landing dev server with `NEXT_PUBLIC_*` API base pointed at the shim. Open `/t/<token>` in the browser pane at 360×800. Place a COD order with items from both vendors.
- [ ] **Step 3:** Drive the legs with the vendor-order API, using a minted vendor JWT for each vendor. Accept stall A with 20 min, then check the page shows "preparing · ready about …". **Refresh** and confirm the tracking view returns. Reject stall B and confirm the bill drops by B's subtotal and B's note appears. Mark A ready, then served, and confirm polling stops (no further `track` requests in the network log).
- [ ] **Step 4: Expiry.** Expire the session row (`UPDATE … SET expires_at = now()`), then trigger a poll. Expect the last state with "Updates stopped. Ask a member of staff." and no request loop.
- [ ] **Step 5:** `curl` the track endpoint for a delivery order with a rejected leg that has a reason set. `grep -c reason` on the body must be 0.
- [ ] **Step 6:** Screenshots at 360 and 411 px wide for the PR. The app screen is covered by Task 2's tests plus, if an emulator is up, a manual look. Otherwise say so in the PR.
- [ ] **Step 7:** Whole-branch review, then push and open the PR against `master`.
