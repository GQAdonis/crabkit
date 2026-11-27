#!/usr/bin/env bash
# SIP e2e: the server plus LiveKit's own SIP service (livekit/sip, run with
# podman). Calls loop back through the worker: outbound trunk -> worker ->
# inbound trunk + dispatch rule -> second room.
#   e2e/run-sip.sh [crabkit|livekit] [go test args...]
# Needs Redis on 127.0.0.1:6379, podman, ffmpeg.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
which="${1:-crabkit}"
image="${SIP_IMAGE:-docker.io/livekit/sip:latest}"
redis-cli ping >/dev/null
media="$here/io/.media"
mkdir -p "$media"
[ -f "$media/audio.ogg" ] || ffmpeg -loglevel error -f lavfi -i sine=frequency=440:duration=10 -ac 2 -c:a libopus -b:a 64k -frame_duration 20 -page_duration 20000 "$media/audio.ogg"
cfgdir="$(mktemp -d "${TMPDIR:-/tmp}/sip-cfg.XXXXXX")"
cat > "$cfgdir/config.yaml" <<YAML
api_key: devkey
api_secret: secret
ws_url: ws://127.0.0.1:7880
redis:
  address: 127.0.0.1:6379
sip_port: 5060
rtp_port: 10000-10200
use_external_ip: false
health_port: 9092
logging:
  level: info
YAML
redis-cli del sip_trunk sip_inbound_trunk sip_outbound_trunk sip_dispatch_rule rooms room_node_map nodes crabkit_node_addrs >/dev/null
cfg='redis: {address: "127.0.0.1:6379"}'
if [ "$which" = livekit ]; then bin="${LIVEKIT_BIN:-livekit-server}"; else bin="$here/../target/${PROFILE:-debug}/crabkit"; fi
LIVEKIT_CONFIG="$cfg" "$bin" --dev > "$here/server.log" 2>&1 &
pid=$!
name="crabkit-e2e-sip-$$"
podman run -d --rm --name "$name" --network host -v "$cfgdir:/sip:z" --entrypoint livekit-sip "$image" --config=/sip/config.yaml > /dev/null
trap 'podman logs "$name" > "$here/sip.log" 2>&1 || true; podman stop -t 5 "$name" >/dev/null 2>&1 || true; kill $pid 2>/dev/null; sleep 1; kill -9 $pid 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
for _ in $(seq 1 120); do
  redis-cli pubsub channels 'SIPInternal|CreateSIPParticipant*' | grep -q REQ && break; sleep 0.5
done
sleep 1
cd "$here" && IO_E2E=sip MEDIA_DIR="$media" go test -count=1 -timeout 300s -v ./io -run 'SIP' "${@:2}"
