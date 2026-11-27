#!/usr/bin/env bash
# Two crabkit nodes sharing a local Redis.
#   e2e/run-cluster.sh [direct|psrpc|fallback] [go test args...]
# direct   (default) the nodes forward to each other's HTTP port
# psrpc    crabkit.cluster_forwarding: psrpc (only Redis between the nodes)
# fallback node A advertises a closed port, so B falls back to psrpc
# Runs TestClusterTwoNodes and TestMixedCluster.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
bin="$here/../target/${PROFILE:-debug}/crabkit"
mode="${1:-direct}"
shift || true
redis-cli ping >/dev/null
redis-cli del room_node_map rooms nodes crabkit_node_addrs >/dev/null
fwd=""; adv_a=""
case "$mode" in
  direct) ;;
  psrpc) fwd="cluster_forwarding: psrpc" ;;
  fallback) adv_a='advertise_address: "127.0.0.1:9"' ;;
  *) echo "unknown mode $mode" >&2; exit 2 ;;
esac
LIVEKIT_CONFIG="redis: {address: \"127.0.0.1:6379\"}
crabkit: {$fwd${adv_a:+$adv_a}}" "$bin" --dev --threads 2 --port 7880 --udp-port 7882 > "$here/node-a.log" 2>&1 &
a=$!
LIVEKIT_CONFIG="redis: {address: \"127.0.0.1:6379\"}
rtc: {tcp_port: 7895}
crabkit: {$fwd}" "$bin" --dev --threads 2 --port 7890 --udp-port 7900 > "$here/node-b.log" 2>&1 &
b=$!
trap 'kill $a $b 2>/dev/null || true; wait $a $b 2>/dev/null || true' EXIT
for p in 7880 7890; do for _ in $(seq 1 50); do curl -s localhost:$p/ >/dev/null && break; sleep 0.1; done; done
sleep 2.5   # first heartbeats
run='TestClusterTwoNodes|TestMixedCluster'
node() { sed 's/\x1b\[[0-9;]*m//g' "$1" | grep -o 'node=ND_[A-Za-z0-9]*' | head -1 | cut -d= -f2; }
unreachable=""; [ "$mode" = fallback ] && unreachable=crabkit-a
cd "$here" && MIXED_UNREACHABLE="$unreachable" CLUSTER_URLS="ws://localhost:7880,ws://localhost:7890" \
  MIXED_A="crabkit-a,ws://127.0.0.1:7880,$(node "$here/node-a.log")" \
  MIXED_B="crabkit-b,ws://127.0.0.1:7890,$(node "$here/node-b.log")" \
  go test -count=1 -run "$run" -v ./... "$@"
