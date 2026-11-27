# Handoff: LogisticOS mobile apps (consumer + driver)

## Overview

Two mobile app designs for the LogisticOS platform: a **consumer app** for booking
and tracking moves, and a **driver app** for load claiming, duty management, route
execution and proof of delivery. Both are designed against the real LogisticOS
backend — every screen below names the endpoint that backs it and the file in the
repo where the call belongs.

The backend is complete. Both app shells already have working transport layers.
This design is the missing UI layer, not a new system.

## About the design files

The files in `design/` are **design references written in HTML**. They are
prototypes showing intended look and behaviour. They are not production code and
must not be copied into the apps.

Recreate them in each app's existing environment:

- **Consumer app** — React Native / Expo, at `apps/customer-app/src/screens/`,
  alongside the eleven screens already there.
- **Driver app** — Android / Kotlin with Jetpack Compose, as feature modules at
  `apps/driver-app-android/feature/`.

Use each app's established patterns, navigation and component libraries.

To view a design file, open it in a browser. `support.js` must sit beside the
`.dc.html` files (it already does).

## Fidelity

**High fidelity.** Final colours, typography, spacing, sizing and interaction
behaviour. Recreate the UI to match. Where a value here conflicts with an existing
component in the app, prefer the app's component and raise the difference.

One exception: the designs were built on a light technical design system for
authoring convenience, then styled dark. `CLAUDE.md` specifies a dark neon
glassmorphism language for the platform. **Settle this before implementing** — the
colour values below are what the designs use, not a ruling on the platform's
visual language.

---

## Design tokens

### Colour

| Role | Value | Use |
| --- | --- | --- |
| App ground (consumer) | `#07090c` | Screen background |
| App ground (driver) | `#0a0c0f` | Screen background |
| Device ground | `#000205` | Inside the phone frame |
| Ink | `#ffffff` / `#f2f6fa` | Primary text |
| Accent (cyan) | `#2dd4e8` | Primary actions, active state, links |
| Accent light | `#67e8f9` → `#22c9e0` | Primary button gradient (180deg) |
| Accent ink | `#04222a` / `#00171c` | Text on a filled accent button |
| Accent tint | `rgba(45,212,232,.06 → .14)` | Panels, chips, selected fills |
| Accent border | `rgba(45,212,232,.25 → .34)` | Panel and chip borders |
| Warning (amber) | `#ffb020` | Expiring credentials, unpaid, exceptions |
| Warning ink | `#1a1000` | Text on a filled amber button |
| Warning tint | `rgba(255,176,32,.08 → .13)` | Amber panels |
| Warning border | `rgba(255,176,32,.28 → .34)` | Amber panel borders |
| Success | `#5ce6a4` | Valid credentials, matched scans |
| Panel fill | `rgba(255,255,255,.035 → .06)` | Cards and rows |
| Hairline | `rgba(255,255,255,.08 → .12)` | All borders |
| Muted text | `rgba(242,246,250,.42 → .66)` | Secondary copy |

Text alpha never drops below `.42` for 11px labels or `.6` for 13px body. Small
text at `.32` failed contrast review and was lifted.

### Typography

- **Headings** — Barlow Condensed. Weights 200 (large display numerals and
  split-weight headlines), 500, 600, 700 (driver app, for glove legibility).
- **Body** — Barlow. Weights 400, 500, 600.
- **Numerals** — `font-variant-numeric: tabular-nums` on every amount, distance,
  weight and count so digits don't jitter as they animate.

Scale in use: 10, 11, 12, 13, 14, 15, 17, 19, 22, 24, 26, 30, 32, 34, 40, 42, 44.
Display headlines use `line-height: .98–1.05` and `letter-spacing: -.01 to -.015em`.
Uppercase labels use `letter-spacing: .16–.24em` at 10–12px.

### Spacing, radius, sizing

- Screen padding: 18–20px horizontal (consumer), 16–18px (driver).
- Card padding: 14–18px. Gap between cards: 8–14px.
- Radii: 8 (badge), 11–14 (small control), 13–18 (card, button), 20–26 (panel,
  sheet), 36 (device frame), 999 (pill, toggle track).
- **Minimum hit target: 44px.** The driver app uses 56–64px throughout — it is
  operated with gloves on. Do not shrink driver controls.
- Every button with a border carries `box-sizing: border-box` so the border does
  not grow the box past its stated height.

### Motion

- Entrance: `animation: .35–.4s cubic-bezier(.22,1,.36,1)`, fade + 8px rise.
- Press: `transform: scale(.9–.98)`, `transition: .3–.32s cubic-bezier(.34,1.56,.64,1)`.
  The overshoot curve is deliberate — it reads as physical on a touch device.
- Toggle knob: `left` transition, `.42s cubic-bezier(.34,1.56,.64,1)`.
- Digit reels (animated amounts): `transform: translateY`, `.8s cubic-bezier(.22,1,.36,1)`.
  A column of 0–9 per digit position, translated to the target digit.
- Pulse (live indicators): 2s ease-in-out infinite, opacity `.3 → 1`.
- Scan line: 2.4–2.6s ease-in-out infinite alternate, vertical translate.

---

## Consumer app

### 1. Home

**Purpose.** State what needs moving, in words. This is the only entry point —
there is no separate support screen, no separate booking form.

**Layout.** Scrolling column, 20px padding, 252px bottom padding to clear the
composer. Bottom-anchored composer sheet, absolutely positioned, 14px inset,
26px radius, `backdrop-filter: blur(34px) saturate(160%)`.

**Components.**

- Header row: location kicker, then three 44px icon buttons — unread support
  (conditional), coverage shield, document folder.
- Headline, 44px Barlow Condensed, split weight: `200` on "Tell me what",
  `600` on "needs moving."
- Suggestion chips, wrapping row, 8px gap. **These must stay clear of the
  composer** — they are static flow content and the composer is absolutely
  positioned with no z-index on either. Do not add flow height above them.
- Composer: text field, mic button, PLAN IT primary button.

**The unread support affordance** is a 44px header button, amber tint, with a
12px pulsing dot at its top-right corner. It appears only when a human has
replied in the support thread. It was originally a full-width strip below the
chips; that consumed 94px of flow and pushed the chips under the composer. Keep
it in the header.

**Behaviour.** On send, the message is classified:

```
SUPPORT_HINTS = /damaged|my claim|refund|invoice|receipt|
                 where is my (box|move|delivery|driver|stuff)|
                 reschedul|running late|never arrived|didn't arrive|
                 missing (box|item|carton|piece)|complain|
                 wrong address|overcharg/i
```

A match **and** an active job routes to the support thread with the typed message
as its first turn. Otherwise it routes to the booking planner.

The patterns are deliberately narrow. Single words like "help", "driver" or
"broken" are ordinary move vocabulary and must not route to support. With no
active job, the same words are a booking request. The support thread carries a
"Book a move instead" button that re-sends the message to the planner, because
the classifier will sometimes be wrong.

**Endpoint.** `POST /v1/agents/chat` (ai-layer) — takes free text plus the
caller's active shipments as context. One endpoint serves both intents; the split
above is a UI routing decision, not two backends.

### 2. Thinking

**Purpose.** Show the agent's work while the quote resolves. Four steps, revealed
in sequence.

Steps: matched item profiles → sized the vehicle → **priced it off the rate card**
("Base + per km + per kg on 320 kg billable") → reserved capacity.

The third step previously claimed a spot-market auction across 31 couriers. There
is no auction in the backend. Do not reintroduce that copy.

### 3. Review

**Purpose.** Confirm the manifest, add accessorials, see the price broken down,
book.

**Sections in order.** The plan · Manifest · Scan another · How this is priced ·
Hands and muscle · (bottom sheet) Guaranteed all-in + LOCK IT IN.

**How this is priced** — three rows summing to the carriage fee:

| Row | Note | Amount |
| --- | --- | --- |
| Cargo van callout | Dee's listed base rate | base |
| Distance | `7.4 km at $2.40 per km` | perKm × km |
| Weight | `320 kg at $0.22 per kg` | perKg × kg |

Then a rule, then `Billable weight — 320 kg · volumetric`, then the note:
"Charged on the greater of scale weight and volumetric weight, at the standard
5000 cm³/kg factor. The scan settles which one applies."

**Hands and muscle** — four accessorials. Helper is a stepper (per stair flight,
max 8); assembly, haul-away and carbon offset are toggles. Threshold delivery is
a toggle at zero cost — it is a promise about where the driver puts the item, not
a charge.

**The total must reconcile line by line.** Every term in the price calculation has
a visible row, and every visible row is in the calculation. This was broken twice
during design review — once by itemising protection that wasn't charged, once by
charging a carbon offset that wasn't itemised. Preserve the invariant.

**Endpoint.** `POST /v1/shipments/quote` (order-intake) returns a signed quote
token, 15-minute TTL, re-verified by `POST /v1/shipments`. A stale review screen
cannot lock in an old price.

### 4. Booked

Confirmation, then the **delivery PIN** as four grouped 64px boxes in a cyan
panel, with the note that the driver cannot close the job without it and that it
stays on the tracking screen.

The PIN was originally inline in a sentence. Group the digits.

**Endpoint.** `POST /v1/otps/generate` (pod).

### 5. Tracking

**Purpose.** Where is my stuff, and who has it.

Progress bar, driver card with Call and Chat, a "See driver's exact location" map
row, and the **PIN repeated** as a compact card at the top — 38×44px boxes,
"Read it to Dee on arrival". The customer must never have to remember it.

**Endpoint.** `GET /v1/tracking/:shipmentId` (delivery-experience) — returns
`driver{name, lat, lng, heading}`.

**Change needed.** Tracking polls every 30 seconds. A moving-vehicle map at that
interval reads as broken. Either drop to 5 seconds while the tracking screen is
open, or add an SSE endpoint.

### 6. Payments

**Purpose.** What this has cost, and what is owed. One screen — invoices and
per-job charges are the same data.

**Layout.** Hero total, filter chips, conditional due banner, invoice cards.

- Hero: "Paid this month", animated digit reel. **Derived** — sums the settled
  invoices for the current period from the same array the list renders. Never a
  standalone figure.
- Chips: All · Unpaid · Paid. `All` shows the due banner plus paid rows; `Unpaid`
  shows the amber-badged unpaid invoice; `Paid` shows settled only.
- Due banner: amber, invoice number, AWB count, Pay button.
- Invoice card: number, status badge (amber unpaid / cyan paid), period, AWB
  count, total, VAT line, and a toggle reading "3 jobs" / "Hide jobs".
- **Expanded**, the card reveals its per-job line items — `P2P-3391 · Sofa + 2
  boxes · On PIN clear · $188` — and a Resend receipt button.

An earlier design had Payments and Invoices as two screens. They are one dataset:
`InvoiceSummary` for the list, `InvoiceDetail.line_items` for the expansion. Do
not split them again.

**Endpoints.** `GET /v1/customers/:id/invoices` and the detail call (payments).

### 7. Support

Persistent thread. Header, shipment context chip, messages, escalation banner,
quick replies, composer.

The **escalation banner** is amber: "Handed to a person · Claim CLM-7741 — you'll
get a push when they reply, and it stays in this thread." This is the
`resolved_by_human` state on the agent session. The thread persisting through
escalation is the whole reason this is a screen and not just the prompt box.

### 8. Coverage, rules, legal

Protection tiers (released value / full-value protection), what the agent does
without asking, and the document list. Reference these in `design/` directly.

---

## Driver app

Glove-operated. 56–64px controls, 700-weight condensed headings, high contrast.
A **sun mode** toggle sits in the header of every screen and inverts the theme
for direct sunlight — every colour value in the driver app must come from the
theme object, never a literal, or sun mode will break.

### 1. Loads

Duty on/off card at the top with the driving clock, then available loads in
kilometres with market-appropriate currency.

Off duty: amber panel, board paused.

**Endpoints.** `GET /v1/offers/open`, `POST /v1/offers/{id}/claim` · `/pass` ·
`/seen`, `POST /v1/drivers/go-online` · `/go-offline` (driver-ops).

**Change needed.** Go-online records duty state but returns no accumulated
driving time. The clock needs a server-side counter — a local timer is not
defensible in an audit.

### 2. Route

Stop list with a **"Scan the hub manifest"** card at the top ("14 of 18 pieces
cleared") and a NAVIGATE button per stop opening schematic turn-by-turn.

**Endpoints.** `GET /v1/tasks`, `PUT /v1/tasks/{id}/start` · `/complete` ·
`/fail` (driver-ops); Google Directions for navigation.

### 3. Hub scan

Camera viewport with corner brackets and an animated scan line, matched MAWB
panel, scanned/exceptions counters, scan log with per-piece status, and an
"ENTER AWB BY HAND" fallback.

**Endpoints.** `POST /v1/hub-transfer/scans`,
`GET /v1/hub-transfer/shipment-by-awb` (hub-ops).

The manual fallback is required, not optional — the service notes callers must
handle a 404 from the AWB lookup.

### 4. Proof of delivery

Two modes: **PIN entry** and **photo POD** with three required frames — items,
door, wide.

**Endpoints.** `POST /v1/otps/verify`; then
`POST /v1/pods` → `POST /v1/pods/{id}/upload-url` → `POST /v1/pods/{id}/photos`
→ `PUT /v1/pods/{id}/submit`, plus `PUT /v1/pods/{id}/signature` (pod).

Three frames are three passes of upload-url plus attach-photo before a single
submit. The endpoint already accepts multiple photos per POD — no backend change.

### 5. Chat / Call

Thread scoped to one task and AWB, with a dispatch-visibility notice, wrapping
quick replies ("Arriving now", "At the gate", "Running 10 min late"), and a call
button in the header.

**No endpoint exists.** See gaps below.

### 6. Compliance

Credential list with expiry states:

- Drivers licence — Valid 2028 (green)
- Resident/Government ID — Valid 2029 (green)
- Drivers medical insurance — Exp 41 days (amber)
- Interstate/Border permit — Active (green)

**Endpoints.** `GET /api/v1/compliance/me/profile`,
`POST /api/v1/compliance/me/documents/upload` (compliance).

### 7. Wallet

Earnings and COD held.

**Endpoints.** `GET /v1/drivers/me/earnings` (driver-ops),
`GET /v1/cod/driver-ledger/me` (payments).

---

## Pricing — read this before implementing the quote

Two paths exist in the backend and they are not interchangeable.

**`Shipment::compute_base_fee`** (order-intake) is a **parcel** tariff: a flat
service-type fee plus PHP 10 per 0.5 kg over the first kilogram. Standard ₱85,
Express ₱150, SameDay ₱200. Balikbayan and International price per box.

**`quote_price_cents`** (carrier) is a **rate card**:
`base_price_cents + per_km × distance + per_kg × weight`, off the matched
listing.

Consumer furniture moves use the **rate card**. Applying the parcel tariff to a
320 kg volumetric move produces a ₱85 base against a ₱6,380 surcharge — a
surcharge 75× the base fee. It is a parcel rule, and a sofa is not a parcel.

Both paths price server-side from the listing or tariff. The caller states the
job, never the price.

**Billable weight** is `max(scale, volumetric)` at DIM factor 5000 cm³/kg. The
AR scan feeds it. A light bulky sofa prices on volume: 1.6 m³ → 320 kg
volumetric, which beats 187 kg on the scale.

**Accessorials do not exist in the backend.** The design reads all four amounts
from a single `ACCESSORIALS` object shaped exactly like the proposed
`GET /v1/accessorials` response, so swapping it for a fetch is a one-line change.
`design/Accessorial Config.dc.html` has the full config struct, the
`price_accessorials` function, env var names and response shape.

---

## Gaps — designed, no endpoint

| Gap | What exists | What's needed |
| --- | --- | --- |
| Driver ↔ customer chat | `/v1/agents/chat` is customer-to-AI only | Message entity scoped to a task, Kafka topic, push fan-out both sides |
| Masked voice calling | Tracking returns `driverPhone` in the clear | Proxy-number provider alongside the existing Twilio SMS integration |
| Hours-of-service clock | Duty state recorded, no accumulated time | Server-side driving counter |
| Live location stream | 30-second poll | 5-second poll while tracking is open, or SSE on delivery-experience |
| Accessorial rate card | Nothing | Config + `GET /v1/accessorials` + quote integration |

The Call button can dial `driverPhone` natively today. Ship the chat screen
pointed at the AI agent until the direct thread exists.

---

## State

**Consumer.** `screen`, `stack` (back navigation), `prompt`, `step` (thinking
progress), `progress` (delivery completion), `stairs` (flight count),
`services{threshold, assembly, haulaway}`, `carbon`, `tier` (protection),
`pin`, `invFilter`, `openInv` (expanded invoice), `supportAsk`, `supportSeen`,
`market`, `platform`.

**Driver.** `screen`, `stack`, `sun` (theme), duty state, claimed loads, stop
index, POD mode and captured frames, scan log.

---

## Market and currency

Nine markets: US, EU, UK, PH, AE, SA, AU, CA, SG. All distances in kilometres.

Currency follows the **pickup address `country_code`** and the `currency` the
quote returns — it is not a client setting. The design has a market switcher for
review convenience only; do not ship it as a user preference.

Note: SAR renders as `SR`. The Unicode riyal glyph (U+20C0) is absent from
available fonts and renders as a missing-glyph box. Use the official symbol as an
asset if you need it.

AED amounts in the design are a conversion from the base figures. The backend has
a separate hand-written AED table (`ae_base_fee_for`), flagged in the code as a
first cut pending finance sign-off. AE amounts here are indicative only.

---

## Assets

No images or external assets. All icons are inline SVG, Lucide-style, stroke
width 1.3–1.6 (consumer) and 2.0–2.6 (driver, for legibility). Replace with the
apps' existing icon libraries.

Fonts: Barlow and Barlow Condensed. Both on Google Fonts.

---

## Files

| File | What it is |
| --- | --- |
| `design/Consumer App v2.dc.html` | The consumer app, all screens, clickable |
| `design/Driver App v2.dc.html` | The driver app, all screens, clickable |
| `design/Backend Wiring Map.dc.html` | Every screen → endpoint → repo file |
| `design/Accessorial Config.dc.html` | Proposed accessorial config for order-intake |
| `design/support.js` | Runtime the design files need. Keep it beside them. |

Open any `.dc.html` in a browser. The apps render at native device size with all
core flows clickable.

---

## Suggested order

1. **Settle the visual language** — the designs' dark cyan palette, or the dark
   neon glassmorphism system in `CLAUDE.md`. Everything downstream depends on it.
2. Driver Loads board and duty card. Both endpoints are live — pure UI work in
   `feature/home`.
3. Driver POD to the three-frame design in `feature/pod`. No backend change.
4. Consumer booking and tracking. Drop the poll interval in the same pass.
5. Consumer Payments with expandable invoices.
6. Open tickets for the five gaps. Ship Call dialing natively and Chat pointed at
   the AI agent until the direct thread exists.
