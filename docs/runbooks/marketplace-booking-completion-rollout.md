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
3. `SERVICES__ORDER_INTAKE_URL` on carrier (the compose file and Helm values point it at the
   in-network order-intake service). Booking checks who owns the shipment first; if order-intake
   cannot be reached, creation fails closed with 503. The built-in default is localhost, so a
   container without the variable refuses every booking.
4. `MARKETPLACE__DISPUTE_WINDOW_HOURS` (optional): default 48, valid 1..=720. An out-of-range value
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

A carrier deployed before dispatch fails **every** booking creation with 503, not only assigns: the
hold route answers 404, which carrier treats as dispatch unavailable.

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
- [ ] On a truck job with a driver-app driver, fail a delivery, and on another booking drop the job.
      In both cases confirm the shipment is NOT offered to a platform driver (no gig offer, no
      auto-assignment) and its dispatch row stays `dispatched`.
- [ ] Resolve a dispute as `cancelled`, then use **Release shipment to dispatch** on the admin
      Marketplace page: the dispatch row returns to `pending`. While the driver's assignment is still
      active the release is refused with a message saying so.
- [ ] A shipment event redelivered from Kafka for a held shipment does not auto-assign a platform
      driver (the 90 s sweeper must skip it).

## 4. Ops notes

- A dispute resolved as **cancelled** KEEPS the shipment held in dispatch, because the cargo was
  already collected. The shipment stays held in dispatch until you release it here (Release shipment
  to dispatch). "Here" is the booking's row on the admin Marketplace page (needs carrier-management
  permission). A released shipment goes back to normal dispatch and may be auto-assigned to a
  platform driver. Disputed-cancelled bookings are excluded from the hold-release sweeper on purpose.
- The release is **refused while the driver's assignment is still active**. The way out is the driver
  dropping the job, or an admin pressing **Cancel Active Tasks** for that driver in the Dispatch
  console, then releasing again. That button cancels **all** of the driver's open tasks, not only this
  job. It does not end the assignment at once: dispatch's 90-second sweep closes an accepted
  assignment whose tasks have all ended (needs `DISPATCH__CLOSE_ASSIGNMENTS`, on by default). If the
  release is still refused after two minutes, also call `POST /v1/drivers/:id/cancel-assignment`. That
  call alone is not enough: the release is refused while the driver has an open task for the shipment.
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
except the two CHECK constraints (booking status and dispatch queue status widened), which are safe
to leave in place with 0 production bookings. Created Kafka topics are harmless and can stay.

**Check before relying on an image rollback:** the migration runner refuses to start a binary when
the database records a migration that binary does not contain. Previous carrier and dispatch images
may therefore fail at startup once 0008 / 0021 / 0022 are applied. This has not been rehearsed;
confirm it on a non-production database, or plan to roll forward.

Old dispatch code never picks up a `held` row, so free the shipments of ended bookings.

**Before rolling back (preferred):** use **Release shipment to dispatch** on each dispute-cancelled
booking. Rejected and merchant-cancelled bookings are released by carrier's sweeper. A release is
refused while the driver's assignment is still active: have the driver drop the job, or cancel that
driver's active tasks and wait two minutes (section 4).

**After rolling back:** edit the databases directly. **Every freed row becomes eligible for platform
auto-dispatch immediately**, including cargo that was already collected, so check each shipment first
and cancel rather than free any that must not move.

1. In the **carrier** database, list the ended bookings whose hold was never released:

```sql
SELECT shipment_id, id AS booking_id, status, dispute_outcome
  FROM carrier.marketplace_bookings
 WHERE status IN ('cancelled', 'rejected')
   AND hold_placed_at IS NOT NULL
   AND hold_released_at IS NULL;
```

2. In the **dispatch** database (a different database: do not join across them), paste those
   `(shipment_id, booking_id)` pairs into the list below. Matching the booking id as well stops a
   shipment that a newer booking now holds from being freed. It frees `held` rows, and `dispatched`
   rows only when the linked assignment is no longer `pending` or `accepted` and the driver has no
   open task for the shipment.

```sql
BEGIN;
UPDATE dispatch.dispatch_queue q
   SET status = 'pending',
       marketplace_booking_id = NULL,
       marketplace_assignment_id = NULL,
       dispatched_at = NULL
  FROM (VALUES
         ('<shipment_id>'::uuid, '<booking_id>'::uuid)
       ) AS ended(shipment_id, booking_id)
 WHERE q.shipment_id = ended.shipment_id
   AND q.marketplace_booking_id = ended.booking_id
   AND (q.status = 'held'
        OR (q.status = 'dispatched'
            AND NOT EXISTS (SELECT 1 FROM dispatch.driver_assignments a
                             WHERE a.id = q.marketplace_assignment_id
                               AND a.status IN ('pending', 'accepted'))
            AND NOT EXISTS (SELECT 1 FROM driver_ops.tasks t
                             WHERE t.shipment_id = q.shipment_id
                               AND t.status IN ('pending', 'in_progress'))))
RETURNING q.shipment_id;
-- Compare the returned ids with your list, then COMMIT (or ROLLBACK).
```

A listed row that is not returned is either still on a live assignment (end it first) or already
free. Bookings that are still live (pending, accepted, in transit) are not covered: their shipments
stay `held` or `dispatched` and need a case-by-case decision.

## 7. Operations cancel of an accepted booking

An accepted booking can be cancelled by operations before pickup:
`POST /v1/marketplace/bookings/:booking_id/admin-cancel` with `{"reason": "..."}` (needs
carrier-management permission), or **Cancel booking** on the admin Marketplace page.

### Deploy order

1. **Dispatch** (`POST /v1/internal/marketplace/holds/can-end`, same internal secret). Until it is
   deployed, carrier answers every cancel with 503 and changes nothing.
2. **Carrier** (migration 0009, additive columns only).
3. **Engagement** (the operations-cancel email to merchant and carrier). An older engagement emails
   only the carrier, with the ordinary cancellation wording, and does not say a refund is due.
4. **Admin portal**.

The image rollback caveat in section 6 applies to migration 0009 too.

### Using it

- The reason is required and is shown to the merchant and the carrier.
- **No money is refunded.** A captured payment is marked **Refund due** on the booking; refund the
  merchant by hand. The flag is not cleared by this code, so keep the record of refunds made.
  To list them, in the carrier database:

```sql
SELECT id, shipment_id, quoted_price_cents, payment_reference, admin_cancelled_at
  FROM carrier.marketplace_bookings
 WHERE refund_due ORDER BY admin_cancelled_at;
```

- Refused with a reason on screen:
  - a driver is still on the job: cancel the driver's job first (see section 4), then retry;
  - the driver already collected the cargo: the booking cannot be cancelled. Once it is in transit
    a dispute is the way to end it;
  - a driver is being assigned or the booking just changed: wait a minute, refresh and retry;
  - dispatch cannot be reached (503): nothing changed, retry later.
- If the notice says the shipment was not released, use **Release shipment to dispatch** on the
  row. The hold-release sweeper does not retry operations cancels.
- A released shipment goes back to normal dispatch and may be auto-assigned to a platform driver.

