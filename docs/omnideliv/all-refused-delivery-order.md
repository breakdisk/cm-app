# OmniDeliv: a delivery order every restaurant refused

Status: **decided 2026-12-03: the owner picked option A.** Implemented on `fix/omnideliv/all-refused-delivery`; see "What was built" at the end.

## What happens today (traced 2026-12-03)

Dine-in already handles this case. `TableSettlementService` (`services/omnideliv/src/application/services/table_settlement.rs`) runs once every stall has answered: if all of them refused, it voids the hold and cancels the order (`TablePayment::VoidAll`). `settle()` returns straight away for any order that isn't dine-in, so **delivery has no equivalent**. Nothing anywhere reacts to "every leg rejected" on a delivery order:

| Order | What happens after the last refusal |
|---|---|
| **Online, `Authorized`** | The courier offer made at authorization stays live. If a courier claims it, `courier_consumer.rs` (`Assigned` arm) **captures the full basket** (`capture(intent_id, None)`), even though nothing is being cooked. The order then waits for collections that never come. If no courier claims within `online_no_courier_timeout_mins`, `RecoveryService::handle_online` voids and cancels it, but the reason it gives is "no courier accepted", not "the restaurants refused". |
| **COD** | The courier offer stays live, and a courier can claim it and drive to restaurants that refused. The recovery sweep re-offers it at 2–5 min, then escalates to ops (`order.escalated`) at 5 min. It is **never cancelled** automatically. |
| **Either** | `status` stays `placed`. The customer sees "have ₱X cash ready" or "on the way" (the client fix on this branch hides both). |

The online path is a money bug: a customer can be charged in full for food nobody is making. It is only refunded if ops later cancels the order (`order_resolution.rs` refuses `Captured` while a courier holds it, so this goes through field-ops `resolution=failed`).

`CourierDispatch` has `offer` and nothing to withdraw an offer, so every option except D needs a way to tell field-ops the job is gone.

## Options

**A. Delivery barrier, all-refused only (recommended).** Generalise `decide_table_payment` into a fulfilment-aware decision. For a delivery order whose legs have all resolved with `accepted == 0`:
- Online `Authorized`: void and cancel (the same as `VoidAll`).
- COD / `Pending`: cancel.
- In both cases publish `order.cancelled` with a customer-safe reason ("The restaurant couldn't take your order"), never `rejected_reason`, and withdraw the courier offer (a new `CourierDispatch::withdraw`; field-ops needs an endpoint or an `order.cancelled` consumer).
- It hooks into the same two triggers as dine-in: the vendor-action fast path in `vendor_orders.rs` (the `Rejected` arm already spawns `settle`) and a sweep.
- The capture-on-claim path must also refuse to capture once every leg is refused. A claim that lands between the last refusal and the cancel is a race, and the guard closes it.

Mixed (some accepted, some refused) is unchanged: today's full capture on claim stays. Partial capture for delivery is a separate decision, behind the same unverified NI below-authorization capture that gates `DINE_IN_PARTIAL_CAPTURE_ENABLED`.

**B. Option A plus partial capture for mixed delivery baskets.** Capture the accepted subtotal plus delivery fee plus tip when a courier claims. This is blocked on the same NI verification as dine-in, so it can't ship before that.

**C. Cancel online only, escalate COD.** Void and cancel online orders (the money bug). Leave COD to the existing 5-minute ops escalation, adding the reason "all restaurants refused" to the `order.escalated` payload. Less code. COD customers still wait for a human, and a courier can still claim a dead COD job.

**D. Client-only (what this branch does) plus ops escalation.** No automatic cancel. The app stops asking for cash and stops saying "on the way", and ops cancels by hand through `POST /v1/omnideliv/admin/orders/:id/cancel`. This leaves the online capture-on-claim bug open, so **it is not acceptable on its own.**

## Recommendation

A. It closes the money bug, it mirrors a rule the platform already applies to tables (ADR-0017 §"all declined → void and cancel"), and it changes nothing for mixed baskets. The capture-on-claim guard is the part that must not slip, even if offer withdrawal lands later.

## What was built (option A)

- `services/omnideliv/src/application/services/refused_delivery.rs` holds the pure `decide_refused_delivery` (`Cancel` for COD, `VoidAndCancel` for online `authorized`, `Nothing` for everything else) and `resolve`. `resolve` voids first, then makes a guarded `cancel_refused_delivery` write, then withdraws the courier offers, publishes `order.cancelled` (reason `every_restaurant_refused`, never what a vendor typed) and appends `payment.voided` / `order.cancelled` to the timeline. Only the call that actually moved the row publishes anything.
- It runs from three places:
  - the vendor reject route (fast path, spawned);
  - `RecoveryService::sweep`, which now runs it first so a refused order is cancelled rather than re-offered or escalated;
  - the courier `Assigned` consumer. A claim on a refused order captures nothing, voids, cancels and logs for ops. A claim on an already-cancelled order is acknowledged without capturing.
- In field-ops, `POST /v1/field-ops/assignments/withdraw` (permission `field-ops:withdraw-offers`, granted to the omnideliv service token) expires the job's `offered` rows. Claimed rows are untouched.
- In the app, the headline on a cancelled order explains the refusal, and the receipt says "Hold released. You weren't charged." for a voided hold.

### Not covered

- **A courier who already claimed the job keeps it.** Field-ops has no way to recall a claimed assignment. The claim path logs an error for ops to tell the courier, and no money moves. Recalling a claimed job needs a new assignment status and courier-app UI.
- **Mixed baskets** still capture in full on claim (option B, blocked on NI partial capture).
- **Not run against live Kafka, NI or field-ops.** Unit tests only.
