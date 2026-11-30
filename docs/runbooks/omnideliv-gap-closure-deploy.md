# OmniDeliv gap-closure deploy

## Vendor domains

Vendors may serve their storefront on their own domain (`menu.kanto.ph`).
Ownership is proved by DNS, and TLS is issued **only** for the list of verified
domains. There is no catch-all router and no `HostRegexp`.

### How a vendor proves a domain

1. Vendor sets `custom_domain` (PATCH `/v1/omnideliv/vendors/me/storefront`).
   This mints a fresh `custom_domain_token` and clears any earlier verification.
2. `GET .../vendors/me/storefront` returns `domain_challenge_name`
   (`_omnideliv-challenge.<domain>`) and `domain_challenge_token`. The vendor
   creates a **TXT** record with that name and the token as its value, and
   CNAMEs the domain at the platform.
3. Vendor calls `POST /v1/omnideliv/vendors/me/domain/verify`.
   `200` verified, `409` no domain set, `422` record missing or mismatched,
   `503` DNS lookup itself failed (retry).

Until verified the domain is not served by the storefront lookup, is absent from
the TLS list, and `public_url` falls back to the `/s/<slug>` link.

Migration `0032` makes every **already-claimed** domain unverified (they never
proved anything) and gives each a token. Expect vendors with live custom domains
to need to add the TXT record and verify; announce this before deploying.

### Edge service token

The two internal endpoints require a JWT carrying the single permission
`omnideliv:tls_domains:read`, signed with the platform JWT secret (same scheme
as the `catalog:ingest` adapter token). They are unreachable through the API
gateway (`/internal/` is refused); the edge script calls the omnideliv container
directly on the Docker network. Mint a token with no roles, that one permission,
and an expiry that suits a rotation schedule (the service validates `exp`), and
store it in `/etc/omnideliv-edge.env` (mode 0600) as `EDGE_SERVICE_TOKEN`.

| Endpoint | Result |
|---|---|
| `GET /v1/omnideliv/internal/tls/domains` | `{"domains":["menu.kanto.ph"]}` (verified and `public_enabled` only) |
| `GET /v1/omnideliv/internal/tls/ask?domain=` | `200` if that domain is verified and published, else `404` |

### Rendering Traefik routers

`scripts/edge/render-vendor-routers.sh` fetches the list and writes one router
per domain (`Host(...)`, `websecure`, `certResolver: letsencrypt`) to a Traefik
file-provider directory. It writes atomically, only when the content changed,
and on any fetch or format failure it exits non-zero and **keeps the previous
file**. Invalid hostnames are skipped with a warning. Traefik hot-reloads the
file; no restart.

`infra/traefik/dynamic/oscargomarketnet-logisticosbackend-pqfh0u.yml` (the
os-api router) is untouched. The vendor file is a separate, generated file.

Verify the script itself any time (no network, no token):

```bash
scripts/edge/render-vendor-routers.sh --self-test
```

Install on the VPS (needs `jq` and `curl`):

```bash
install -m 0755 scripts/edge/render-vendor-routers.sh /usr/local/bin/
cat > /etc/omnideliv-edge.env <<'EOF'
DOMAINS_URL=http://logisticos-omnideliv:<omnideliv-port>/v1/omnideliv/internal/tls/domains
EDGE_SERVICE_TOKEN=<token>
# Optional:
# OUT_FILE=/etc/dokploy/traefik/dynamic/omnideliv-vendor-domains.yml
# LANDING_SERVICE_URL=http://logisticos-landing:3004
EOF
chmod 0600 /etc/omnideliv-edge.env

# every 5 minutes
echo '*/5 * * * * root set -a; . /etc/omnideliv-edge.env; set +a; /usr/local/bin/render-vendor-routers.sh 2>&1 | logger -t omnideliv-edge' \
  > /etc/cron.d/omnideliv-vendor-domains
```

Set `<omnideliv-port>` to the port the omnideliv service listens on in the
compose file. The host running cron must be able to resolve the container name
(attach to the stack network, or use the published address).

### Assumptions to confirm on the VPS

- The landing app (`apps/landing`, port 3004; its middleware maps a vendor
  `Host` to the storefront) is reachable from Traefik as
  `http://logisticos-landing:3004`. It is not in `docker-compose.yml`, so
  override `LANDING_SERVICE_URL` if it is deployed elsewhere.
- Let's Encrypt HTTP-01 needs port 80 reachable for the vendor domain; the
  vendor's CNAME to the platform provides that.
- The verify endpoint has no per-vendor rate limit in the service (each call is
  one DNS query behind a vendor login). Add a limit at the API gateway if abused.
