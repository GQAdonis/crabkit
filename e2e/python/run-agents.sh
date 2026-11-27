#!/usr/bin/env bash
# Agent dispatch with the LiveKit Agents framework (pip install livekit-agents).
#   e2e/python/run-agents.sh [crabkit|livekit]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
which="${1:-crabkit}"
if [ "$which" = livekit ]; then bin="${LIVEKIT_BIN:-livekit-server}"; else bin="$here/../../target/${PROFILE:-debug}/crabkit"; fi
"$bin" --dev > "$here/server.log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
timeout 150 "${PYTHON:-python3}" "$here/agents_e2e.py"
