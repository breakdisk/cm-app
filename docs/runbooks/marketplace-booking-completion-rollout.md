# Marketplace booking completion — rollout runbook

Branch `feat/carrier/marketplace-booking-completion`. Spec:
`docs/superpowers/specs/2026-12-21-marketplace-booking-completion-design.md` (section 5.11).

A vehicle-marketplace booking holds its shipment in dispatch, is assigned to one of the carrier's
own drivers, finishes as `delivered` from the driver app or the portal, can be disputed by the
merchant and resolved by admin. This touches dispatch, carrier, engagement and three portals
(partner, merchant, admin). Hostnames, server paths and secret values are deliberately not in this
document: use the production compose app and your secret store.

## 0. Pre-flight configuration (before any deploy)

1. `LOGISTICOS_INTERNAL_SECRET` must be set, to the **same value**, on BOTH carrier and dispatch.
   The marketplace internal routes (`/v1/internal/marketplace/*`) always enforce the secret, even
   when `INTERNAL_AUTH_MODE=report`. Without it every hold/validate/assign returns 401 and
   bookings cannot be created (the merchant sees 503).
2. `SERVICES__DISPATCH_URL` on carrier (the compose file defaults it to the in-network dispatch
   service on port 8005). Confirm it is present in the deployed environment. Empty means booking
   creation fails closed with 503.
3. `MARKETPLACE__DISPUTE_WINDOW_HOURS` (optional): default 48, valid 1..=720. An out-of-range value
   falls back to 48 with a warning. The engagement email copy says "48 hours" literally, so
   changing this value also needs a copy change in `services/engagement` (event_consumer.rs).

## 1. Kafka topics

New topics: `logisticos.carrier.marketplace.booking.{delivered,cancelled,disputed,dispute_resolved}`
plus DLQs for the two driver-ops topics carrier now consumes
(`logisticos.driver.delivery.completed.dlq`, `logisticos.driver.pickup.completed.dlq`).

```
scripts/create-kafka-topics.sh
scripts/check-kafka-partitions.sh
```

Run both against the live broker. Green CI does not prove the topics exist there; the check script
is the authority (`--describe` can lie about partition 0).

## 2. Deploy order

1. **Dispatch first** (or together with carrier). Migrations 0021 (`held` queue state, hold
   columns) and 0022. Carrier's client requires `data.driver_id` in dispatch's assign response;
   carrier-first means assigns are treated as Unavailable and retried. That self-heals once
   dispatch is deployed, but rows can be flagged `DISPATCH_UNAVAILABLE` in the meantime.
2. **Carrier**. Migration 0008 (additive columns/tables plus two CHECK constraints), the
   driver-event consumer, the sweepers.
3. **Engagement** (merchant and carrier emails for the new events).
4. **Portals**: partner, merchant, admin.
5. After the final merge, trigger a full image build, because back-to-back merges cancel queued
   builds: `gh workflow run build-images.yml --ref master -f build_all=true`. Then pull and
   recreate the changed services in the production compose app, and confirm each running image
   carries the new code (grep a new route out of the binary; a green image build alone proves
   nothing).

## 3. Smoke test (demo tenant)

- [ ] Listing visible; merchant books it: carrier row `pending`, dispatch shipment shows `held`.
- [ ] A second merchant booking the same shipment gets 409 `ALREADY_BOOKED`, no pending row left.
- [ ] Partner accepts with a carrier driver: one assignment, payment captured once, both legs
      (pickup and delivery) appear in the driver app. Double-click Accept does not assign twice.
- [ ] Driver completes pickup (POP) then delivery (POD): booking becomes `delivered`.
      See the delivery PIN note below.
- [ ] Merchant disputes inside the window: booking `disputed`, emails sent. Admin resolves as
      `delivered` and, in a second booking, as `cancelled`.
- [ ] Outside-driver booking: partner uses the portal "mark delivered" button.
- [ ] Reject (and merchant cancel) of a pending booking releases the hold; the shipment returns to
      normal dispatch.
- [ ] A shipment event redelivered from Kafka for a held shipment does not auto-assign a platform
      driver (the 90 s sweeper must skip it).

## 4. Ops notes

- A dispute resolved as **cancelled** KEEPS the shipment held in dispatch, because the cargo was
  already collected. Ops must re-dispatch or cancel it from the Dispatch console. Disputed-cancelled
  bookings are excluded from the hold-release sweeper on purpose.
- Truck jobs pay the carrier driver `payout_cents = 0` on both legs, and no gig offer is broadcast
  for a held or marketplace row.
- Driver events for a disputed or cancelled booking are kept as evidence, not dead-lettered.

## 5. Delivery PIN (POD submit) finding

Pod requires a delivery PIN by default (`DELIVERY_PIN__REQUIRED`, default true). Submit logic
(`pod_service.rs`, `pin_requirement`):

- PIN supplied: checked.
- No live PIN row for the shipment and none supplied: **refused** (`RefuseNotIssued`, "not issued").
- Live PIN that reached the recipient (SMS sent, or shown to a non-driver caller): refused if
  missing.
- Live PIN whose SMS failed: waived on photo evidence, tagged `PIN_UNDELIVERED`.

Nothing in the marketplace path issues a PIN: PINs are issued by pod's `POST /v1/otps/generate`,
called by the customer app at booking and by the driver app at the door ("send code"). Order-intake
and carrier do not call it, and a merchant-portal truck booking has no customer-app step.

Consequence: a marketplace truck delivery is **not waived by default**. Until a PIN exists, POD
submit returns `RefuseNotIssued`, so the driver must tap "send code" in the driver app (this
creates the row). If the SMS provider is not configured or the send fails, the row is created as
undelivered and the delivery is then waived on photo evidence (`PIN_UNDELIVERED`); if SMS works,
the recipient receives the PIN and must read it to the driver. The smoke test must exercise this
on a real device. No code change was made in this task; if the owner wants truck deliveries
exempt, that is a pod policy change.

## 6. Rollback

Redeploy the previous images (carrier, dispatch, engagement, portals). Migrations are additive
except the two CHECK constraints (booking status and dispatch queue status widened), which
are safe to leave in place with 0 production bookings. Any shipment still `held` after a rollback
must be released by an operator (clear the hold in dispatch), otherwise old dispatch code will
not pick it up. Created Kafka topics are harmless and can stay.
