#!/usr/bin/env bash
# Shows why identity and pod keep `logisticos` as their main network in docker-compose.yml.
#
# Starts a throwaway Docker (same version as the server) inside a container, runs
# containers with each network order, cuts its power and counts who comes back.
# Needs Docker on this computer. Touches nothing else. Takes about a minute.
set -euo pipefail
export MSYS_NO_PATHCONV=1

NAME="restart-network-test-$$"
IMAGE="${DIND_IMAGE:-docker:28.5.0-dind}"
RESTARTS="${RESTARTS:-3}"
trap 'docker rm -fv "$NAME" >/dev/null 2>&1 || true' EXIT

ready() {
  for _ in $(seq 60); do
    docker exec "$NAME" docker info >/dev/null 2>&1 && return 0
    sleep 1
  done
  echo "the test Docker did not start" >&2
  return 1
}

# /run is emptied by a restart, as on a real server; a leftover pid file stops Docker.
# Only the local socket: Docker waits 16 seconds at each start if it also opens a port.
docker run -d --privileged --tmpfs /run --name "$NAME" "$IMAGE" dockerd -H unix:///var/run/docker.sock >/dev/null
ready

# Every container has a swarm network of its own, so none can bring it up for another.
docker exec "$NAME" sh -ec '
  docker swarm init --advertise-addr 127.0.0.1 >/dev/null
  docker network create own >/dev/null
  docker pull -q busybox:1.37 >/dev/null
  add() { # name, main network, second network
    docker create --name $1 --restart unless-stopped --network $2 busybox:1.37 sleep 1000000 >/dev/null
    docker network connect $3 $1
    until docker start $1 >/dev/null 2>&1; do sleep 1; done
  }
  for i in 1 2 3 4 5 6 7 8; do
    (
      docker network create -d overlay --attachable before$i >/dev/null
      docker network create -d overlay --attachable after$i >/dev/null
      add swarm-main-$i before$i own
      add own-main-$i own after$i
    ) &
  done
  wait
  [ "$(docker ps -q | wc -l)" -eq 16 ]'

lost_after=0
for r in $(seq "$RESTARTS"); do
  docker restart -t 0 "$NAME" >/dev/null
  ready
  up=$(docker exec "$NAME" docker ps --format '{{.Names}}')
  before=$(grep -c '^swarm-main-' <<<"$up" || true)
  after=$(grep -c '^own-main-' <<<"$up" || true)
  echo "restart $r: swarm network main: $before of 8 up; own network main: $after of 8 up"
  [ "$after" -eq 8 ] || lost_after=1
done
exit "$lost_after"
