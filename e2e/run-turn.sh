#!/usr/bin/env bash
# Embedded TURN: relay-only clients connect through it (UDP), and TURN over
# TLS works with a throwaway self-signed certificate.
#   e2e/run-turn.sh [crabkit]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
bin="$here/../target/${PROFILE:-debug}/crabkit"
certs="$(mktemp -d)"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj /CN=localhost \
  -keyout "$certs/key.pem" -out "$certs/cert.pem" 2>/dev/null
LIVEKIT_CONFIG="turn: {enabled: true, udp_port: 3478, tls_port: 5349, domain: localhost, cert_file: $certs/cert.pem, key_file: $certs/key.pem}" \
  "$bin" --dev > "$here/server.log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null || true; rm -rf "$certs"' EXIT
for _ in $(seq 1 50); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
cd "$here" && TURN_E2E=1 TURN_TLS_ADDR=127.0.0.1:5349 go test -count=1 -run 'TestTURN' -v ./... "${@:2}"
