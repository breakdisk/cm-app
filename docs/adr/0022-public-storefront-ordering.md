# ADR-0022: Ordering from the Public Storefront

**Status:** Accepted
**Date:** 2026-12-24
**Follows:** ADR-0017 (vendor notification and table ordering), which left public ordering for later

## Context

A store's shared link shows its menu but takes no order. Ordering from it opens a path to
people who have no app and no prior relationship with the platform.

## Decision

- **Phone sign-in, no anonymous customer.** The menu is readable without signing in; an order
  needs a phone code. The courier has someone to call, and every order has an owner.
- **A switch per store, off by default.** An operator with `vendors:manage` turns it on.
  Checkout checks it for orders marked as from the web, not only the page.
- **A distance limit** between each store and the delivery point, 10 km by default and
  configurable. It applies to app orders too; dine-in is unaffected.
- **A limit of 2 unfinished cash orders per customer** when ordering from the web.
- **Cash on delivery only** on the storefront page.
- **One source for prices.** The delivery fee and currency shown on the page come from the
  settings checkout charges with.

## Consequences

- A web order is an ordinary order with `source = 'web'`; vendors and couriers see no difference.
- The open-order limit is a count read before the order is written, so two checkouts at the
  same instant can pass it together. It bounds routine misuse; it is not a strict quota.
- Card payment, saved addresses and several stores in one basket need their own decisions.
