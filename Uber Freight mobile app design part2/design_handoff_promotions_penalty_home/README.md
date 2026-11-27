# Handoff: marketing & promotions, penalty policy, whole-home moving

## Overview

A **delta handoff** covering everything added since `design_handoff_mobile_apps/`,
which documented the base consumer and driver apps. None of the three areas below
appear in that document.

| Part | What it is | Where |
| --- | --- | --- |
| **A** | **Whole-home moving** — property intake, room-by-room inventory in four capture modes, door-to-door route, quote, survey and crew scheduling, confirmation | Consumer |
| **B** | **Prompt intent routing** — the prompt box recognises a whole-home relocation and routes it into Part A instead of pricing it as a single load | Consumer |
| **C** | **Penalty policy** — customer cancellation fee tiers, and mover decline / drop / no-show consequences with a waiting grace clock | Consumer + driver |
| **D** | **Marketing & promotions** — loyalty tiers, promo codes and the redemption window, offer feed, referrals, corporate rate, campaign inbox, discount stacking and ceilings | Consumer |

Read the earlier README first for the design language, device frames, navigation
model and the base screen-to-endpoint table. This document only covers what is
new, and what the backend has to grow to support it.

## About the design files

The files in `design/` are **design references written in HTML** — prototypes of
look and behaviour, not production code. Recreate them in each app's existing
environment:

- **Consumer app** — React Native / Expo, `apps/customer-app/src/screens/`
- **Driver app** — Android / Kotlin + Compose, `apps/driver-app-android/feature/`

`support.js` must sit beside the `.dc.html` files to open them in a browser.
`screenshots/` holds a still of every screen described below.

## Fidelity

**High fidelity.** Colours, type, spacing and interaction behaviour are final.
The **money and the thresholds are not** — every rate in this document is a
placeholder pending a real rate card. See *Rates to confirm*; do not ship these
numbers without sign-off.

---

# Part A — Whole-home moving

Entered two ways: the "Moving a whole home" tile on Home, or the prompt box
(Part B). Six screens.

## A1 · Property and route (`homeset`)

Screenshot `04-consumer.png`. Heading "The home, then the inventory."

- **Route** — a from/to card with the routed distance, then three saved route
  options (Within the city 18.4 km, Across the metro 27.9 km, Intercity 148.6 km).
  The route is part of intake because a home move is priced door to door and
  every load is a round trip over it. The saved-address pairs stand in for a
  geocoder.
- **Property type** — `Apartment`, `Villa`, `Offices` as pills. Type decides which
  size list applies and whether a survey is compulsory.
- **Property size** — apartment: Studio → 5 bedroom +; villa: Studio → 6 bedroom +;
  offices: Up to 10 desks / 10 to 30 / 30 to 75 / Whole floor.
- **Floor at pick-up** and **floor at drop-off** — Ground → 5th +, each with a
  "working lift" toggle. No lift above the second floor adds a helper.
- **Long carry** toggle — over 40 m from door to loading point.
- **Survey panel** — states whether an attended survey is required.

**Survey rule.** A survey is required unless the property is an **apartment** of
studio or one bedroom. Below that the customer declares the inventory themselves.
The fee is charged up front and credited back on the quote.

**Fleet rule.** One vehicle class for every home move — the 3-ton box truck
(18 m³, 85% usable, 3,000 kg payload, $220 per trip). Sizing is a count of trucks
and trips, never a choice of vehicle.

## A2 · Rooms (`rooms`)

Screenshot `03-consumer.png`. A running total (volume, item count, weight),
the load count, and the scope line `type · size · km door to door`.

Room list for homes: Living room, Kitchen & dining, Master bedroom, Bedroom 1,
Bedroom 2, Maid's room, Garage, Basement, Storage.
For offices: Reception, Open plan floor, Meeting rooms, Executive offices,
Server room, Pantry, Filing and archive, Storage.

Each row shows items and volume with a fill bar. The primary button reads
**DECLARE TO CONTINUE** until the customer declares, then **PRICE THE MOVE**.

## A3 · One room (`room`)

Screenshots `05-consumer.png` (list mode), `06-consumer.png` (scan mode).

**Four capture modes**, a segmented control of four: **List**, **Scan**,
**Photo**, **Video**. All four write to the same item list — the copy says so
explicitly ("Add from any of the four modes above — they all write to the same
list"). Scan/photo/video resolve a detection to a catalogue entry rather than
producing free-form dimensions.

Every captured item carries:

- **quantity**
- **volume** (m³ packed) and **weight** (kg per unit) from the catalogue
- **dismantle & rebuild** flag — offered on living, bedroom and office rooms
- **special packing** flag

Curtain Fixture (8 kg, 0.12 m³) exists in every applicable room and is
pre-flagged for dismantle & rebuild.

## A4 · Quote (`homequote`)

Screenshot `07-consumer.png`. Line items:

| Line | Basis |
| --- | --- |
| Truck trips | trips × $220, 3-ton box truck |
| Distance | routed km, charged both ways per load |
| Helpers | $28/h, 4-hour minimum, hours = max(4, ceil(volume ÷ 6)) |
| Dismantle and rebuild | count × $26 |
| Special packing | count × $25 |
| Survey | $45 when required |
| Survey credit | −$45, credited back on booking |

## A5 · Dates and crew (`homesched`)

Screenshot `08-consumer.png`.

- **Crew** — Northline Movers, lead Idris Kamal, "Crew 4 · 4.94 · 612 home moves".
- **Survey slots** — three windows. **When a survey is required the surveyor is
  the crew lead who will run the move**, so the customer meets the same name twice.
- **Move slots** — four dates. **The survey must land at least two days before
  the move** so the inventory can be corrected before dispatch. Moving the survey
  later invalidates a move pick; the design re-resolves to the first valid slot
  rather than trusting the stored index. Implement the same guard — never let the
  two pickers produce an illegal pair.

## A6 · Booked (`homebooked`)

Screenshot `09-consumer.png`. Reference `HM-4417`, survey and move-day cards, and
a crew thread opened at booking (separate from the driver thread — "Message Idris").

## Backend work — Part A

`POST /v1/shipments/quote` and `POST /v1/shipments` (order-intake,
`api/shipments.ts`) are shaped around items with `weight_grams` and dimensions.
A whole-home move needs a job-level shape:

```json
{
  "service": "home_move",
  "property": { "type": "apartment", "size": "3_bedroom",
                "pickup_floor": 4, "pickup_has_lift": true,
                "dropoff_floor": 2, "dropoff_has_lift": true,
                "long_carry": false },
  "rooms": [ { "key": "living",
               "items": [ { "catalogue_key": "sofa_3_seat", "qty": 1,
                            "volume_m3": 2.1, "weight_kg": 78,
                            "dismantle_rebuild": true, "special_packing": false } ] } ],
  "route": { "distance_km": 18.4 },
  "survey": { "required": true, "slot_id": "…" },
  "move": { "slot_id": "…" },
  "intake_source": "prompt" | "tile",
  "intake_extracted": { }
}
```

Also needed:

1. **An item catalogue endpoint.** The presets (volume, weight, default
   dismantle/packing flags per room) are tenant config, not client constants.
   Serve them so a rate change does not need an app release.
2. **Quote response line items** exactly as listed in A4, with the survey credit
   as its own negative line.
3. **Survey and move slot availability**, with the two-day gap enforced
   server-side — the client guard is a convenience, not the rule.
4. **The survey fee charged at booking and credited on the invoice** (payments,
   `api/invoices.ts`), and refundable per Part C.
5. **Crew identity on the shipment** — firm, lead name, crew size, rating — so the
   same name appears on the survey, the move and the thread.

---

# Part B — Prompt intent routing

## The problem it solves

`Consumer App v2` has one prompt box on Home. Before this change it had two
outcomes: a support-shaped message opened the support thread (only when a job was
live), and everything else ran the thinking sequence and landed on the
**single-load plan** — item list, one van, accessorials. A customer typing
"I want to move my house" therefore got a quote for a sofa-sized job.

## Client behaviour (as designed)

Screenshots `01-consumer.png` (prompt), `02-consumer.png` (thinking),
`03-consumer.png` (landing with the read-back panel).

`send()` tests in this order:

1. **Support** — support hints and a live job → support thread. Unchanged.
2. **Whole home** — home hints → parse the sentence, write the parsed values into
   the home intake, run the home thinking sequence, land on room capture or the
   property step.
3. **Otherwise** — single-load path. Unchanged.

### What counts as a home move

Case-insensitive, any of:

- `whole|entire|full` + `house|home|flat|apartment|villa|office`
- a move verb (`mov*`, `relocat*`, `shift*`) within 44 characters of a dwelling
  noun (`house, home, flat, apartment, villa, townhouse, duplex, bungalow,
  penthouse, studio, condo, office, offices`), in either order
- a bedroom count: `\d+ (bed|bedroom|bhk|br)`
- `moving out`, `moving house`, `moving home`

### What is read out of the sentence

| Field | Read from | Resolves to |
| --- | --- | --- |
| `property_type` | `office/offices/desk/desks/workspace/headquarter` | `Offices` |
| | `villa/house/townhouse/duplex/bungalow` | `Villa` |
| | `apartment/flat/studio/condo/penthouse` | `Apartment` |
| `property_size` | `3 bed`, `3-bedroom`, `3 BHK`, `3 br`, or `one…seven` spelled out | `"3 bedroom"`, clamped to the top step of the type's list when over range |
| | `studio` | `Studio` (overrides any bedroom count) |
| | `30 desks` / `whole floor` | `Up to 10 / 10 to 30 / 30 to 75 desks`, `Whole floor` |
| `pickup_floor` | `4th floor`, `ground floor` | `Ground, 1st … 5th +` (5 and above collapse) |
| `pickup_lift` | `no lift`, `without a lift`, `walk-up` | `false` |
| | `lift`, `elevator` | `true` |

A desk count with no other noun implies `Offices`. A bedroom count with no other
noun implies `Apartment`.

**Routing rule:** type **and** size both read → skip the property step, land on
**room capture** (A2). Anything less → land on the **property step** (A1) with
what was read pre-filled.

### Thinking screen

The home path gets its own five steps (the single-load steps stay for loads):

1. "Read your message" — "Whole-home relocation — not a single load"
2. "Matched the property" — the parsed chips joined with ` · `, or "Property type still needed"
3. "Loaded the room list" — `N rooms · preset inventory per room`
4. "Sized the fleet class" — "3-ton box truck · trucks and trips, not vehicle choice"
5. "Flagged an attended survey" / "Self-declared inventory" — the survey fee line
   or the below-two-bedrooms note

640 ms per step, 700 ms on the last before the screen changes. Same component as
the existing thinking screen; only the step list branches.

### Read-back panel

At the top of whichever screen the customer lands on.

- Container: radius 18, padding 15px 16px, `rgba(45,212,232,.07)` fill,
  1px `rgba(45,212,232,.26)` border, 18px bottom margin
- Header row: 14px sparkle icon (Lucide, stroke 1.6, `#2dd4e8`), label
  "FROM YOUR MESSAGE" at 10px / `.18em` / uppercase / `#2dd4e8`, and a "DISMISS"
  button at 10px / `.14em` / `rgba(242,246,250,.45)`
- The customer's sentence in curly quotes, 13px / 1.5 / `rgba(242,246,250,.72)`
- Parsed values as pill chips: 12px, padding 6px 11px, radius 999,
  `rgba(45,212,232,.14)` on `rgba(45,212,232,.3)`, text `#bdf3fb`, 7px gap
- Note, 11px / `rgba(242,246,250,.45)`:
  - confident — "Read from your message. Correct anything that is wrong before you price it."
  - not confident — "Read from your message. Fill in what is missing below."
- On room capture only, a full-width 44px outlined button: "CHANGE THE PROPERTY"
  → the property step

Dismiss clears the panel for the session; it does not un-fill the intake.

## Backend work — Part B

### Classification belongs on the server

The regex in the design is a **specification of the behaviour, not the intended
implementation**. The consumer app already sends free text to
`POST /v1/agents/chat` (ai-layer, `api/ai.ts`). Move the decision there so the
apps, the portals and the WhatsApp/voice entry points classify identically, and
so it can improve without a client release.

Proposed response addition:

```json
{
  "intent": "home_move" | "single_load" | "support",
  "confidence": 0.0,
  "extracted": {
    "property_type": "apartment" | "villa" | "offices" | null,
    "bedrooms": 3, "desks": null,
    "pickup_floor": 4, "pickup_has_lift": true,
    "dropoff_floor": null, "dropoff_has_lift": null,
    "origin_text": "…", "destination_text": "…",
    "requested_date": "2026-10-02"
  }
}
```

Client rules:

- `intent: "home_move"` → home intake. `property_type` **and** (`bedrooms` or
  `desks`) present → room capture; otherwise the property step.
- Keep the client regex as an **offline fallback only**, so the box still routes
  with no network.
- Render only the fields that came back non-null as chips. Never invent a chip.
- `confidence` below the agreed floor (suggest 0.6) → treat as not confident and
  land on the property step regardless of completeness.
- Persist `intake_source` and `intake_extracted` on the shipment so parse quality
  can be measured against what the customer corrected.

---

# Part C — Penalty policy

## C1 · Customer cancellation

Screenshots `10-consumer.png` (48+ hrs), `11-consumer.png` (under 24 hrs),
`12-consumer.png` (move day), `13-consumer.png` (refund receipt).

| Window | Fee | Kicker | Rule shown to the customer |
| --- | --- | --- | --- |
| 48+ hours out | 0% | Early cancellation | "More than 48 hours out the slot can be reassigned, so the booking refunds in full. No administrative fee." |
| Under 24 hours | 15% of the booking | Late cancellation | "Inside 24 hours the crew is already held for you. A 15% retention fee covers the reserved labour and the gap in the day that cannot be refilled." |
| Move day / no-show / failed on site | 100% | Same-day cancellation | "The crew is dispatched. The full booking amount is retained — this also applies to a no-show, or if the move fails on site for denied access, a missing building permit or a rejected revised quote." |

- The 24–48 hour band is deliberately unstated in the tier list; the booking
  screen's standing note is: "Free until 48 hours before move day. Inside 24
  hours a 15% retention fee applies; on move day the full amount is retained."
- **Survey fee** ($45) is charged up front when a survey is required. On a normal
  booking it is credited back on the invoice. On a cancellation it is applied
  **against** the fee first: `survey_kept = min(fee, survey)`, and
  `refund = survey − survey_kept`.
- Fee colour: `#2dd4e8` when free, `#ff8c8c` when a fee applies.

### Backend work — C1

`POST /v1/shipments/:id/cancel` exists (order-intake, `src/api/http/mod.rs`,
`CancelShipmentCommand`) but is a status flip: it takes `{ reason }`, returns 204,
publishes `shipment.cancelled`, and computes no money. Three gaps:

1. **No fee preview.** The sheet must show the exact fee *before* the customer
   confirms. Add `GET /v1/shipments/:id/cancellation-preview`:
   ```json
   { "tier": "late", "hours_to_pickup": 19.4, "fee_pct": 0.15,
     "fee_cents": 28350, "survey_fee_cents": 4500,
     "survey_applied_cents": 4500, "refund_cents": 0,
     "currency": "USD", "policy_version": "2026-09" }
   ```
   Render the server's numbers, never client arithmetic. Resolve the tier from the
   scheduled pickup window and the request time server-side — device clocks
   cannot be trusted for a money decision.
2. **`can_cancel()` contradicts the move-day tier.** `domain/entities/shipment.rs`
   allows cancellation only in `Pending`/`Confirmed`; `PickupAssigned` and later
   return 422. The policy explicitly prices a **move-day and on-site-failure**
   cancellation at 100%. Either widen `can_cancel()` to accept those statuses with
   a mandatory retention, or add a separate `cancel_with_retention` path. **This is
   the one blocking backend decision in this handoff.**
3. **The money has to move.** The cancel call needs to hand payments a retention
   to capture and a remainder to refund, and the charge has to appear on the
   invoice. Suggest the response carry `{ retained_cents, refunded_cents,
   invoice_id }` and the event payload gain the same.

Persist `policy_version` on the shipment at booking, so a booking is cancelled
under the policy the customer agreed to.

## C2 · Mover decline, drop and no-show

Screenshots `03-driver.png` (decline, pre-acceptance), `04-driver.png` (with a
reason picked), `07-driver.png` (post-acceptance drop), `08-driver.png`
(grace-released), `05-driver.png` / `06-driver.png` (active job, grace clock
before and after expiry).

| Mode | When | Consequence shown |
| --- | --- | --- |
| **Decline** | Offer not yet accepted | No fee. Acceptance rate −2%. |
| **Drop** | After acceptance | 20% dispatch fee on the job ($43 of $214 in the mock), rating −0.4, acceptance rate −6%, replacement labour passed on only if cover costs more than the load paid. |
| **Grace released** | Customer absent past the 45-minute grace | No penalty to the mover. The customer absorbs a waiting fee of $38/h and the job is released. |
| **No-show** | Accepted, never arrived, no release | Account suspension. |

- The active-job screen runs a **grace clock** from arrival: accent goes amber in
  the last ten minutes and red past expiry. Before expiry, leaving is a penalised
  drop; after it, the release button is penalty-free and the waiting fee is on the
  customer.
- Each mode has its own reason chips, note line and body copy; all three copy
  tables branch on mode.
- The drop sheet shows the acceptance rate before and after (94% → 88%) against
  the dispatch-priority line at 85%.

### Backend work — C2

What exists today:

- `POST /v1/offers/{id}/claim | /pass | /seen` (driver-ops) — broadcast model.
  `/pass` is already penalty-free by design, and `offers_seen` / `offers_claimed`
  on `GET /v1/drivers/me` are the acceptance-rate inputs. **Use those two counters
  for the rate the decline sheet shows** rather than inventing a field.
- `PUT /v1/assignments/{id}/accept | /reject` — the 1:1 model. A reject publishes
  `assignment.rejected`; `assignment_rejected_consumer.rs` increments
  `decline_count` and, at `DECLINE_BAN_THRESHOLD = 20`, sets `is_active = false`,
  forces `status = 'offline'` and pushes `account_suspended`.
- `GET /v1/drivers/me` already returns `decline_count`, `rating_avg`, `rating_count`.

What is missing:

1. **Post-acceptance drop is not a reject.** `/reject` covers declining an offer.
   Dropping an accepted job is a different event with a fee. Add
   `POST /v1/assignments/{id}/drop` with `{ reason_code, note, lat, lng }`
   returning the applied penalty, and publish `assignment.dropped` so dispatch can
   re-broadcast and payments can post the dispatch fee.
2. **The design's suspension trigger differs from the code's.** The design suspends
   on a **no-show**; the code suspends at **20 declines**. Both may be valid, but
   the no-show path does not exist — it needs a detector (accepted, grace expired,
   no arrival ping) and its own event. Reconcile before building.
3. **Penalty figures must come from the server.** 20%, −0.4, −2% and −6% are
   literals in the design. Serve them (`GET /v1/drivers/me/penalty-policy`, or a
   field on the offer payload) so the sheet always states the live rate.
4. **Grace and waiting fee.** The 45-minute grace and the $38/h waiting fee are
   customer-side money on a driver-side clock. The grace deadline must be a server
   timestamp on the assignment (`grace_expires_at`), not a client timer, and waiting
   time must accrue into an accessorial on the customer's invoice. Arrival is
   already evidenced by `POST /v1/location` pings and `PUT /v1/tasks/{id}/start`.
5. **Rating effects.** `rating_avg` is a computed average; a flat −0.4 penalty is
   not expressible in it. Decide whether the penalty is a separate adjustment
   column or a synthetic rating row, and make sure the number the app shows matches
   what the fleet manager sees.

---

# Part D — Marketing & promotions

Screenshots `14-consumer.png` (offers & rewards), `15-consumer.png` (campaign
inbox), `16-consumer.png` (wallet).

## D1 · Loyalty tiers

Derived from completed moves on a rolling 12 months. The ladder is tenant config.

| Tier | At | Cap per move | Perk |
| --- | --- | --- | --- |
| Bronze | 1 move | — | Referral credit, live moves jump the support queue. No fee discount yet. |
| Silver | 5 moves | 20 | 15% off helper, assembly and haul-away. Priority driver matching. |
| Gold | 15 moves | 40 | Callout fee waived, one helper flight free, 15% off the other accessorials. Double referral credit and a named human on support. |

- The cap is **the most a tier can take off one move, in local currency units,
  never converted** — 20 USD, 20 AED, 20 PHP.
- **No tier touches distance or weight.** A long, heavy move costs what the rate
  card says, so the perk cannot run away with it.
- The screen shows the current tier, a progress bar to the next, the perk and the
  cap line, then the full ladder.

## D2 · Promo codes and the redemption window

- One redemption **per calendar month**, on **weekdays between the 11th and the
  24th**. Weekends are excluded: van supply is tightest Saturday and Sunday, so a
  discount there buys demand that cannot be served.
- The window renders as a 7-column month grid with eligible days lit, above the
  code field. The panel states whether the window is open, and a rejected code
  explains which rule it failed (outside the window, already redeemed this month,
  not eligible for this account).
- **A corporate rate is a tariff, not a promotion, so the window does not gate it.**
- Offer cards in the mock: `MOVE20` (seasonal, 20% off carriage, capped at 25),
  `FLIGHT1` (weekday, one helper flight free, flat 14), `WELCOME15` (redeemed,
  shown in its used state).
- Eligibility is resolved **server-side per account**; the client must not decide
  who sees an offer.

## D3 · Stacking and the ceiling

Order matters and the design is explicit about it:

1. **One code per move.** The promo and the corporate rate **compete — the larger
   wins**, they never add.
2. **Tier discount** comes off on top of whichever code won, capped by the tier cap.
3. **Stored credit** comes off last, and whatever will not fit **rolls over**.
4. Every step is clipped by the **discount ceiling**: `min(20% of gross, 50 units
   of the move's own currency)`. Outside the US the flat cap is usually what binds.
5. When the ceiling binds, the quote says so rather than silently truncating.

**Settlement never reads the promo state.** The driver's fee is keyed to the rate
card alone — accessorials carry a `billed` and a `paid` column, and a consumer
promotion moves Haulline's margin (take rate 25% on the carriage line), never the
driver's fee. This is the single most important rule in Part D.

## D4 · Referrals, corporate rate, campaign inbox

- **Referral** — a dashed-border code chip, a Share button, and an invitee list
  with per-invitee state and credit earned.
- **Corporate rate** — linked state shows firm, code and percentage off carriage
  (Acme Logistics, `ACME-FRT`, 12%) with an Unlink action; unlinked state takes a
  company code, and notes that signing in with a work email matches the domain
  automatically.
- **Campaign inbox** — a separate mailbox with unread dots and "Mark all read".
  Campaign messages only: "Move updates and claims stay in the support thread so
  nothing gets buried."

## Backend work — Part D

Per `Backend Wiring Map.dc.html`, **the promotions service does not exist**. Every
route below is new, and a new `api/promotions.ts` client is needed in the consumer
app:

| Need | Proposed route | Service |
| --- | --- | --- |
| Offer feed + campaign banner | `GET /v1/offers` | promotions (new) |
| Promo code validate / apply | `POST /v1/offers/{code}/validate` | promotions (new) |
| Loyalty tier + progress | `GET /v1/loyalty/me` | promotions (new) |
| Referral code + invitees | `GET /v1/referrals/me`, `POST /v1/referrals/invite` | promotions (new) |
| Credit balance | `GET /v1/credits/me` | payments |
| Corporate rate link | `POST /v1/accounts/me/corporate-code` | order-intake |
| Campaign inbox | `GET /v1/messages` (push via the existing FCM fan-out) | notifications (new client) |

Two contract changes on existing routes:

- `POST /v1/shipments/quote` gains `promo_code` on the way in, and
  `discounts[]` plus `driver_settlement_cents` on the way out. The app must render
  the server's discount breakdown, not recompute the stack.
- `currency` on the quote response and `country_code` on the address, so the
  local-currency caps resolve correctly per market.

**The stacking rules, the ceiling and the window must all live server-side.** They
are money decisions; the client shows the result and explains it.

---

## Design tokens added

Only new values; the rest are in the earlier handoff.

| Role | Value | Use |
| --- | --- | --- |
| Penalty red | `#ff8c8c` | Fee amounts, drop consequences |
| Penalty tint | `rgba(255,140,140,.08 → .14)` | Fee panels, drop sheet |
| Penalty border | `rgba(255,140,140,.26 → .34)` | Those panels' borders |
| Read-back tint | `rgba(45,212,232,.07)` | The "from your message" panel |
| Chip text | `#bdf3fb` | Parsed-value chips |
| Reward panel | `linear-gradient(150deg, rgba(45,212,232,.13), rgba(89,128,166,.09))` | The tier card |

## State added (consumer)

`homeRead: { text, chips[], confident } | null` — the read-back panel;
`thinkKind: 'item' | 'home'` and `thinkDest` — which step list the thinking screen
runs and where it lands; `cancelTier: 'early' | 'late' | 'day'`;
`homeType, homeSize, homeFloor, homeLift, homeCarry, homeToFloor, homeToLift,
homeRoute, homeRoom, homeMode, homeDeclared, homeRooms{}`;
`surveyPick, movePick, homeRef`; `promo, promoDraft, promoError,
promoUsedThisMonth, corpLinked, corpDraft, credit, offersSeen, msgsRead[]`.

Driver: `declineMode: 'offer' | 'drop' | 'release'`, `declineReason`,
`acceptRate`, `waitSec`, `graceBonus`, `claimed`, `started`.

## Rates to confirm

None of these came from a rate card.

| Value | Placeholder |
| --- | --- |
| Late-cancellation retention | 15% |
| Same-day / no-show retention | 100% |
| Free-cancellation window | 48 hours |
| Late-fee window | 24 hours |
| Survey fee | $45, credited on the invoice |
| Mover dispatch-fee penalty on a drop | 20% |
| Rating penalty on a drop | −0.4 |
| Acceptance-rate effect | −2% decline, −6% drop |
| Dispatch-priority line | 85% acceptance |
| Waiting grace | 45 minutes |
| Waiting fee | $38/h |
| Helper rate / minimum | $28/h, 4 hours |
| Dismantle and rebuild | $26 per item |
| Special packing | $25 per item |
| Truck trip fee | $220 per trip, 3-ton box truck, 18 m³ at 85% usable, 3,000 kg |
| Take rate | 25% on the carriage line |
| Discount ceiling | 20% of gross, hard cap 50 local units |
| Promo window | weekdays 11th–24th, one redemption a month |
| Tier caps | Silver 20, Gold 40 per move |
| Corporate rate | 12% off carriage |

## Still open in the design

Reschedule flow (the endpoint exists —
`POST /v1/tracking/:trackingNumber/reschedule` — the UI does not), the live job's
appearance on Home, and cross-border moves.

## Files

| File | What it holds |
| --- | --- |
| `design/Consumer App v2.dc.html` | Parts A, B, C1, D |
| `design/Driver App v2.dc.html` | Part C2 |
| `design/Penalty Policy.dc.html` | Part C as a reference sheet, both sides |
| `design/Backend Wiring Map.dc.html` | Screen-to-endpoint map for both apps |
| `design/support.js` | Runtime needed to open the files in a browser |

## Screenshot index

| File | Screen |
| --- | --- |
| `01-consumer.png` | Home with a whole-home sentence in the prompt box |
| `02-consumer.png` | Thinking screen, home step list |
| `03-consumer.png` | Room capture with the read-back panel (confident parse) |
| `04-consumer.png` | Property and route intake |
| `05-consumer.png` | One room, list capture mode |
| `06-consumer.png` | One room, scan capture mode |
| `07-consumer.png` | Home-move quote |
| `08-consumer.png` | Dates and crew |
| `09-consumer.png` | Booked confirmation |
| `10-consumer.png` | Cancel sheet, 48+ hours (free) |
| `11-consumer.png` | Cancel sheet, under 24 hours (15%) |
| `12-consumer.png` | Cancel sheet, move day (100%) |
| `13-consumer.png` | Cancellation receipt |
| `14-consumer.png` | Offers & rewards — tiers, promo window, offers, referral, corporate |
| `15-consumer.png` | Campaign inbox |
| `16-consumer.png` | Wallet |
| `01-driver.png` | Loads board |
| `02-driver.png` | Offer detail |
| `03-driver.png` | Decline sheet, pre-acceptance |
| `04-driver.png` | Decline sheet with a reason picked |
| `05-driver.png` | Active job, inside the grace window |
| `06-driver.png` | Active job, grace expired |
| `07-driver.png` | Drop sheet, post-acceptance (fee applies) |
| `08-driver.png` | Grace-released sheet (no mover penalty) |
