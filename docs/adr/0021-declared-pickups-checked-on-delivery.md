# ADR-0021: Declared Pickups Are Checked on Delivery

**Status:** Proposed
**Date:** 2026-12-22
**Deciders:** Principal Architect, Staff Engineer — Rust Platform, EM — Logistics Domain
**Builds on:** [ADR-0015](0015-field-ops-platform-tier.md). field-ops stays product-neutral.

---

## Context

A job can consist of several pickups and one delivery. field-ops completes the assignment and settles the courier's ledger when the delivery is reported, while the offering product only accepts that delivery once its pickups are settled on its side. The two need to agree before money moves, and field-ops must not learn what a pickup is in any product.

---

## Decision

**The product declares, the platform records, and the product is asked only when something is missing.**

1. An offer may carry `pickup_refs`: opaque ids, at most 50, stored on each assignment like `external_ref`.
2. A collection of a declared ref is recorded on the claimed assignment, once. An undeclared ref reads as not found. A job that declared none records nothing. The `Collected` publish must succeed for the call to succeed, so the courier app's queue retries it.
3. On delivery, when every declared ref is recorded, nothing else changes and no call is made.
4. Otherwise field-ops asks the product which refs it still expects (`GET /v1/omnideliv/internal/orders/:id/outstanding-pickups`, 3 s timeout, a 60 s tenant-scoped token holding one permission).

| Answer | Result |
|---|---|
| None of the missing refs is expected, and something was collected | Delivered as normal |
| None is expected and nothing was collected | 409 `nothing_collected`, nothing written. The job ends through an exception |
| A missing ref is expected | 409 `pickups_outstanding`, nothing written |
| No answer | 503, nothing written, the app retries |

A product with no way to be asked keeps its missing refs outstanding.

Because the question takes time, completion is a conditional update of a still-claimed assignment. A retry of a completed delivery writes the ledger credit if the first attempt did not.

---

## Alternatives rejected

- **The product pushes a withdrawal when it refuses a pickup.** field-ops would never need to ask, but a lost push leaves the courier unable to finish.
- **Ask on every delivery.** Simpler to reason about, but every delivery would depend on the product being up.

---

## Consequences

- A delivery with a declared pickup never reported collected needs the product to be up. Every other delivery does not.
- Jobs offered before this change declare nothing and behave as before.
- Each product that declares refs needs a query route and a client in field-ops.
- omnideliv moves an order on when it is reported delivered and its last uncollected leg was refused.
- Whether a product should end a job by itself when nothing is left to collect is not decided here. Ops ends it.
