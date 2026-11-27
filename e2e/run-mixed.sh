#!/usr/bin/env bash
# A crabkit node and a livekit-server node sharing a local Redis; runs
# TestMixedCluster (rooms on either node, clients and API on either node).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
bin="$here/../target/${PROFILE:-debug}/crabkit"
lk="${LIVEKIT_BIN:-livekit-server}"
redis-cli ping >/dev/null
redis-cli del room_node_map rooms room_internal nodes crabkit_node_addrs >/dev/null
redis-cli --scan --pattern 'room_participants:mixed-*' | xargs -r redis-cli del >/dev/null
LIVEKIT_CONFIG='redis: {address: "127.0.0.1:6379"}' "$bin" --dev --threads 2 --port 7880 --udp-port 7882 > "$here/node-a.log" 2>&1 &
a=$!
"$lk" --dev --bind 127.0.0.1 --node-ip 127.0.0.1 --config-body 'port: 7890
redis: {address: "127.0.0.1:6379"}
rtc: {udp_port: 7900, tcp_port: 7901}
logging: {level: debug}' > "$here/node-b.log" 2>&1 &
b=$!
trap 'kill $a $b 2>/dev/null || true; wait $a $b 2>/dev/null || true' EXIT
for p in 7880 7890; do for _ in $(seq 1 100); do curl -s localhost:$p/ >/dev/null && break; sleep 0.1; done; done
sleep 2.5   # first heartbeats
crab=$(sed 's/\x1b\[[0-9;]*m//g' "$here/node-a.log" | grep -o 'node=ND_[A-Za-z0-9]*' | head -1 | cut -d= -f2)
lkn=$(grep -o '"topic": "ND_[A-Za-z0-9]*"' "$here/node-b.log" | head -1 | cut -d'"' -f4)
echo "crabkit node: $crab, livekit node: $lkn"
cd "$here" && MIXED_A="crabkit,ws://127.0.0.1:7880,$crab" MIXED_B="livekit,ws://127.0.0.1:7890,$lkn" \
  go test -count=1 -run TestMixedCluster -v ./... "$@"
