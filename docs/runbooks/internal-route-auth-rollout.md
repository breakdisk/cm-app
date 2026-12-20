# Rolling out the internal-route secret

`/internal/` routes now require `X-Internal-Secret`, set from
`LOGISTICOS_INTERNAL_SECRET` on every service. `INTERNAL_AUTH_MODE` is `enforce`
unless it is exactly `report`, which logs a bad call and lets it through.

Services are recreated one at a time, so a new callee can meet an old caller that
does not send the header yet. Report mode covers that gap.

Identity's session exchange, tenant tier and partner-membership routes enforce in
both modes. Their callers have always sent the secret.

## Before

1. The compose file on the server carries both variables for all 16 services.
   It is edited on the server; never `git reset --hard` it.
2. `INTERNAL_SECRET` is set in the stack's environment, at least 32 characters,
   and is the value identity already runs with. Compare lengths or hashes; do not
   print it.
3. The admin portal (a separate Dokploy application) has
   `LOGISTICOS_INTERNAL_SECRET` set to the same value. Without it the Proof of
   Pickup column shows "unknown"; nothing else in the portal uses it.

## Roll

A merge to master makes Dokploy run `up -d` with the new compose file at once,
using the images already on the server. New images need a separate pull. That is
why the compose default is `report` during the rollout.

1. Merge. Wait for the image build to finish for every service.
2. Pull the images and run `docker compose -p <project> up -d --no-deps <services>`.
3. Check each container: healthy, `INTERNAL_AUTH_MODE` is `report`, and the hash
   of `LOGISTICOS_INTERNAL_SECRET` is the same everywhere.
4. Watch every service for at least a day, including one booking, one driver
   assignment and one OmniDeliv order:
   `docker logs <container> 2>&1 | grep "internal route called without"`.
   Each line names the route. Find the caller and fix it before going on.
5. When there are none, change every compose default to `enforce` in a PR. Its
   merge deploys it.
6. Confirm: from the server, `GET /v1/internal/drivers/idle` on driver-ops
   without the header is 401.

## Undo

Set the compose default back to `report`, or recreate the affected service with
`INTERNAL_AUTH_MODE=report` in the shell.
