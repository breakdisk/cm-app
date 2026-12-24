# Neighborhood stores: parcel-by-parcel delivery (first release)

Builds on `docs/superpowers/specs/2026-11-23-neighborhood-delivery-network-design.md` and ADR-0018. Where the two differ, this file wins for the first release.

## Owner decisions, 2026-12-22

1. A store has its own login with a store role, on a different email from its merchant login.
2. The first stores work parcel by parcel. No totes, seals, waves, map territories or COD. A COD shipment is refused.
3. A store earns a flat fee per delivered parcel, in the tenant's currency, paid weekly after finance approves.
4. The first driver earns a set pickup fee when the hub scans the parcel.
5. The pilot is one tenant that invites its own stores.

Still needed before launch, not before building: the two fee amounts, the pilot tenant, and Compliance, Legal and CISO sign-off.

## Flow

```text
hub admin assigns parcel to store ─ hub-ops ──sync──► dispatch: reserve job
parcel leaves the hub              hub-ops  custody → platform driver
store scans it in                  hub-ops  custody → store          job at_store
manager assigns parcels to a rider dispatch                          job assigned
rider scan-out at the counter      hub-ops  custody → rider          job out_for_delivery
delivered (POD)                    driver-ops event                  job delivered → store fee
failed, attempts left              driver-ops event                  job failed; store scans it back in
failed, last attempt / cancelled   job return_pending; hub scans it back → returned
```

Two rules hold throughout. Physical custody changes only on a scan. Money moves only on `job delivered` or on a finance action.

## Ownership

| Service | Owns |
|---|---|
| carrier | Store profile, append-only rates, apply and approve. Publishes `STORE_UPDATED` |
| dispatch | `partner_delivery_jobs`, reservation, batches, attempts. Publishes `PARTNER_JOB_CHANGED` |
| hub-ops | Store parcels and append-only custody events. Publishes `STORE_PARCEL_CHANGED` |
| payments | Store ledger and settlements |
| order-intake | Shipment status, from `STORE_PARCEL_CHANGED` |
| driver-ops | Rider tasks, delivery attempts, first driver's hub drop |

No service reads another's tables. Each keeps the projection it needs from events.

## Job (dispatch)

`reserved → at_store → assigned → out_for_delivery → delivered`

- `out_for_delivery → failed` while attempts remain, then `failed → at_store` when the store scans it back in.
- `out_for_delivery → return_pending` on the last attempt. Cancelling a job the hub still holds gives `cancelled`; any later cancel gives `return_pending`. `return_pending → returned` on the hub's scan.
- `assigned → at_store` when a manager takes a parcel off a rider before the scan-out.
- One open job per shipment (partial unique index). Every move is a conditional update on the expected state, so a repeated event changes nothing.
- The table follows the spec, with `tote_id` nullable, plus `currency TEXT NOT NULL` and `awb TEXT NOT NULL`. `rate_id` and both fees are copied at reservation and never re-read.

`POST /v1/internal/partner-jobs/reserve` (internal secret)

```text
{ tenant_id, shipment_id, awb, carrier_id, hub_id }
200 { job_id, status, max_attempts }          the same open job for the same store is returned again
409 { error: { code } }  store_not_active | store_at_capacity | no_rate | cod_not_supported
                         | shipment_busy (open driver task or another store) | shipment_not_eligible
```

Reservation locks the queue row if there is one and sets it to `partner_fulfilment`, a status no automatic assigner selects. Capacity is counted under a lock on the store's row.

`GET  /v1/partner-delivery/jobs` · `POST /v1/partner-delivery/batches { rider_user_id, job_ids }` · `POST /v1/partner-delivery/jobs/:id/unassign`

- A batch is at most 24 jobs, all `at_store` or `failed` and back in the store's custody, all belonging to `claims.pid`.
- The rider must belong to the store and have no active assignment.
- The store must be `active` or `paused`. A paused store gets no new parcels but finishes the ones it holds. A `suspended` or `offboarded` store cannot send out a batch (`store_not_active`); riders already out finish. Known gap: the hub has no recall for parcels a suspended store still holds.
- Delivery leg only. `payout_cents = 0` explicitly: NULL means something else.

## Custody (hub-ops)

`hub_ops.store_parcels`: current state per parcel. `assigned → in_transit → received → with_rider → delivered`; `with_rider → failed → received`; `return_pending → returned`; `missing` and `damaged` from any held state. A case stays open whatever happens to the job, except that a delivery closes it. The hub's return scan closes it as `returned` once the parcel is physically back; a parcel never found stays an open case.

`hub_ops.store_custody_events`: append-only, as `tote_custody_events` in the spec, keyed on `store_parcel_id`, `UNIQUE (store_parcel_id, client_ref)`. State and event are written in one transaction.

| Route | Caller | Effect |
|---|---|---|
| `POST /v1/store-parcels` `{ hub_id, carrier_id, awb, client_ref }` | hub | reserve, then `assigned`. Dispatch down → 503 "hold this parcel", nothing written |
| `POST /v1/store-parcels/dispatch` | hub | `in_transit` |
| `POST /v1/store-parcels/receive` | store | `received` (first time or back from a rider) |
| `POST /v1/store-parcels/release` `{ awb, rider_user_id }` | store | `with_rider`, only for the rider the job is assigned to |
| `POST /v1/store-parcels/return` | hub | `returned` |
| `POST /v1/store-parcels/:id/report` | store, hub | `missing` or `damaged`. Opens a case, moves no money |
| `GET /v1/store-parcels` | store, hub | A store sees its own only |

Every scan carries `client_ref` and `device_timestamp`. A repeated `client_ref` returns the original result. A store is always `claims.pid`, never a field in the request. A store sees AWB and state, never the merchant, contents or declared value.

## Ledger (payments)

`payments.partner_ledger_entries` as in the spec. First release writes `delivery_fee`, `failed_attempt_fee`, `adjustment` and `payout`, `earnings` bucket only.

- `delivery_fee` on job `delivered`, key `fee:{shipment}`. `failed_attempt_fee` only when the fee is above zero and `evidence_ok`, key `failfee:{job}:{attempt}`, since a returned shipment can go to another store as a new job. Dispatch sends `evidence_ok = false` on a `return_pending` that a cancel caused.
- `payments.partner_settlements`: one per store, currency and week. `draft → approved → paid`. Approver and payer are recorded. Each entry belongs to at most one settlement. `paid` needs a bank reference and writes the `payout` entry.
- Nothing pays out automatically. Nothing nets against the wallet, `vendor_ledger` or `DriverLedger`.
- Store: `GET /v1/partner-ledger/me`, `GET /v1/partner-settlements/me`. Finance: `GET, POST /v1/partner-settlements`, `GET /v1/partner-settlements/:id` with its entries, `POST /v1/partner-settlements/:id/approve`, `POST /v1/partner-settlements/:id/pay`.

## Store profile and rates (carrier)

A store is a carrier row plus `carrier.store_partner_profiles`, one-to-one. In the first release the tenant's admin adds it, so `origin_product` is `admin` and `origin_ref` the carrier id. Rates are append-only in `carrier.store_partner_rates`, one default rate per store, no territories.

- A store never takes part in ordinary carrier work: allocation, rate shopping, booking, marketplace and carrier lists leave it out.
- Status: `applied → active ↔ paused`, `active | paused → suspended → active`, any `→ offboarded` (final). `active` needs a location, a capacity, a rate in force and at least one `store_manager` member.
- Every change to profile, status or rate raises `version` by one and publishes `PARTNER_STORE_UPDATED` from an outbox, keyed by carrier id. A rate with a later `effective_from` is published when it takes effect.
- Currency comes from the token's tenant currency and is never defaulted or taken from the body.

| Route | Who |
|---|---|
| `GET, POST /v1/store-partners`, `GET, PATCH /v1/store-partners/:id` | tenant admin (`carriers:manage`) |
| `POST /v1/store-partners/:id/status` `{ status, reason }` | tenant admin |
| `GET, POST /v1/store-partners/:id/rates` | tenant admin |
| `GET, POST /v1/store-partners/:id/members` `{ user_id, role }`, role `store_manager`, `store_clerk` or `store_rider` | tenant admin |
| `GET /v1/store-partners/me` | the store, from its `pid`: own profile and current rate |

### Members and riders

- Linking a `store_rider` also makes them the store's rider in driver-ops, or dispatch refuses every batch with `rider_not_in_store`. Order: driver-ops, then identity, then carrier's own record. Each step is safe to repeat, so a half-finished link is finished by asking again.
- `POST /v1/internal/drivers/:user_id/partner` (driver-ops, internal secret) `{ tenant_id, carrier_id }`: sets `drivers.carrier_id` on an active driver of that tenant. Already this store: 200, nothing changes. 404 no such driver, 409 `other_partner` when another carrier or store has them, 409 `driver_busy` with an open assignment.
- `GET /v1/internal/partner-memberships/:user_id?tenant_id=` (identity, internal secret): `{ data: { carrier_id, role, status, user_active } }`, 404 without a membership. Read only. Carrier checks a manager with this before a store becomes `active`, never with the linking call, which would give a removed manager their access back.
- `GET /v1/store-partners/directory?q=&status=` (carrier): `{ carrier_id, name, status }`, at most 100, for tenant staff with `carriers:read`, `shipments:update` or `payments:reconcile`. Never a partner-bound token. The hub and finance screens choose a store from it.

## Store login (identity, landing, partner portal)

- `store_manager` and `store_clerk` are invited like a partner, on an email no other user of the platform has, and sign in through the partner option on the login page. A user holds store roles only, never together with `partner`, `merchant` or `admin`. A one-person shop holds both store roles.
- Sign-in for a store user without an active membership is refused with its own reason, since the token would have no `pid`.
- The partner portal shows a store user the store screens only, and a partner user the partner screens only, by permission. The services enforce the same.

## First driver's hub drop (driver-ops)

A normal booking gives one driver the pickup and the delivery. Bringing the parcel to the hub must end that driver's delivery leg, or the parcel can never be reserved for a store.

- Only in a tenant with at least one `active` store. Everywhere else nothing changes.
- The hub's inbound scan of a parcel whose pickup is done closes the open delivery task as `handed_to_hub`: not completed, not failed. It emits no delivery event and takes no POD or COD. The driver's assignment closes as for any finished work.
- The event is `HUB_PIECE_SCANNED_INBOUND`. In a tenant with an active store, `POST /v1/hubs/induct` publishes it too, since that scan creates the induction a store assignment needs.
- Dispatch does not count a `handed_to_hub` leg as open work: the shipment can be reserved at once, and the driver's assignment closes whether or not they ever tapped accept.
- A scan ends only a leg whose tasks were created before that scan happened, by the scan's own time. A later leg out of the same hub is ordinary work.
- The driver earns the pickup fee once per shipment, from `driver_ops.hub_drop_fees` (append-only: tenant, amount, currency, effective from), copied onto the task. No row means no fee, and a log line.

## Shipment status (order-intake)

For a shipment with an open store parcel, status comes from these events and not from `DELIVERY_FAILED`, which would end it on the first attempt.

| Event | Shipment |
|---|---|
| parcel `with_rider` | `out_for_delivery`, also from `delivery_attempted` |
| job `failed` | `delivery_attempted` |
| job `return_pending` after a last attempt | `failed` |
| parcel `returned` | `returned`, also from `failed` |
| delivered | as today, from the delivery event |

`POST /v1/internal/partner-jobs/:job_id/release` (internal secret) `{ tenant_id }`: hub-ops calls it when it reserved a job but could not write the parcel. A job still `reserved` becomes `cancelled` and the shipment is free again; repeating is harmless; any later state is 409. Dispatch refuses a reservation for a shipment it has already sent to a carrier (`shipment_busy`).

`reason` on a `return_pending` job is exactly `shipment_cancelled`, `missing` or `damaged` when it is not a last failed attempt. order-intake depends on these strings.

## Screens

Rules for all: phone first, usable one-handed at 360 px. Each scan makes one `client_ref` and one `device_timestamp`, at the scan, and a retry sends the same two. A scan is shown as done only after the service has answered. Every refusal code has its own plain sentence with the next step; an unknown one says the parcel was not recorded. Text goes through the portal's messages files. State is never shown by colour alone. No invented figures: an empty list says it is empty.

Scanning: a text field that keeps focus, for hand scanners and typing, plus a camera button where the browser has `BarcodeDetector`. No new library.

**Partner portal, store user**

| Screen | Who | Contents |
|---|---|---|
| `/store` Today | manager, clerk | Scan in (receive). Counts and lists by state: on the way, on the shelf, assigned, out, to go back to the hub. Report missing or damaged |
| `/store` Hand over | clerk | Choose the rider, see their assigned parcels, scan each out. A parcel of another rider is refused by name |
| `/store/riders` | manager | Riders, busy or free. Choose a rider, choose up to 24 shelf parcels, assign. Take back a parcel not yet scanned out |
| `/store/earnings` | manager | Balance per currency, entries, settlements with their entries and bank reference |
| `/store/settings` | manager, clerk | Profile, current rate (manager only), status with its reason. Read only: the tenant's admin changes it |

A user with both store roles sees everything. A suspended or offboarded store sees a notice, and what it holds.

**Admin portal**

| Screen | Permission | Contents |
|---|---|---|
| `/stores` | `carriers:manage` | List by status, add a store |
| `/stores/:id` | `carriers:manage` | Profile, status with reason, rates (history, add, start date), members (invite, link, riders). Shows what is still missing before the store can be active |
| `/hubs/:hubId` Store parcels | `shipments:update` | Assign by scan to a chosen store, scan out to the store, scan back in. Open missing and damaged cases |
| `/finance` Store settlements | `payments:reconcile` | Unsettled totals, draft, approve, pay with a bank reference, cancel, adjustments |

Suspending, offboarding, approving and paying ask for confirmation and name the store and the amount.

Needed for these: `rider_name` (first name and last initial) on `GET /v1/partner-delivery/jobs`, since a clerk may not list riders; and `GET /v1/partner-ledger/unsettled` for finance: `{ carrier_id, currency, entry_count, total_cents, oldest_entry_at }`.

## Events

All keyed by shipment id, except `STORE_UPDATED`, keyed by carrier id. Payloads are in `libs/events`. Consumers use the shared retrying consumer (ADR-0020) and must be safe to repeat.

| Topic | Producer | Consumers |
|---|---|---|
| `logisticos.partner.store.updated` | carrier | dispatch, hub-ops, driver-ops |
| `logisticos.partner.job.changed` | dispatch | hub-ops, payments, order-intake |
| `logisticos.hub.store_parcel.changed` | hub-ops | dispatch, order-intake |

One custody topic instead of the spec's four keeps each parcel's scans in order.

## Build order

1. This contract, topics, payloads, gateway prefixes.
2. In parallel: dispatch jobs; hub-ops custody; payments ledger.
3. carrier store profile and rates, after the partner identity change. Then store login (identity, landing, partner portal).
4. driver-ops and order-intake: attempts, first driver's hub drop, shipment status.
5. Store screens and admin screens.

Everything sits behind a store being `active`, so nothing changes for a tenant with no stores.

## Added 2026-12-23: second approver, and stop and return

### Second approver

A settlement is approved by someone other than the person who drafted it, and other than anyone who entered an adjustment it contains. The payer may be any of them.

- `POST /v1/partner-settlements/:id/approve` on a draft answers 409 `second_person_required` for those people. The zero-total refusal and "approving an approved settlement returns it" stay as they are.
- The database refuses it too: the settlement guard trigger raises on `draft -> approved` when `approved_by` drafted it or is the `actor_id` of one of its `adjustment` entries.
- There is no exception by amount or by role.

### Stop and return

Staff stop a parcel that is at a hub or a store. It is not a cancellation: `shipment.cancelled` is never published, so nothing is refunded and no other service reacts. The store earns no delivery fee.

`POST /v1/shipments/:id/stop-and-return` (order-intake), permission `dispatch:reroute`, never a partner-bound token.

    { reason_code, note? }
    200 { data: { held_by: "hub" | "store", status } }

- `reason_code`: `customer_request`, `merchant_request`, `wrong_address`, `unreachable`, `damaged`, `other`. `note` is at most 500 characters and required for `other`.
- The timeline is readable by customers and merchants, so it gets the reason code and never the note.
- order-intake refuses a shipment that has not reached a hub (`not_at_hub`: cancel it instead) or is finished (`shipment_finished`). Then it asks dispatch, which decides.

`POST /v1/internal/shipments/:shipment_id/stop` (dispatch, internal secret always enforced)

    { tenant_id, actor_id, reason_code, note?, at_hub }
    200 { held_by }     409 { error: { code, message } }

`at_hub` says that order-intake has the shipment as `at_hub`. In one transaction, under the queue row's lock:

| Open store job | Answer |
|---|---|
| none, `at_hub`, no driver, no carrier | `held_by: hub` |
| none, otherwise | 409 `not_at_hub`, `with_driver` or `with_carrier` |
| `reserved`, still at the hub | job `cancelled`, `held_by: hub` |
| `reserved` on the way, `at_store`, `assigned`, `failed` | job `return_pending`, `held_by: store` |
| `out_for_delivery`, or scanned out to a rider | 409 `with_rider` |
| `return_pending` | 409 `already_returning` |

Whole-home moves and marketplace bookings are `not_eligible`. A shipment cancelled the ordinary way is `shipment_finished`.

The stop reuses the cancellation's own transaction body: the queue row is `cancelled`, open offers close, a rider who has not scanned the parcel out loses the task, and `dispatch.shipment_cancellations` keeps every later path from dispatching it. The job's reason stays `shipment_cancelled`, which hub-ops and order-intake already read. `dispatch.shipment_stops` (append-only: shipment, tenant, actor, reason code, note, held by, time) is the audit record. Asking again returns the first answer.

Then order-intake writes the timeline with the actor and reason code: `held_by: hub` sets the shipment to `returned`; `held_by: store` leaves the status, and the hub's return scan sets `returned` as it does today. If order-intake fails after dispatch has answered, asking again finishes it.
