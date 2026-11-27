#!/usr/bin/env bash
# Cross-node agent dispatch: two nodes share Redis; the Agents workers
# connect to node B while the room lives on node A, so every job goes
# through psrpc (AgentInternal: CheckEnabled, JobRequest, JobTerminate).
#   e2e/python/run-agents-cluster.sh [crabkit|livekit]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
which="${1:-crabkit}"
crab="$here/../../target/${PROFILE:-debug}/crabkit"
lk="${LIVEKIT_BIN:-livekit-server}"
# two shards per crabkit node keep the nodes' per-shard port ranges apart
case "$which" in
  crabkit) a="$crab"; b="$crab"; extra=(--threads 2) ;;
  livekit) a="$lk"; b="$lk"; extra=() ;;
esac
redis-cli ping >/dev/null
redis-cli del room_node_map rooms nodes crabkit_node_addrs >/dev/null
LIVEKIT_CONFIG='redis: {address: "127.0.0.1:6379"}' "$a" --dev "${extra[@]}" --port 7880 --udp-port 7882 > "$here/node-a.log" 2>&1 &
pa=$!
LIVEKIT_CONFIG='redis: {address: "127.0.0.1:6379"}
rtc: {tcp_port: 7895}' "$b" --dev "${extra[@]}" --port 7890 --udp-port 7900 > "$here/node-b.log" 2>&1 &
pb=$!
trap 'kill $pa $pb 2>/dev/null; sleep 1; kill -9 $pa $pb 2>/dev/null || true' EXIT
for p in 7880 7890; do for _ in $(seq 1 50); do curl -s localhost:$p/ >/dev/null && break; sleep 0.1; done; done
sleep 2.5   # first heartbeats
LIVEKIT_URL=ws://localhost:7880 WORKER_URL=ws://localhost:7890 timeout 150 "${PYTHON:-python3}" "$here/agents_e2e.py"
