# ADR-0025: Shop Orders Are Kept First, API Keys Become Short Sessions

**Status:** Proposed
**Date:** 2027-01-02
**Deciders:** Principal Architect, EM — Platform Core

---

## Context

Two ways for a merchant's own systems to send us orders did not work.

- **Shop webhooks (Shopify, WooCommerce).** An order that failed on our side was answered 200 and only logged, so it was lost. The same order sent twice became two shipments. A shop connected in the portal had no pickup address, so none of its orders could be booked.
- **API keys.** A merchant could make one, but nothing accepted it. The keys were derived from the clock and could be guessed.

---

## Decision

### Shop orders

1. The webhook stores the order, then answers 200. If it cannot store it, it answers 503 and the shop sends it again.
2. `connectors.incoming_orders` holds one row per order, unique by company, platform, shop and the shop's order id. A worker books it with an idempotency key made from the row's id, so a repeat is the same shipment.
3. A failure of ours is retried, from one minute up to an hour apart, for about a day. An order that cannot be booked as it stands waits for the merchant, who retries or removes it in the portal.
4. The order's contents are deleted once it is booked or removed.
5. Every booking, from a shop or not, stores the events that announce it in its own row (`pending_dispatch_events`, until now only for unpaid card orders). They are sent right after saving and dropped as they go out. What did not go out is tried again every 30 seconds for a day; after that it is only reported in the log, because nobody expects a driver for it any more.

### API keys

1. The gateway exchanges a key at identity for an access token that lasts two minutes, and forwards only that. Services check it like any other token and never see the key.
2. The token is in the name of the person who made the key. Its permissions are what the key was given, what that person has today and what any key may have (`rbac::API_KEY_SCOPES`), whichever is least. Its role is `merchant`.
3. The gateway lets a key reach a fixed list of shipment routes. Many routes ask only for a sign-in, so permissions alone would not be enough.
4. An accepted key is remembered for 30 seconds. That is how long a revoked key can go on working.
5. If identity cannot be reached, the key is refused with 503.
6. Keys have their own request limits, apart from the company's people.

---

## Consequences

- Keys made before this are switched off: they could be guessed, and none had ever worked.
- A key stops when its maker leaves the company. The merchant then makes a new one.
- A key that may create sees only the shipments its maker booked; a key that may only read sees the whole company's. This is the existing rule for people.
- The gateway now holds the internal secret.
- Release order: identity and order-intake, then connectors and the gateway, then the portals.

## Not decided here

- One shop per platform per company remains.
- Only `admin` and `tenant_admin` can make keys.
