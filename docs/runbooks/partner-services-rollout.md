# Partner services: rollout runbook (DRAFT)

Status: draft, not yet run on production.

A partner is open for a service only with an approved, unexpired, not paused
record, plus a price card or truck listing where the service needs one.

One flag, `PARTNER_SERVICES__ENFORCE` (default `false`), is read by **carrier** and
**hub-ops**. `false` is report mode: nothing is refused, closed partners are only
logged. `true` is enforce mode: closed partners get no offers, parcels or listings.
Set it in the Dokploy environment too; a VPS-only edit reverts at the next deploy.

> **Owner decisions**
>
> 1. Which partners the report shows as closed are refused, and which the company approves.
> 2. The document list (seven partner document types; `carrier.service_proof_rules`),
>    confirmed by someone who knows the rules.
> 3. Partners first saved after the carrier release but before enforcing are not
>    carried over; the company approves them.
> 4. Who tells staff and partners what the new screens do, and when.
> 5. When every box partner of a company is closed or paused, its customers cannot book
>    a box in the app until one reopens: the app says that no partner can take it.
> 6. Owed before enforcing: a portal pass on the real servers (apply, sent back, fix,
>    approve, renew, refuse a document) and an Arabic reader for both portals.

---

## 1. Before anything

**1.1 The internal secret is set and is not the public default.** It must be the
same on carrier, compliance, order-intake and hub-ops. The compose file falls back
to a public value. This check compares hashes and prints no secret.

```bash
sed -n 's/.*INTERNAL_SECRET:-\([^}]*\)}.*/\1/p' docker-compose.yml | head -1 | tr -d '\n' | sha256sum
for s in carrier compliance order-intake hub-ops; do
  echo -n "$s: "; docker exec logisticos-$s printenv LOGISTICOS_INTERNAL_SECRET | tr -d '\n' | sha256sum
done
```

Expected now: the same hash for carrier, order-intake and hub-ops, different from the first (fallback) hash. Compliance prints the hash of nothing (`e3b0c442...`) until this release's compose file is on the server and its container is recreated. Run the check again right after updating compliance, before updating carrier: then all four are the same. If one service differs, recreate that service so that it takes the existing value. Never change the value here: every service, the admin portal and landing share it, and changing it is a separate job (`docs/runbooks/internal-route-auth-rollout.md`).

**1.2 Kafka topics `compliance` and `compliance.dlq` exist on the live broker.**

```bash
scripts/create-kafka-topics.sh
scripts/check-kafka-partitions.sh
docker exec logisticos-kafka kafka-topics --bootstrap-server kafka:29092 --list | grep -xE 'compliance(\.dlq)?'
```

Expected: the last command prints both names, and the partition check says OK. Green CI does not prove it.
Both scripts run on the server, next to the broker; read their headers first.

**1.3 Database dumps** (they hold personal data; keep them restricted):

```bash
docker exec logisticos-postgres pg_dump -U logisticos -d svc_compliance -Fc > compliance-before.dump
docker exec logisticos-postgres pg_dump -U logisticos -d svc_carrier    -Fc > carrier-before.dump
docker exec logisticos-postgres pg_dump -U logisticos -d svc_hub_ops    -Fc > hub_ops-before.dump
```

Expected: three non-empty files.

**1.4 Record the running image tags**, for going back:

```bash
for s in compliance order-intake carrier hub-ops; do
  echo -n "$s: "; docker inspect logisticos-$s --format '{{.Config.Image}} {{.Image}}'
done
```

Save the output with the dumps, and tag each running image
(`docker tag <image id> rollback/logisticos-<service>:before-partner-services`), or a
later cleanup can remove it. The portals are separate Dokploy applications: note the
last good deployment of each there.

**1.5 Record today's offers** (read only): one box offer request per origin and the
available truck listings. Keep the responses for section 3.
The body of `POST /v1/internal/box-offers` is `BoxOfferRequest` in `docs/api/openapi/carrier.yaml`, without `placed_order`; send the secret in the header `X-Internal-Secret`. For `GET /v1/marketplace/available`, open the truck listings in the merchant portal and save the answer. Expected: one saved answer per origin.

---

## 2. Release, in order, flags off

Order: compliance, order-intake, carrier, then hub-ops and the admin portal in one
window, then the partner portal. Order-intake goes before carrier, so carrier never
sees a placed order without its mark (an old carrier ignores the mark).

**Compliance needs the image of the carrier merge.** Two compliance fixes arrive with that merge, not with the first compliance one. If compliance is updated before it, update compliance again after it. Without them staff can save a partner's insurance without an end date.

**How a merge behaves.** Merging to `master` builds the service images but does not
update the running services: they are updated by hand, one by one. The portals do
rebuild themselves, about five minutes after a merge that touches them. So merge the
portals last, and wait for Dokploy's own backend deployment to say "done" before
updating a service, or the two collide.

**Rehearse first, cut off from the live servers.** compliance and carrier each add one migration (`20270102000001` and `12`). Restore the dumps of 1.3 into a separate Postgres, on a Docker network that holds nothing else, never `logisticos`. Start the new image there with `DATABASE__URL` at the copy, and with Kafka, Redis and every `SERVICES__*` URL at addresses that do not exist or at throwaway containers. On the live network, a second carrier would take live events and could release payment holds. The migration runs before anything else: check that its row is in `_sqlx_migrations`. Then start the old image on the same copy as in section 9. order-intake and hub-ops add none.

In the compose directory on the server (the folder is named in `docs/runbooks/e2e-lifecycle-test.md`), for each service:

```bash
docker compose pull <service> && docker compose up -d --no-deps <service>
IP=$(docker inspect logisticos-<service> --format '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' | awk '{print $1}')
curl -s "http://$IP:<port>/health"
```

| Service | Port | Extra check |
|---|---|---|
| compliance | 8017 | `SELECT count(*) FROM compliance.document_types WHERE 'partner' = ANY(applicable_to)` in `svc_compliance` returns 7 |
| order-intake | 8004 | No startup error in `docker logs`; a box offer in the app still shows partners |
| carrier | 8010 | `SELECT to_regclass('carrier.partner_services')` in `svc_carrier` is not empty |
| hub-ops | 8009 | Existing zone rules still load |

Expected for each: health OK, and the running image id equals that of `ghcr.io/breakdisk/logisticos-service-<service>:<full merge commit>` (pull that tag and compare). Pull only after that service's own build job has succeeded.

Then look for the new code inside it, because a green build alone does not prove it:

```bash
docker exec logisticos-carrier sh -c 'grep -c "service-applications" /proc/1/exe'
docker exec logisticos-order-intake sh -c 'grep -c "placed_order" /proc/1/exe'
docker exec logisticos-hub-ops sh -c 'grep -c "partner service closed" /proc/1/exe'
```

Expected: 1 or more each.

**Hub-ops and the admin portal go in the same window.** After the new hub-ops, the
old admin screen cannot save a zone rule of type `carrier` (no partner field). Build
the hub-ops image first, merge the portals, and update hub-ops as soon as the new admin
portal is up. Nobody edits zone rules in between.

---

## 3. Compare (step 3)

With flags still `false`, repeat the section 1.5 requests.
Expected: the same offers and listings. A listing may differ only because its own time window began or ended, or its partner changed it. Any other difference stops the rollout.

Then:

1. List the carried-over services (`carried_over` true) and have the owner check them.
2. Compare the partners in all hub-ops rules (`carrier_id IS NOT NULL`, types `carrier` and `auto`) with those whose last mile service is approved. A partner
   that never had a job is not carried over, so it shows as closed.
3. Count zone rules of type `carrier` without a partner, in `svc_hub_ops`:

```sql
SELECT count(*) FROM hub_ops.hub_routing_configs WHERE routing_type = 'carrier' AND carrier_id IS NULL;
```

Expected: a count, and an owner decision per zone.

---

## 4. Prove it in both portals (step 4)

Use a test partner on the real servers. In each portal: apply for a service; the
company sends it back with a reason; the partner fixes and resubmits; the company
approves; a document renews (end date moves); a document is refused (the service
goes back). Then: the proof file opens for the company; another partner and another
company get "not found"; a partner login that also has an admin role cannot approve.

Expected: every item behaves as written. Any failure blocks section 7.
The owner names the test partner and signs this off.

---

## 5. Remove the old upload route (step 5, pull request F)

Later, after the portals are live. PR F removes `POST /v1/carriers/:id/compliance-documents`.

```bash
grep -rn "compliance-documents" apps/ || echo "no callers in apps/"
```

Expected after PR F: the route answers 404, and no caller in `apps/`.

---

## 6. Read the report (step 6, at least 7 days, flags `false`)

| Line | Where | Fields |
|---|---|---|
| `partner service closed` | carrier and hub-ops | `tenant_id`, `carrier_id`, `service`, `reason`, `at`, `refused` |
| `carrier rule without a partner` | hub-ops | `tenant_id`, `hub_id`, `zone`, `at` |

```bash
docker logs --since 168h logisticos-carrier 2>&1 | grep -E 'partner service closed|could not be checked' > closed-carrier.log
docker logs --since 168h logisticos-hub-ops 2>&1 | grep -E 'partner service closed|carrier rule without a partner|could not be checked' > closed-hub-ops.log
# The logs are coloured text, one line per entry (APP__ENV is development), not JSON.
for f in closed-carrier.log closed-hub-ops.log; do
  echo "== $f: $(wc -l < "$f") lines, $(grep -c 'could not be checked' "$f") failed checks"
  sed -E 's/\x1b\[[0-9;]*m//g' "$f" \
    | grep -oE '(partner service closed|carrier rule without a partner), .*' \
    | sed -E 's/, (at|refused): [^,]*//g' | sort | uniq -c
done
```

Failed checks must be 0. A failed check says nothing about the partner, and after enforcing it refuses the work. If a file has lines but the table is empty, the log format has changed: read the file itself.

A container's log ends when it is recreated, so save the lines before every update of
carrier or hub-ops. Report mode only sees listings on the pages people opened. So also
list, straight from the database, the partners with an active listing but without an
approved freight service (`svc_carrier`, tables `carrier.carriers`,
`carrier.partner_services` and the listings), and approve or correct those too.

```sql
SELECT DISTINCT l.tenant_id, l.carrier_id FROM carrier.vehicle_listings l
  LEFT JOIN carrier.partner_services s ON s.carrier_id = l.carrier_id AND s.service = 'freight'
 WHERE l.status = 'active'
   AND (s.status IS DISTINCT FROM 'approved' OR s.paused OR s.valid_until < current_date);
```

Count distinct partners, services and reasons, not lines. Read the meaning:

- `at` of `box_offers`, `packing_offers` or `box_sizes`: closed for box work **and has
  a price card**. It does not mean it would have been served.
- `at` of `booking` or `listings`: a truck listing is closed for that partner.
- `at` of `container_opening` or `hub_rule` (hub-ops): last mile is closed for a partner used when a container was opened, or named in a rule being saved.
- `carrier rule without a partner`: when enforcing, these parcels go to own drivers.

In report mode, opening a container or saving a zone rule with a partner can take up to 3 seconds longer while carrier does not answer.

Expected: a table of distinct partner, service and reason for the company to approve
or correct. **No automated test checks the hub-ops line.** Check once on the live
service that the lines appear with these fields.

---

## 7. Enforce (step 7, owner decision)

Needs owner decisions 1 to 6, the document list confirmed, and the report reviewed.
Set `PARTNER_SERVICES__ENFORCE=true` for **carrier and hub-ops together**, in the Dokploy environment and in `.env` in the compose directory, then recreate both:

```bash
docker compose up -d --no-deps carrier hub-ops
for s in carrier hub-ops; do docker exec logisticos-$s printenv PARTNER_SERVICES__ENFORCE; done
```

Expected: both are healthy and print `true`. New `partner service closed` lines end with `refused: true` (remove the colour codes before searching for it).

---

## 8. Checks with enforcement on (step 8)

- [ ] A partner without the service gets no box offer, no parcels (the hub-ops zone
  rule falls back to own driver) and no visible truck listing.
- [ ] A placed box order of a stopped partner still completes.
- [ ] Everything in section 3 is still offered to the approved partners.

If one fails, go back (section 9).

---

## 9. Going back

| Service | Going back | What stays |
|---|---|---|
| Compliance | Redeploy the image from 1.4 | New document types and partners' documents. The old daily check can suspend the compliance profile of a partner whose document has expired; look for that before going forward again |
| Order-intake | Redeploy the image from 1.4 | Nothing: no migration. Go back only after carrier, see below |
| Carrier | Redeploy the image from 1.4 | `carrier.partner_services`, its events, carried-over rows; the old image ignores them |
| Hub-ops | Redeploy the image from 1.4 | Zone rules; the old admin screen cannot save a carrier rule with a partner |
| Portals | Redeploy the previous build | Nothing in the data |

Go back in the reverse order: portals, hub-ops, carrier, order-intake, compliance.

If enforcing is on, turn it off first (below). To put an old image back:
`docker tag rollback/logisticos-<service>:before-partner-services ghcr.io/breakdisk/logisticos-service-<service>:latest && docker compose up -d --no-deps <service>`. Do not pull.

The new tables and rows stay. But **an older image refuses to start while the database
records a migration it does not know.** For compliance and carrier, stop the service,
move that one row out of its migration table, and then start the old image:

```sql
-- svc_carrier; for compliance use its schema and version 20270102000001
BEGIN;
CREATE TABLE IF NOT EXISTS carrier._rolled_back_migrations (LIKE carrier._sqlx_migrations INCLUDING ALL);
WITH x AS (DELETE FROM carrier._sqlx_migrations WHERE version = 12 RETURNING *)
INSERT INTO carrier._rolled_back_migrations SELECT * FROM x;
COMMIT;
```

Before updating that service again, move the row back the same way, or the migration
runs a second time. The dumps in 1.3 are the last resort only.

**Emergency way back after enforcing:** set `PARTNER_SERVICES__ENFORCE=false` for
carrier **and** hub-ops, in the Dokploy environment and in that `.env`, then:

```bash
docker compose up -d --no-deps carrier hub-ops
```

Expected: both print `false`. Nothing in the data changes. Never `git reset` the
VPS compose checkout: it deletes the API route (Traefik labels live on disk).
