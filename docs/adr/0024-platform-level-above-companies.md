# ADR-0024: A Platform Level Above Companies

**Status:** Proposed
**Date:** 2026-12-27
**Deciders:** Principal Architect, EM — Platform Core
**Builds on:** [ADR-0016](0016-application-layer-tenancy.md)

---

## Context

Every sign-in belongs to one company. Nothing stood above companies: nobody could see them all, approve a new one, pause one or close one, except by editing the database.

The permission `tenants:manage` exists but is granted to no role on purpose, because a role belongs to a company and a company must not manage other companies.

---

## Decision

**Platform staff are not users of a company. They have their own table, their own sign-in and their own kind of token, and the gateway keeps the two kinds apart.**

### People and tokens

1. `identity.platform_staff` holds the people, with level `owner` or `reviewer`. A reviewer reads, approves with the standard plan and trial, and rejects. An owner does everything.
2. A platform token names no company (`platform: true`, nil company id) and holds only `platform:` permissions. No company role holds one of those, and a test keeps it so.
3. `validate_access_token`, which every service uses, refuses a platform token. Only identity's platform routes and the gateway accept it.
4. Sign-in is through Google with a verified address. The access token lives 15 minutes, and the sign-in ends 12 hours after it began, whatever is refreshed.
5. The person is read from the database on every platform request, so removing someone works at once. Adding them again gives a new id, which older tokens do not name.
6. At least one owner who has signed in always remains.

### Company states

1. The state (`draft`, `under_review`, `rejected`, `active`, `restricted`, `closed`) is worked out from the columns that existed plus new nullable ones. It is not stored, so the previous version of identity can read and write the new tables.
2. Every platform change locks the company's row, checks the state it starts from, and writes the change and its `platform_log` row in one transaction. Company admins cannot read that log.
3. New companies wait for approval only while the switch `review_new_companies` is on. It is off at first, so sign-up works as before.
4. Saving a company's details never writes its state.

### Applying a state

1. Identity publishes restricted and closed companies as one Redis hash: after every change, at start and every minute. The whole hash is replaced in one step, so a lost Redis is right again within a minute.
2. The gateway reads it on every company request. **Closed:** 401, which apps and portals already treat as the end of the session. **Restricted:** the listed requests that start new work answer 403, everything else works, so accepted deliveries are finished.
3. If Redis cannot be asked, requests pass, as they do for the rate limit. A company state is a business rule, and an outage must not stop drivers.
4. Shop orders reach connectors without a token, so connectors asks identity for the company's standing and keeps the answer for a minute.
5. Company sessions are renewed when Redis cannot be asked about an ended sign-in. Platform sessions are not.

### A company's first admin

1. An owner may invite an admin (`tenant_admin`) into a company that is active or restricted and has none: no active user with the role `admin` or `tenant_admin`. The invitation is the ordinary one (7 days, one use, exactly that address) and needs a reason.
2. An invitation the platform sent stops counting once the company has an admin, however that admin came, or once the address belongs to active platform staff. This is worked out on every read.
3. A new link and a cancellation are the platform's too. A new link makes the invitation the platform's, whoever had sent it, and is refused while another admin invitation is open. Once the company has an admin, the platform can cancel only an invitation it sent.
4. The company's audit log names `CargoMarket` as the sender. The person, the address and the reason are in `platform_log` only.

---

## Alternatives

- **A platform role inside a special company.** Every service would have to know that company, and any place that forgets would treat it as an ordinary one.
- **Checking the state in each service.** Seventeen services would each need the rule. The gateway already sees every request that carries a token.
- **Putting the state in the token.** A restriction would then work only after the token is renewed, up to an hour later.

---

## Consequences

- The gateway has to run the new version before the first platform sign-in.
- The list of requests that start new work lives in the gateway (`company_gate.rs`). A new route that creates orders, bookings or people has to be added there.
- Going back to the previous identity, in this order:
  1. Put the gateway back, otherwise the last published list stays in force.
  2. Move the row for version 24 out of `identity._sqlx_migrations`. The previous version does not start while the table lists a migration it does not contain. Put the row back before the new version returns.
  3. Put identity back. A company under review is an ordinary draft for it.
- States apply to requests and shop orders. Scheduled work is not affected.
- Customers and drivers of a restricted company can still sign in, also for the first time: accepted deliveries need them. New orders are what stops.
