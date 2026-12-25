# ADR-0020: Consumer Retry and Dead Letters

**Status:** Proposed
**Date:** 2026-12-01
**Deciders:** Principal Architect, Staff Engineer — Rust Platform, EM — Logistics Domain, Senior Rust Engineer — Payments, SRE Lead
**Implements:** [ADR-0006](0006-kafka-event-streaming-topology.md) section 6, for the shared consumer. That section was accepted in March 2026 and never built.

> **Load-bearing invariant.** An offset is committed only after its event was handled, or after its dead letter was acknowledged by the broker. Until one of those is true, the consumer does not move past the event.

---

## Context

`KafkaConsumer::run` logged a failed handler as "message not committed ... will be redelivered" and read the next message. It was not redelivered. The client's in-memory position had already moved on, and `commit_message` on the next success commits everything before it on that partition. The event was lost unless the process restarted before any later event on that partition succeeded.

Reproduced on rdkafka's in-process broker: three events, the first handler fails, the second succeeds. The committed offset is past the first event and it is never seen again. Non-UTF-8 and non-JSON payloads took the same path.

Handlers were written believing the opposite. The omnideliv courier consumer credits the vendor before advancing the order specifically "so the event will be retried". order-intake leaves a paid shipment's events unpublished "so Kafka redelivers".

### Where the shared consumer is used

Seven consumers, in three services. `dispatch`, `identity` and `pod` re-export the type and do not use it. About 30 other consumers have their own `StreamConsumer` loop and are not changed here (see "Not covered").

---

## Decision

### 1. Every failure ends on a dead-letter topic

`<source topic>.dlq`, one per source topic, holding the JSON envelope from ADR-0006 section 6. Differences from that schema: `original_key_bytes` is added, so a replay can restore the partition key, and `service_version` is dropped, because the library does not know it. The payload is base64 of the exact bytes received, so an unreadable one survives.

`error_type` is one of:

| Value | Meaning | Retried first |
|---|---|---|
| `InvalidPayload` | Empty, not UTF-8 or not JSON. The handler never ran | No |
| `PermanentError` | The handler returned `Permanent(..)`: wrong shape, missing field | No |
| `HandlerError` | Failed on every allowed attempt | By policy |
| `HandlerTimeout` | Still running when the budget ended. What it did before that is unknown | No |

If the dead letter itself cannot be published, the consumer seeks back to the event, waits a second and tries the **publish** again. The handler is not run again. That one partition waits, others continue. Waiting is right here: the alternative is losing the event, and a broker that refuses one small write is not going to accept the next one.

### 2. Retries are opt-in, per consumer

`KafkaConsumer::new` runs a handler once. `.with_retry(RetryPolicy::idempotent())` adds three retries, after 500ms, 2s and 8s (ADR-0006).

The default is off because a retry runs the handler again from the top. A handler qualifies only if **both** hold, for a failure at any line:

- **It does not repeat an effect**: no second credit, receipt or courier offer.
- **It finishes what the first run left undone.** "Already cancelled, nothing to do" is safe from duplicates and still loses the event that was never published. Worse, the retry reports success, so nothing reaches the dead-letter topic either.

### 3. One message may hold the loop for 240s at most

`max.poll.interval.ms` is 300s. Past that the member is expelled and another one runs the same event at the same time. The budget of 240s covers all attempts and backoff together. A retry whose wait would overrun it is not taken, and a handler still running at the end is dropped. The rest covers the dead-letter publish (about 10s) and the seek.

The budget is not divided per attempt. A slow attempt here is usually a payment gateway call, and cutting it off early to leave room for a retry would abandon a refund mid-flight and then repeat it.

A handler that hung past 300s used to be expelled, rejoin and run the same event again, indefinitely. It is now dead-lettered once.

### 4. Retries are inline, and keep order

A partition waits while its event is retried, about 10.5s for fast failures. Retry topics would let later events pass, and these consumers depend on order: `fieldops.courier` is a single partition so that `delivered` cannot overtake `collected`. A *dead-lettered* event is passed by. That is today's behaviour, now with a record.

A consumer reads its partitions one message at a time, so a retry also delays its other partitions.

### 5. Topics are pre-created with their settings

`create_dlq_topic` in `scripts/create-kafka-topics.sh` (there is no `kafka-init` container): one partition, `retention.ms` 14 days (ADR-0006 section 4), `max.message.bytes` 4 MB. `scripts/check-kafka-topics.sh` fails CI if a topic read through `KafkaConsumer` has no line there. It resolves service-local constants too, since `fieldops.courier` is not in `topics.rs`.

---

## Audit: which handlers are safe to run twice

Retries were enabled only on the rows marked **On**.

| Consumer | Retries | Finding |
|---|---|---|
| payments `pickup.captured` (driver ledger debit) | **On** | One transaction, version-guarded, skipped if the `pop_id` already has an entry |
| payments `intent.captured` (subscription) | **On** | Keyed on the intent id, one statement. Nothing after the save can fail the handler; tier sync has its own sweep |
| payments `shipment.cancelled` (refund) | **On** | Looks up a captured intent, records the obligation idempotently, swallows gateway failure. The refund sweep is the durable retry |
| omnideliv `fieldops.courier` | **On** | Repeated money when first audited. Safe since: the ledger refuses a second credit for a leg (PR 187), and the order is saved before anything is published or put on the timeline. (`order.delivered` was published before the save, and engagement does not deduplicate it.) Payments does a repeated capture, void or refund once. Remaining repeat: a second `refund_requested` timeline entry |
| omnideliv `intent.authorized/failed/refunded` | Off | **Repeats an effect.** `authorized` offers the job in field-ops, then saves the order. If that save fails, a second run offers it again (no unique key on offers). `failed` and `refunded` are safe |
| payments `pod.captured` | **On** (2026-12-24) | Receipt id is derived from the shipment, and COD row and driver debit are written once. `invoices.announced_at` and `cod_collections.announced` record each publish, so a repeat finishes it under the same event id. Was off: it repeated the receipt and lost `cod.collected` |
| order-intake `intent.captured/failed` | Off | **Does not finish.** `failed` saves `Cancelled`, then publishes `shipment.cancelled`; a second run sees it cancelled and reports success. An addendum settled by `captured` has the same shape for a crash before its trucks are offered. Main `captured` path resumes correctly, but republishes all three events if one failed |

What these already risk is not changed: a restart between the effect and the commit re-runs them today.

### What turns the rest on

| Consumer | Needs |
|---|---|
| omnideliv intents | An idempotent offer in field-ops for a (product, external_ref) already on offer |
| order-intake | Publish `shipment.cancelled` when the shipment is cancelled but unannounced, for example by an outbox row written with the save |

For order-intake the fix is an outbox: it writes, then publishes outside the transaction.

---

## Consequences

**Positive**

- A failed event is either handled or on record. It used to be neither.
- A poison message costs its partition one attempt, or about 10.5s with retries, and then is out of the way.
- A blip under 10s no longer loses a driver debit, a paid subscription or a refund.

**Negative**

- **An outage longer than the retries drains the backlog into the dead-letter topics.** Each event fails, is recorded, and is passed by. Before, they were lost, so this is better, but it needs a replay afterwards. Pausing consumption while a dependency is down is not built.
- **For consumers with retries off, a single database blip dead-letters the event.** They no longer get the accidental second chance of a restart before the next success.
- Dead letters hold personal data (names, phones, addresses) for up to 14 days. An erasure request has to account for them. Compliance to confirm.
- A dead letter can be published twice, if its acknowledgement is lost. The key `group:partition:offset` identifies it.
- A dropped handler stops at its current await, so a request it already sent may still complete. Money paths must not assume that a `HandlerTimeout` did nothing.
- A rolling deploy can wait up to 240s for a member that is mid-retry.

**Operating it**

- **Alert on the log line `event dead-lettered`** (error level, with group, topic, offset and reason) until a metric exists. `dead letter not published, holding the partition` means the consumer is blocked.
- **Do not replay by publishing to the source topic without checking who else reads it.** Every group gets the event again: `intent.captured` is read by payments, order-intake and business-logic, and `shipment.cancelled` by at least seven services. The envelope names the group that failed. Automated replay to one group (ADR-0006's `replay-dlq.sh`) does not exist.

**Rollout**

1. Run `scripts/create-kafka-topics.sh` on the broker, **before** the images.
2. Deploy payments, omnideliv and order-intake. No ordering between them.
3. `kafka-topics --describe` on one `.dlq` topic must show both settings. A topic auto-created earlier keeps the broker defaults and needs `kafka-configs --alter`.

Rolling back needs nothing: offsets are ordinary, and unread dead letters stay until they expire.

---

## Moved since (2026-12-22)

These left their own loops for the shared consumer, all with retries on. Group ids did not change.

| Consumer | What makes a repeat safe |
|---|---|
| order-intake status | The envelope id and time are kept on the timeline row. An event applies once, and an older one does not replace a newer status (`delivered` is exempt). Home shares are credited once by driver-ops |
| driver-ops `task.assigned` | Both inserts skip existing rows; the push is sent only by the run that created the task |
| carrier booking payments | Compare-and-set on the booking; a settled booking is left alone |
| payments `weight_discrepancy` | The adjustment takes the event id and is appended only if no invoice of the tenant has it |
| payments `customs_cleared` | Invoice id derived from the clearance and shipment; `invoices.announced_at` records the publish |

`scripts/create-kafka-topics.sh` must be run again before these images (rollout step 1).

### Dispatch (2026-12-22)

All of dispatch's consumers now use the shared one, with retries on. Group ids and topics did not change. `scripts/create-kafka-topics.sh` must be run again before the image.

| Consumer | What makes a repeat safe |
|---|---|
| `shipment.created` | The row and home requirement insert once. Only a row never offered, assigned, dropped, rescheduled or booked is broadcast or dispatched |
| `hub.shipment.dispatch_requested` | An answered event is recorded (`dispatch.handled_hub_dispatches`), so it books one carrier. A shipment somebody took after the request is left alone. A half-made assignment is dead-lettered, not made again |
| `shipment.cancelled` | Every statement is guarded by the state it changes |
| `job.dropped` | Only a new drop row moves anything, and never a dispatch made after the drop |
| task outcomes | One statement that closes only what is still open |
| `driver.available` | Only reading the queue fails the event; only a pending row is dispatched |
| `identity.user.created` | Insert that leaves an existing row alone |
| `compliance` | Atomic write that refuses a verdict no newer than the last applied (remembered 30 days) |

Limits:

- A booked hub carrier request is recorded after it is published. If that write fails, only the log says so, and a replay would book again. carrier does not deduplicate these requests itself.
- A hub request for a shipment dispatched after the hub asked books nothing. One dispatched before is an earlier leg, and Auto routing still books a carrier for the last one.
- `driver.available` and `compliance` read from the latest offset before. A partition with no committed offset is now read from the earliest.

### Tracking (2026-12-25)

delivery-experience now uses the shared consumer, with retries on. Its group id did not change, and it also reads `shipment.status_changed` (ADR-0023). It no longer reads `driver.location.updated`. `scripts/create-kafka-topics.sh` must be run again before the image.

| Consumer | What makes a repeat safe |
|---|---|
| delivery-experience tracking | Each event is one locked read-modify-write that sets the same values again; `shipment.created` inserts once; an announced change applies only if its version is newer |

An event for a shipment tracking does not have is dead-lettered at once: the same consumer reads `shipment.created`, so waiting on the event cannot help. An announced change is the exception, and is kept until the shipment arrives.

## Alternatives considered

| Alternative | Why not |
|---|---|
| Seek back and reprocess on error, no limit | A poison message blocks its partition forever, the problem that led to ADR-0006 section 6 |
| Dead letters in each service's database | Needs a table, migration and repository in every consumer, and fails together with the dependency most likely to have caused the failure |
| Retry topics (`.retry.5s`, ...) | Breaks per-entity order, and adds a topic and consumer per delay |
| One dead-letter topic per consumer group | Group ids come from environment variables, so the names would not be known when topics are created. The envelope carries the group |
| Retries on by default | Three of seven consumers would repeat an effect or hide a loss |
| Pause partitions and keep polling while backing off | Lifts the 240s limit, at the cost of tracking paused partitions through rebalances. Not needed for 10.5s of backoff |

---

## Not covered

- **The other hand-written `StreamConsumer` loops** (analytics, cdp, engagement, driver-ops, carrier, compliance, field-ops, marketing, webhooks, ai-layer, business-logic, promotions, parts of payments and order-intake) log the error and commit anyway. They lose the event just as surely. `order-intake` `partner_link` retries in place. The ones that carry money were moved first, then dispatch's (see above).
- **Panics.** A handler that panics still kills its consumer task until the process restarts.
- **Replay tooling and a dead-letter metric**, as above.
