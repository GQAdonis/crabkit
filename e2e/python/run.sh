#!/usr/bin/env bash
# libwebrtc end-to-end tests (LiveKit Python SDK) over UDP and ICE-TCP.
#   e2e/python/run.sh            (needs: python -m venv; pip install livekit livekit-api)
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
bin="$here/../../target/${PROFILE:-debug}/crabkit"
py="${PYTHON:-python3}"
run() {
  LIVEKIT_CONFIG="$1" "$bin" --dev > "$here/server-$3.log" 2>&1 &
  local pid=$!
  for _ in $(seq 1 50); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
  echo "== $2"; timeout 60 "$py" "$here/rtc_e2e.py" | tail -2 || true
  kill $pid; wait $pid 2>/dev/null || true
}
run "log_level: info" "UDP" udp
run "rtc: {force_tcp: true}" "ICE-TCP only" tcp
