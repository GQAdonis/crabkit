#!/usr/bin/env bash
# Graceful shutdown: drain on the first SIGTERM, SERVER_SHUTDOWN on the second.
#   e2e/run-shutdown.sh [crabkit|livekit]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
which="${1:-crabkit}"
if [ "$which" = livekit ]; then bin="${LIVEKIT_BIN:-livekit-server}"; else bin="$here/../target/${PROFILE:-debug}/crabkit"; fi
"$bin" --dev > "$here/server.log" 2>&1 &
pid=$!
trap 'kill -9 $pid 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
cd "$here" && SERVER_PID=$pid go test -count=1 -run TestGracefulShutdown -v ./... "${@:2}"
