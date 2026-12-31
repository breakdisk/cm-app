#!/usr/bin/env bash
# Is production answering? Called every 15 minutes by .github/workflows/uptime-check.yml.
#
# Each address goes through the public entry point to a different service. Any answer
# below 500 means the service is up: the requests are deliberately empty or unknown,
# so 404, 401 and 422 are the normal answers. The gateway answers 502 when the service
# behind it is stopped. Nothing is signed in, created or changed.
set -uo pipefail

API="${API_URL:-https://os-api.cargomarket.net}"
WEB="${WEB_URL:-https://os.cargomarket.net}"
TRIES="${TRIES:-3}"
WAIT="${WAIT:-20}"

CHECKS="
api-gateway|GET|$API/health
identity (sign-in)|POST|$API/v1/auth/login
delivery-experience (tracking)|GET|$API/v1/tracking/public/UPTIME-CHECK
connectors|POST|$API/v1/connectors/shopify/uptime-check
omnideliv|GET|$API/v1/omnideliv/public/uptime-check
sign-in page|GET|$WEB/login
"

check() {
  local name=$1 method=$2 url=$3 code i
  local body=()
  [ "$method" = POST ] && body=(-H 'Content-Type: application/json' -d '{}')
  for ((i = 1; i <= TRIES; i++)); do
    code=$(curl -s -o /dev/null -m 15 -w '%{http_code}' -X "$method" "${body[@]}" "$url")
    if [ "$code" -ge 100 ] && [ "$code" -lt 500 ]; then
      echo "up    $name ($code)"
      return 0
    fi
    # A deploy recreates a container in a few seconds; do not raise an alarm for that.
    [ "$i" -lt "$TRIES" ] && sleep "$WAIT"
  done
  echo "DOWN  $name ($code)"
  return 1
}

pids=()
while IFS='|' read -r name method url; do
  [ -n "$name" ] || continue
  check "$name" "$method" "$url" &
  pids+=($!)
done <<<"$CHECKS"

down=0
for pid in "${pids[@]}"; do wait "$pid" || down=$((down + 1)); done
[ "$down" -eq 0 ] || { echo "$down not answering. See docs/runbooks/server-restart.md"; exit 1; }
