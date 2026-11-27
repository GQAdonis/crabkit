#!/usr/bin/env bash
# The SDK's TestForceTLS against crabkit with embedded TURN/TLS. A throwaway
# CA signs a `localhost` certificate; the Go client trusts it via SSL_CERT_FILE.
#   SDK_DIR=~/src/server-sdk-go e2e/run-forcetls.sh
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
bin="$here/../target/${PROFILE:-debug}/crabkit"
sdk="${SDK_DIR:-$HOME/.local/src/server-sdk-go}"
d="$(mktemp -d)"
trap 'kill ${pid:-0} 2>/dev/null || true; rm -rf "$d"' EXIT
cd "$d"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 1 -subj /CN=crabkit-test-ca -keyout ca.key -out ca.pem 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN=localhost -keyout key.pem -out leaf.csr 2>/dev/null
printf "subjectAltName=DNS:localhost\nextendedKeyUsage=serverAuth\n" > ext.cnf
openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 1 -extfile ext.cnf -out cert.pem 2>/dev/null
cat "$(openssl version -d | cut -d'"' -f2)/cert.pem" ca.pem > roots.pem 2>/dev/null || cp ca.pem roots.pem
LIVEKIT_CONFIG="turn: {enabled: true, udp_port: 3478, tls_port: 5349, domain: localhost, cert_file: $d/cert.pem, key_file: $d/key.pem}" \
  "$bin" --dev > "$here/server.log" 2>&1 &
pid=$!
for _ in $(seq 1 50); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
cd "$sdk" && SSL_CERT_FILE="$d/roots.pem" LIVEKIT_KEYS="devkey: secret" go test -count=1 -timeout 60s -run '^TestForceTLS$' -v . "$@"
