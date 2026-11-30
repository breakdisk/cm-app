# ADR-0018: Neighborhood Retailer Delivery Network

**Status:** Proposed
**Date:** 2026-11-23
**Deciders:** Principal Architect, PM — Logistics Operations, PM — Partner & Carrier, PM — Payments & Billing, EM — Logistics Domain, CISO, Compliance & Legal Counsel
**Design:** [Neighborhood Delivery Network](../superpowers/specs/2026-11-23-neighborhood-delivery-network-design.md)

> **Load-bearing invariant.** Every parcel has exactly one accountable party at every moment, and that party changes only on a recorded two-sided scan. Money, liability, customer tracking and dispute handling are all derived from that record.

---

## Context

We want OmniDeliv vendors to earn additional revenue by delivering LogisticOS parcels in their own neighborhoods. The hub sorts parcels into labelled bags, the platform moves those bags to stores, and each store's riders complete the last mile.

Reading `origin/master` at `bb8d9519` shows the operating pieces mostly exist but cannot be combined safely:

- A `partner` token can read tenant-wide shipments and wallet data, and the driver manifest has no permission check.
- JWTs carry no partner identity.
- Dispatch cannot give one rider a multi-stop batch. `quick_dispatch` is single-stop, and route assignment emits no `TASK_ASSIGNED`.
- Nothing closes an accepted driver assignment, and a unique index allows only one active assignment per driver.
- Four automatic assigners can take any pending shipment.
- Shipment status becomes `out_for_delivery` when dispatch is *requested*.
- Coordinates carry no quality marker.
- There is no territory, tote, per-store cash liability, or partner ledger.

**Since then (Phase 0, on master and deployed 2026-11-24 with all flags off).** These changes are built: the `pid` claim and `identity.partner_memberships`, partner-scoped reads, the manifest permission check, the `completed` assignment state, and the geocoding quality marker. Merchant and customer shipment lists are limited to the caller's own bookings, independent of any flag. Partner reads are only scoped once enforcement is on (runbook step 6). The 2026-11-30 audit found one exposure Phase 0 does not close: `driver` and `readonly` tokens still list every shipment in the tenant. The decision log is `docs/superpowers/plans/2026-11-23-neighborhood-network-phase-0-decisions.md`; the rollout is `docs/runbooks/neighborhood-phase-0-rollout.md`.

---

## Decision

### D1. A vendor participates through a linked carrier profile

An enrolled vendor gets a `Carrier` plus a `store_partner_profiles` row, linked by opaque `origin_product` and `origin_ref`. Carrier does not know what an OmniDeliv vendor is. A future retailer from another product is onboarded with data, not DDL.

### D2. Hub-ops owns territories, waves, totes and custody

The tote trip is a new aggregate modelled on `Pallet`, separate from the permanent `tote_assets` record and from single-use serialized `security_seals`. Custody is an append-only event log with dual timestamps and a `client_ref` for offline replay. Territories are versioned PostGIS `geometry` polygons with effective dates, and may not overlap in area within a hub. They are edited with Terra Draw on the existing Mapbox GL stack.

### D3. Partner identity is an explicit membership and a `pid` claim

`identity.partner_memberships` is the source of truth. `Claims.pid` is issued from it, and repositories filter on it at the application layer. This adopts ADR-0013's `pid` and replaces its RLS mechanics with ADR-0016's model.

A partner-role token (`partner`, `store_manager`, `store_clerk`) with no `pid` fails closed only once `AUTH__ENFORCE_PARTNER_SCOPE` is on in every service that reads partner scope. Before that it is logged (`partner_scope_missing_pid`) and left unscoped, so existing sessions survive the backfill. A service that is first built for partners refuses a missing `pid` unconditionally, without reading the flag; carrier's store routes are the first case. A user whose memberships are all suspended is refused a token.

Only a user whose platform roles all fall within `partner`, `store_manager`, `store_clerk` and `driver` can hold a membership, and token permissions come from the user's roles, not the membership's. This means an OmniDeliv vendor's merchant login cannot become a store manager as things stand; see *Open before acceptance*.

### D4. Store-bound parcels live in a separate dispatch table

`dispatch.partner_delivery_jobs` holds store work, and the queue row moves to `partner_fulfilment`. Automatic assigners only read `pending`, so exclusion is structural. Any assigner added later inherits it without a guard.

### D5. Reservation is synchronous and everything downstream is event-driven

A sorter needs an immediate answer before bagging a parcel, so hub-ops reserves through an internal dispatch endpoint. If dispatch is down, the parcel is held. It is never bagged on a guess. All later state changes flow over Kafka and are idempotent.

### D6. Batch assignment is a new path

One route, N stops, one assignment, and one delivery-only `TASK_ASSIGNED` per stop, with an explicit `payout_cents = 0`. The existing `quick_dispatch` and offer paths are not widened.

A store's non-final failed attempt publishes `DELIVERY_ATTEMPTED`, because `DELIVERY_FAILED` makes a shipment terminal. Only the final attempt publishes `DELIVERY_FAILED`. Behavior for non-partner tasks does not change.

### D7. Assignments gain a `completed` state

This fixes a platform-wide defect and is a prerequisite here. Closing is derived on the server from task outcomes, and `cancel_route` closes its assignment too. Readers ship before writers: an image older than `83045370` reads an unknown status as `Pending`, which looks active. From `83045370` on, an unknown status reads as `Cancelled`, never as active. The writer runs behind `DISPATCH__CLOSE_ASSIGNMENTS`. Each assignment records `expected_tasks` in the same INSERT that creates it, and the close compares finished tasks with that count. `drivers.active_route_id` has no production writer and stays unwired, because writing it would make `go_offline` and `set_status` start refusing riders.

### D8. Only a physical release makes a store parcel `out_for_delivery`

`logisticos.hub.tote.piece_released` drives the flip. No `ShipmentStatus` is added.

### D9. Partner money is a separate append-only ledger

`payments.partner_ledger_entries` separates `earnings` from `cod_held`, with a unique idempotency key on every entry. It is independent of `vendor_ledger`, `DriverLedger` and tenant wallets. Payments learns which shipments are partner jobs from `logisticos.partner.job.changed`, and posts collected cash to the store in the `reconcile_cod` transaction. Riders are paid by their store.

### D10. A claim never moves money, and silence never moves parcels

Discrepancies open cases, and charges post only on ops resolution. A store that has not confirmed a wave receives nothing. A store that goes quiet after receiving is escalated to a human and physically recalled.

### D11. Stores see the minimum

Stores never see merchant identity, parcel contents, or declared value. Recipient contact details are limited to active assigned work and are audit-logged.

### D12. Contracts come first, on the existing conventions

New endpoints go into the existing OpenAPI 3.1 files under `/v1`, reusing `PaginatedResponse` and the `AppError` body. Tenant and partner identity always come from the JWT. Commands use `Idempotency-Key` and `expected_version`. Offline physical scans use `client_ref` and are not version-checked, because they record something that already happened.

### D13. Stop order sits behind a replaceable engine

A `StopSequencer` starts with road-distance nearest-neighbor from the store, capped at 24 stops by the Mapbox Matrix limit, and degrades to straight-line distance if routing fails. Manual reorder and a locked next stop are supported, and every sequence is kept.

### D14. Timers are configuration, and recovery is human

Each owning service stores its rules and an append-only escalation log. Clocks anchor to wave deadlines. Alerts group by tote or batch. A timer never reassigns a parcel a store is holding.

### D15. Location quality gates only the store network

Geocoder results normalize to a quality level through a provider adapter, and unknown values fail closed. Existing dispatch is not gated, because every existing shipment starts as `UNKNOWN`. A pin the customer drops overrides the geocoder and is recorded with `source = customer_pin`. Eligibility is an allow-list: listed quality levels or `customer_pin` qualify, and anything else, including a level added later, does not.

### D16. Proof ownership is verified against the booking, and fails closed

POD initiate, POP initiate and the delivery PIN only proceed on an order-intake answer that names the caller's tenant. A foreign or missing shipment returns 404. An order-intake outage, a timeout, a malformed answer, or a missing `tenant_id` returns 503, and nothing is written. A foreign proof row is not inert: it publishes milestones, and order-intake's `status_consumer` moves shipments by id. The cost is platform-wide coupling. While order-intake is down, POD and POP sync stalls in the driver app's queue, with no evidence lost. Who wrote a row first never decides ownership.

---

## Alternatives considered

**New delivery domain inside OmniDeliv.** Rejected. It would rebuild dispatch, POD, COD, SLA and custody for a second time, and would tie the network to one product.

**Vendors as field-ops couriers.** Rejected. Field-ops allows one live claim per courier, has no owner above the courier, and has no batch or store-level liability.

**Flags on `dispatch_queue`.** Rejected. It needs a guard in four assigners today and silently fails when a fifth is added.

**Reusing `quick_dispatch` for hub-out.** Rejected. It requires a `pending` row, adds a pickup leg at the merchant's address, and applies gig pay.

**Tote-level receipt on seal scan.** Rejected. An intact seal cannot prove what was packed, so liability would rest on no evidence.

**MapLibre for the territory editor.** Not adopted. Every map-using portal runs Mapbox GL, so this would add a second map stack for one screen. Terra Draw supports both if the platform later moves.

**A central SLA engine in `business-logic`.** Not adopted for now. Its trigger entity is a stub and its scheduler ticks hourly.

**A new portal and app.** Rejected. Partner Portal and the Android app already cover these roles. A separate app adds distribution and offline work with no capability gain.

---

## Consequences

**Positive**

- Phase 0 closes live partner data exposure and frees riders after completed jobs, regardless of whether the network ships.
- The network extends to non-OmniDeliv retailers through data.
- Every parcel and every unit of money can be traced to a scan.

**Negative**

- The work touches identity, carrier, hub-ops, dispatch, driver-ops, order-intake, payments, engagement, three portals and the Android app.
- Stores become a new operational dependency, so fallback paths must stay healthy.
- Sharing recipient data with independent stores creates data-protection obligations that need legal review: the UAE PDPL for the pilot, and the Philippine Data Privacy Act wherever the network later runs there. Legal to confirm.
- Dispatch still reads `driver_ops` across schemas to validate riders. This follows the existing pattern and remains accepted debt.
- Dispatch's assignment close reads `driver_ops.tasks` in the shared `svc_driver_ops` database (precedent: `dispatch_queue_repo.rs`), which couples dispatch to that table's layout. The expected task count recorded on the assignment is what keeps the close correct as job shapes change: finished tasks are compared with what dispatch emitted, not with a shape inferred from route stops.

**Rollout traps**

- Enforcing `pid` before backfill and one full token lifetime locks out every existing partner.
- Removing partner `payments:read` before moving the Payouts page breaks that page.
- New Kafka topics must exist on the broker before consumers depend on them.
- PostGIS has not been used in the hub-ops database and must be verified before its first migration.
- Images older than `83045370` read unknown assignment statuses as `Pending`, so the `completed` reader must be on every dispatch replica before `DISPATCH__CLOSE_ASSIGNMENTS` is turned on. A rollback below it turns the flag off first.
- `AUTH__ENFORCE_PARTNER_SCOPE` is read once per process, so all eight services that read it must restart together.
- `COD_COLLECTED` carries the `CodReconciled` shape, not the shared `CodCollected` type.

---

## Prerequisites outside this codebase

- `cargomarket.net` must be released from registrar `clientHold`.
- Twilio must be configured for PIN delivery.
- The Mapbox account must be confirmed for permanent geocoding, because results are stored but `permanent=true` is not sent today.
- Compliance and Legal Counsel must review the store agreement, rider status and permits, and data sharing for the UAE pilot.

---

## Open before acceptance

This ADR stays **Proposed** until each of these is decided and recorded here:

1. **The vendor-to-store login model.** Either the store gets a separate login with store roles, or one user holds both merchant and store-manager roles and the rules for that are defined. Today a merchant user cannot hold a membership (identity answers 409), and a `pid` would hide the merchant's own bookings. This blocks Phase 1 Task 1.5.
2. **Fees and currency.** The store fee and the failed-attempt fee need finance's AED cost per parcel. Currency must be carried from reservation onward (`ReserveJob` has no currency field today). This blocks the Phase 1 gate and Phase 4.
3. **Sign-offs** from Compliance and Legal Counsel and from the CISO.
4. **The `driver` and `readonly` shipment list**: narrow it to the caller's own work, or accept the exposure in writing.
