#!/usr/bin/env bash
# Run the e2e suite against a locally started server.
#   e2e/run.sh [crabkit|livekit]       (default: crabkit, debug build)
# Uses keys devkey/secret and a webhook receiver on 127.0.0.1:18080.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
which="${1:-crabkit}"
cfg='webhook:
  api_key: devkey
  urls: ["http://127.0.0.1:18080"]'
if [ "$which" = livekit ]; then bin="${LIVEKIT_BIN:-livekit-server}"; else bin="$here/../target/${PROFILE:-debug}/crabkit"; fi
LIVEKIT_CONFIG="$cfg" "$bin" --dev > "$here/server.log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null || true; wait $pid 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
cd "$here" && E2E_SERVER="$which" go test -count=1 -timeout 120s ./... "${@:2}"
