# Neighborhood network Phase 0: rollout runbook

Phase 0 binds partner tokens to one partner (`pid`), scopes partner reads to that
partner's rows, and lets a finished rider receive new work. It is rolled out behind
three flags, all default `false` and all set explicitly in `docker-compose.yml`:

| Flag | Services | Effect |
|---|---|---|
| `AUTH__ENFORCE_PARTNER_SCOPE` | order-intake, dispatch, driver-ops, hub-ops, payments, analytics, delivery-experience, pod | Refuse a partner-role token that has no `pid` (403 `PARTNER_CONTEXT_REQUIRED`). Read **once per process**. |
| `DISPATCH__CLOSE_ASSIGNMENTS` | dispatch | Write `completed` assignments when a rider's work finishes. |
| `MAPBOX__PERMANENT_GEOCODING` | order-intake | Send `permanent=true` to Mapbox. Only after the account is confirmed for it. |

Each service logs its effective value once at startup (`partner_scope_enforced`,
`close_assignments`, `permanent_geocoding`). Check them after every deploy.

Every step needs the owner's go-ahead. Do them in order and do not skip ahead.

`AUTH__ENFORCE_PARTNER_SCOPE` is now `"${AUTH__ENFORCE_PARTNER_SCOPE:-true}"` in
`docker-compose.yml`, and `DISPATCH__CLOSE_ASSIGNMENTS` is
`"${DISPATCH__CLOSE_ASSIGNMENTS:-true}"`: both are on unless the deploy env sets them
to `false`. `MAPBOX__PERMANENT_GEOCODING` is still literal `false`. Dokploy regenerates the compose file from git on
every deploy, so a flag edited only on the VPS reverts at the next deploy.

## Progress (production)

| Step | Done | Notes |
|---|---|---|
| 1 | 2026-11-24 | All images deployed, flags false |
| 2 | 2026-11-24 | `inserted=37`, all ATLAS CARGO USA |
| 3 | 2026-11-30 11:38 UTC | `inserted=3`, `unmatched_users=0`; the step 5(a) query returns 0 |
| 4 | 2026-11-30 12:40 UTC, smoke test still owed | The owner chose to apply `--riders` before the phone smoke test (development environment). `inserted=3`, all ATLAS CARGO USA riders, role `store_rider`. A static check found that the only driver-app call a `pid` now refuses is the hub-transfer AWB lookup, which riders could not complete anyway. Roll back a rider by **deleting** their membership row; a suspended row refuses them a token |
| 5 | skipped by the owner | Development environment. Check (a) was clean; the log window was only about 30 minutes |
| 6 | 2026-11-30 12:09 UTC | All eight recreated together, with images unchanged. Seven log `partner_scope_enforced: true`; pod reads the flag but logs its mode only from PR #181 |
| 7 | 2026-11-30 12:37 UTC | Precheck 0, dispatch migrations at 20, image unchanged; logs `close_assignments: true` |
| 8 | n/a | No link has needed repair |
| 9 | 2026-11-30, partly | The owner signed in as the ATLAS partner user and saw the 37 shipments. Not yet checked: a bound rider signs in, finishes a job and receives another; and a partner can't read another partner's data |

## Steps

1. **Deploy all images with all three flags `false`.** Nothing changes for users.

   **Roll order-intake first, then pod.** pod verifies shipment ownership against
   order-intake (the internal billing response carries `tenant_id`) and refuses
   what it cannot verify: POD initiate, POP initiate and delivery PINs return
   503 when order-intake is down, times out (5 s), returns 5xx or a malformed
   body, returns no `tenant_id`, or when `SERVICES__ORDER_INTAKE_URL` is unset.
   A shipment that is missing or another tenant's is a 404. Nothing is recorded on
   a refusal.

   Before rolling pod, confirm from inside the network that the new order-intake
   returns the tenant (any real shipment id):

   The service images have neither `wget` nor `curl`, so call order-intake's
   container address from the VPS host itself:

   ```
   IP=$(docker inspect logisticos-order-intake --format '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' | awk '{print $1}')
   SID=$(docker exec logisticos-postgres psql -U logisticos -d svc_order_intake -tAc "select id from order_intake.shipments order by created_at desc limit 1")
   curl -s "http://$IP:8004/v1/internal/shipments/$SID/billing"
   ```

   The JSON must contain `"tenant_id":"<uuid>"`. If it does not, order-intake is
   still the old image: do not roll pod yet.

   After the roll, the other checks that proved step 1 on 2026-11-24:
   - every touched service logs `partner_scope_enforced: false` (dispatch also
     `close_assignments: false`, order-intake `permanent_geocoding: false`);
   - migrations reach identity 18, dispatch 20 (in `svc_driver_ops`), order-intake 26, pod 9;
   - consumer groups `dispatch-dev-task-outcome` and `order-intake-dev-partner-links`
     are registered (`kafka-consumer-groups --list`);
   - the gateway answers `/health` 200 and protected routes 401.

   **If the order is wrong** (pod rolled first), driver POD/POP sync stalls with
   503s and drains on its own once order-intake is up: the driver app queues both
   in `OutboundSyncWorker`, retries with backoff (capped at 5 min, never dropped)
   and `device_timestamp` was taken at capture, so nothing is lost, only delayed.
   The same applies to any later order-intake outage: POD/POP sync stalls, queued
   on the device, no loss.

   pod's migration `0009` (per-tenant shipment uniqueness) is safe in any order:
   the new indexes are weaker than the old ones, and both upserts conflict on
   `(id)`.

   **Behaviour changes at deploy, not behind a flag:**
   - The hub-ops POP gate (container/pallet loading and inbound scans) was failing
     closed with a 500, because pod's `pop-status` answered 400 to every request
     (repeated `shipment_ids` could not be parsed). It now evaluates for real, so a
     shipment without a completed POP is refused with 422 where before every load
     errored. Expect refusals to appear that were previously masked as errors.
   - `pop-status` and `pop-evidence` require `tenant_id`; hub-ops, delivery-experience
     and the admin portal BFF send it. All images must be deployed together.

2. **Run the links backfill first.** `scripts/backfill/partner-shipment-links.sh`
   as a dry-run, review the counts with the owner, then `--apply`. Check the
   inserted row count against the dry-run's `would_insert`.

3. **Only then run `partner-memberships.sh`** (dry-run, review, `--apply`). The order
   is not cosmetic: a `pid` takes effect at the user's **next login or refresh**, not
   at enforcement. From that moment the partner sees only linked shipments, so
   memberships before links blank their shipment list.

   Review the dry-run's `unmatched_users` list with the owner before `--apply`.
   Each listed user holds a partner role but matches no carrier's `contact_email`,
   so no membership is created for them and step 6 locks them out. Fix the email
   on the user or the carrier and re-run the dry-run, or have the owner accept the
   lockout for that user in writing.

4. **Do not run `--riders` until one rider has been smoke-tested end to end**
   (sign in, receive a job, finish it, receive another). Binding riders changes
   what their tokens can read. A user whose memberships are all suspended is
   refused a token (403 `PARTNER_MEMBERSHIP_INACTIVE`) at their next login or
   refresh; they do not fall back to a tenant-wide driver token.

5. **Wait one full token lifetime.** The minimum is one access-token lifetime
   (`AUTH__JWT_EXPIRY_SECONDS`, 3600 s today). By then every token issued before
   step 3 has expired, and refreshes have reissued them with a `pid`. Prefer a full
   day (`AUTH__REFRESH_TOKEN_EXPIRY_SECONDS`, 86400 s), so that check (b) sees a
   normal day's partner traffic. Then run both checks. Both must be clean.

   a. **Nobody is left without a membership.** This is the check that matters,
      because it also catches partners who did not log in during the wait. Run it in
      `svc_identity`. It must return no rows, or only rows the owner accepted at
      step 3:

      ```sql
      SELECT u.tenant_id, u.id, u.email, u.roles
        FROM identity.users u
       WHERE u.is_active
         AND u.roles && ARRAY['partner', 'store_manager', 'store_clerk']::text[]
         AND NOT EXISTS (
               SELECT 1 FROM identity.partner_memberships m
                WHERE m.tenant_id = u.tenant_id
                  AND m.user_id   = u.id
                  AND m.status    = 'active');
      ```

   b. **No live session still lacks a `pid`.** Look for zero `partner_scope_missing_pid`
      lines across all eight services for the whole wait. `docker logs` only covers
      the current container, so first confirm none of the eight was recreated during
      the wait (`docker inspect -f '{{.Created}}' logisticos-<svc>`). If one was, the
      wait starts again from that time. Silence alone is weak evidence: it can just
      mean no partner logged in, which is why check (a) comes first.

6. **Set `AUTH__ENFORCE_PARTNER_SCOPE=true` on all eight services and restart them
   together.** The value is read once per process, so a partial flip leaves some
   services enforcing and others not. Confirm from the startup logs that every
   service reports `partner_scope_enforced=true`.

   The carrier service does not read this flag. Phase 1's store routes live there,
   so they must refuse a partner-role token without a `pid` whatever the flag says.

7. **Set `DISPATCH__CLOSE_ASSIGNMENTS=true`, only after every dispatch replica runs
   an image at or after `83045370`.** An older image reads a `completed` assignment
   as `Pending`. **Rollback below `83045370` requires turning the flag off first**,
   then letting the sweep stop, then rolling the image back.

   **Also wait for assignments created before migration `0020` to finish.** From
   `0020` on, dispatch records `expected_tasks` in the same INSERT as the assignment.
   An older in-flight assignment has it `NULL`, so the close falls back to counting
   route stops, which for a quick-dispatch route (no stops) lets a completed pickup
   close the assignment before the delivery leg exists. Turn the flag on only when
   this returns `0` (run it in `svc_driver_ops`, the database dispatch uses):

   ```sql
   SELECT COUNT(*)
     FROM dispatch.driver_assignments a
    WHERE a.status IN ('pending', 'accepted')
      AND a.expected_tasks IS NULL
      AND NOT EXISTS (SELECT 1 FROM dispatch.route_stops s WHERE s.route_id = a.route_id);
   ```

8. **A partner link the consumer gave up on** (4 attempts) is not retried again. It
   is repaired by re-running `partner-shipment-links.sh --apply`, which is
   idempotent.

9. **Verify** with the plan's Task 0.17 Steps 4 to 6
   (`docs/superpowers/plans/2026-11-23-neighborhood-network-phase-0-partner-safety.md`):
   an existing partner login still loads Dashboard, Orders, Drivers, Manifests, SLA
   and Payouts; a real rider finishes a job and receives another; a partner token
   cannot read another partner's shipments, wallet, manifest or riders;
   `cargomarket.net` is reachable; PIN delivery works through Twilio.

## Rolling back enforcement

Set `AUTH__ENFORCE_PARTNER_SCOPE=false` in the Dokploy environment for the compose
app and redeploy, or, for an immediate rollback, edit the eight values on the VPS
and run `docker compose up -d --no-deps` with the eight service names. The VPS
edit lasts only until the next Dokploy deploy, so set the env as well. Never
`git reset` that checkout: it deletes the API route (Traefik labels live only on
disk). Tokens that already carry `pid` stay scoped; that is intended.

## What enforcement does not close

Found in the 2026-11-30 audit. Do not report the shipment list as closed after step 9.

- **`driver` and `readonly` tokens still list every shipment in the tenant** through
  `GET /v1/shipments`, recipient details included. `shipments_tenant_wide`
  (`libs/auth/src/rbac.rs`) treats both roles as tenant-wide, and a test locks that in.
  The flag only acts on partner roles. No driver app calls the list. Narrowing it
  is a separate owner decision.
- **Merchant and customer tokens** were limited to their own bookings when Phase 0
  was deployed, whatever the flag says. Nothing in this runbook changes that.
