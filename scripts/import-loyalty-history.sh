#!/usr/bin/env bash
# Gives customers the loyalty points their past delivered bookings would have
# earned. Run once, on the server, after the promotions service with points is
# up. Reads order-intake's bookings and posts them to promotions.
#
#   bash scripts/import-loyalty-history.sh            # dry run: writes nothing
#   bash scripts/import-loyalty-history.sh --apply
#
# Safe to re-run: a shipment earns once, whether this or its delivery event got
# there first. A booking delivered while this runs may be missed; run it again.
# Prints totals only. Needs docker, curl and python3.
#
# Overrides: PG_CONTAINER, PROMOTIONS_CONTAINER, PROMOTIONS_URL, PG_USER.

set -euo pipefail

case "${1:-}" in
  "")      DRY=true ;;
  --apply) DRY=false ;;
  *)       echo "usage: $0 [--apply]" >&2; exit 2 ;;
esac

PG_CONTAINER="${PG_CONTAINER:-logisticos-postgres}"
PROMOTIONS_CONTAINER="${PROMOTIONS_CONTAINER:-logisticos-promotions}"
PROMOTIONS_URL="${PROMOTIONS_URL:-http://127.0.0.1:8022}"
PG_USER="${PG_USER:-logisticos}"

# Read from the running service, so it is never typed, stored or printed.
SECRET="$(docker exec "$PROMOTIONS_CONTAINER" printenv LOGISTICOS_INTERNAL_SECRET)"
[ -n "$SECRET" ] || { echo "ERROR: $PROMOTIONS_CONTAINER has no internal secret" >&2; exit 1; }

# One JSON body per line. An account is never split across bodies, so a dry
# run's totals and tier steps are exact.
batches() {
  docker exec -i "$PG_CONTAINER" psql -U "$PG_USER" -d svc_order_intake -X -q -At -v ON_ERROR_STOP=1 <<SQL
WITH bookings AS (
    SELECT s.id AS shipment_id, s.tenant_id, s.merchant_id AS account_id,
           -- Read through jsonb so this runs before the column exists too.
           COALESCE(to_jsonb(s)->>'booking_kind', CASE
               WHEN s.service_type = 'home_move'
                 OR EXISTS (SELECT 1 FROM order_intake.home_moves h WHERE h.shipment_id = s.id)
                 OR EXISTS (SELECT 1 FROM order_intake.shipment_intake i WHERE i.shipment_id = s.id) THEN 'move'
               WHEN s.service_type IN ('balikbayan', 'international') THEN 'box'
               WHEN s.service_type = 'express'
                AND EXISTS (SELECT 1 FROM order_intake.shipment_pieces p WHERE p.shipment_id = s.id) THEN 'box'
               ELSE 'parcel' END) AS booking_kind,
           COALESCE(s.cod_amount_cents, 0) > 0 AS cod,
           s.created_at AS booked_at,
           CASE WHEN s.status = 'delivered' THEN COALESCE(
               (SELECT MIN(COALESCE((e.metadata->>'source_event_at')::timestamptz, e.created_at))
                  FROM order_intake.shipment_events e
                 WHERE e.shipment_id = s.id AND e.to_status = 'delivered'),
               s.updated_at) END AS completed_at,
           s.status = 'cancelled' AS cancelled
      FROM order_intake.shipments s
     WHERE s.booked_by_customer
), accounts AS (
    SELECT tenant_id, account_id, COUNT(*) AS n, MIN(completed_at) AS first_done
      FROM bookings GROUP BY tenant_id, account_id
), batched AS (
    SELECT tenant_id, account_id,
           (SUM(n) OVER (ORDER BY first_done NULLS LAST, tenant_id, account_id) - n)::bigint / 500 AS batch
      FROM accounts
)
SELECT jsonb_build_object('dry_run', $DRY, 'records', jsonb_agg(to_jsonb(b)))
  FROM bookings b JOIN batched USING (tenant_id, account_id)
 GROUP BY batch ORDER BY batch;
SQL
}

send() {
  local body
  while IFS= read -r body; do
    [ -n "$body" ] || continue
    printf '%s' "$body" | curl -sS --fail-with-body --max-time 300 \
      -H @<(printf 'x-internal-secret: %s\n' "$SECRET") \
      -H 'content-type: application/json' \
      --data-binary @- "$PROMOTIONS_URL/v1/internal/promotions/points/import"
    echo
  done
}

batches | send | python3 -I -c '
import json, sys
t = dict(records=0, skipped=0, accounts=0, entries_added=0, points_added=0)
tiers = {}
kinds = {}
dry = None
for line in sys.stdin:
    if not line.strip():
        continue
    d = json.loads(line)["data"]
    dry = d["dry_run"]
    t["records"] += d["records"]
    t["skipped"] += d["skipped"]
    for k, n in d["kinds"].items():
        kinds[k] = kinds.get(k, 0) + n
    for a in d["accounts"]:
        t["accounts"] += 1
        t["entries_added"] += a["entries_added"]
        t["points_added"] += a["points_added"]
        tiers[a["tier"]] = tiers.get(a["tier"], 0) + 1
if dry is None:
    print("No customer bookings to import.")
    sys.exit()
print("DRY RUN, nothing written" if dry else "APPLIED")
print("bookings sent      :", t["records"])
for k in ["parcel", "box", "move"] + sorted(set(kinds) - {"parcel", "box", "move"}):
    print("  of kind %-9s:" % k, kinds.get(k, 0))
print("bookings skipped   :", t["skipped"])
print("accounts           :", t["accounts"])
print("deliveries earning :", t["entries_added"])
print("points added       :", t["points_added"])
for name in ("Bronze", "Silver", "Gold", "Platinum"):
    print("accounts at %-8s:" % name, tiers.get(name, 0))
'
