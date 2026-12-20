#!/bin/sh
# Drop internet traffic to the LogisticOS service ports.
#
# Docker publishes ports with DNAT, which is evaluated before ufw, so `ufw deny`
# does not close them. DOCKER-USER is the hook Docker leaves for this. Public
# traffic enters through Traefik on 443 and is not affected; neither is traffic
# between containers, which never arrives on the public interface.
#
# Usage: logisticos-close-ports.sh apply | remove
set -eu

CHAIN=LOS-CLOSED-PORTS
IFACE="${PUBLIC_IFACE:-$(ip -4 route show default | awk '{print $5; exit}')}"
[ -n "$IFACE" ] || { echo "no public interface found" >&2; exit 1; }

# Host ports owned by this stack. 8025 and others belong to other projects.
RANGES="8000:8018 8021:8022 8090:8091"

remove() {
  for ipt in iptables ip6tables; do
    for parent in DOCKER-USER INPUT; do
      while $ipt -w -D "$parent" -i "$IFACE" -j "$CHAIN" 2>/dev/null; do :; done
    done
    $ipt -w -F "$CHAIN" 2>/dev/null || true
    $ipt -w -X "$CHAIN" 2>/dev/null || true
  done
}

apply() {
  remove
  for ipt in iptables ip6tables; do
    $ipt -w -N "$CHAIN"
    for r in $RANGES; do
      # ctorigdstport: the port the client asked for, before DNAT.
      # ctdir ORIGINAL: never match replies to a container's own outbound calls.
      $ipt -w -A "$CHAIN" -p tcp -m conntrack --ctdir ORIGINAL --ctorigdstport "$r" -j DROP
    done
    # INPUT covers docker-proxy, which serves IPv6 without DNAT.
    for parent in DOCKER-USER INPUT; do
      $ipt -w -n -L "$parent" >/dev/null 2>&1 || $ipt -w -N "$parent"
      $ipt -w -I "$parent" 1 -i "$IFACE" -j "$CHAIN"
    done
  done
}

case "${1:-}" in
  apply)  apply ;;
  remove) remove ;;
  *) echo "usage: $0 apply|remove" >&2; exit 2 ;;
esac
