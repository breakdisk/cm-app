# ADR-0023: order-intake Announces Every Shipment Status Change

**Status:** Proposed
**Date:** 2026-12-25
**Deciders:** Principal Architect, EM — Logistics Domain
**Builds on:** [ADR-0018](0018-neighborhood-retailer-delivery-network.md), [ADR-0020](0020-consumer-retry-and-dead-letter.md)

---

## Context

order-intake works out a shipment's status from sixteen topics, with rules for event order, tenants and parcels a neighborhood store carries. delivery-experience, which customers see, worked out its own from ten topics. The two drifted: a balikbayan box read "picked up" for its whole voyage, and a store delivery read "failed" after the first of several attempts and never the return.

A failed tracking handler also lost its event, because the offset was committed either way.

---

## Decision

**order-intake announces each status change on `logisticos.order.shipment.status_changed`, and tracking shows what is announced.**

### Announcing

1. `order_intake.shipment_events`, the timeline, is the outbox. A status change and its timeline row are one transaction, whichever path makes the change. Cancelling, rescheduling, the unpaid-booking sweep and the manual override did not do this and now do.
2. A plain save of a shipment cannot change the status of an existing row. Only `save_status` and the statements that also write the timeline can. A test refuses a new statement that does one without the other.
3. A relay sends unsent rows whose status differs from the one before, oldest first, keyed by shipment. A row is marked once the broker has it, so a crash in between sends it again under the same id and version.
4. `version` is the row's sequence number. Rows of one shipment are written under its lock, so a higher version is a later change.
5. `reason` is a fixed code. Text that staff typed stays in order-intake.
6. The two rows written at booking are not announced: `shipment.created` and `shipment.confirmed` already do that, and an unpaid booking holds those back.

### Tracking

1. A change is applied when its version is newer than the last one applied. That covers both a repeat and a late arrival.
2. From the first announcement on, the announced status is the authority, also over a finished one. Driver events then add only what they alone know: the driver, the photo and recipient, the reason an attempt failed. Before the first announcement they move the status as they always did, so either service can be deployed first.
3. One exception: when a driver drops the job, order-intake's status does not change. Tracking takes that driver off and shows the next one from the driver events.
4. A change for a shipment tracking does not know yet waits in `tracking.early_status_changes` and is applied when `shipment.created` arrives. Changes that wait more than 30 days are deleted.
5. No status word is added, because installed apps would not know it. Hub and customs steps read `in_transit`, and the history line names the step.
6. Tracking uses the shared consumer with retries. Every handler is a locked read-modify-write that sets the same values again, and `shipment.created` inserts once, so a repeat is safe.

---

## Alternatives rejected

- **Tracking reads the missing topics too.** No new event, but it copies order-intake's ordering and store rules, which is how the two drifted.
- **Tracking asks order-intake on each view.** Always right, but customers lose tracking whenever order-intake is down.
- **A database trigger as the outbox writer.** Cannot be forgotten, but it hides a business event in the schema and does not know the reason or the actor.

---

## Consequences

- A new status reaches customers when order-intake sets it. Tracking logs one it does not know and keeps the last it understood.
- Customers see a change after the relay's next pass, about a second.
- Both topics (`status_changed` and its `.dlq`) must exist before the services start.
- order-intake's migration marks existing rows as sent, so history is not replayed.
