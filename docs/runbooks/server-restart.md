# After a server restart

On 2026-12-30 the server restarted and `logisticos-identity` stayed stopped. Sign-in
answered 502 for 20 hours before anyone noticed.

## Why it happened

`identity` and `pod` are on two networks: `logisticos`, and `dokploy-network`, which the
portals use to reach them. `dokploy-network` is a swarm network. After a restart it does
not exist until the first container attaches to it.

Docker connects a container to its networks in random order. If it takes `logisticos`
first, it also looks up the container's *main* network, without creating it and without
a second try. Compose had made `dokploy-network` the main one, because it sorts the names
alphabetically. So a start could fail unless another container had already brought the
network up. On 2026-12-30 `pod` was lucky and `identity` was not. A failed start is not a crash, so `restart: unless-stopped` does
not try again. (Docker 28.5.0: `connectToNetwork` calls `normalizeNetMode`.)

`docker-compose.yml` now gives `logisticos` priority on both services, which makes it the
main network. The lookup then always succeeds.

| Service | Why it is on `dokploy-network` | State |
|---|---|---|
| `identity` | Landing and the portals call its internal sign-in routes | fixed by the priority |
| `pod` | Admin portal reads proof of pickup from it directly | fixed by the priority |
| `api-gateway` | Public traffic from Traefik; server-side calls from the portals | safe on the server: Dokploy adds a `default` network there, which sorts first |

A new service that needs `dokploy-network` must give `logisticos` the same priority.

## Check after a restart

On the server. Both should print nothing:

```bash
docker ps -a --filter name=logisticos- --filter status=exited --filter status=created --format '{{.Names}} {{.Status}}' | grep -v mailhog
docker ps -aq --filter name=logisticos- | xargs docker inspect --format '{{.Name}} {{.State.Error}}' | grep 'could not'
```

Start one that is listed with `docker start <name>`.

## What watches it

`.github/workflows/uptime-check.yml` runs `scripts/check-production-up.sh` every 15
minutes. It covers the gateway, identity, tracking, connectors, OmniDeliv and the sign-in
page. The other services have no public address, so it does not see them.

GitHub can start scheduled runs late, and turns the schedule off after 60 days without
activity in the repository.

## Test without the live server

```bash
bash scripts/test-restart-networks.sh
```

It cuts the power of a throwaway Docker on your computer and compares both network orders.

## Roll out

A merge to master makes Dokploy run `up -d`, which recreates `identity` and `pod` with the
images already on the server. Sign-in is away for a few seconds. Then check:

```bash
docker inspect logisticos-identity logisticos-pod --format '{{.Name}} {{.HostConfig.NetworkMode}} {{.State.Status}}'
bash scripts/check-production-up.sh
```

The network must end in `_logisticos`, not be `dokploy-network`. Then sign in to one portal.

## Undo

Revert the commit and merge. Dokploy recreates the two containers with the old order.
