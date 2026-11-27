#!/usr/bin/env bash
# Egress e2e: the server plus LiveKit's own egress worker (livekit/egress,
# run with podman) over psrpc/Redis.
#   e2e/run-egress.sh [crabkit|livekit] [go test args...]
# Needs Redis on 127.0.0.1:6379, podman, ffmpeg/ffprobe.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
which="${1:-crabkit}"
image="${EGRESS_IMAGE:-docker.io/livekit/egress:latest}"
redis-cli ping >/dev/null
# media to publish (generated once)
media="$here/io/.media"
mkdir -p "$media"
[ -f "$media/video.ivf" ] || ffmpeg -loglevel error -f lavfi -i testsrc=size=640x360:rate=30 -t 10 -c:v libvpx -b:v 600k -g 30 -keyint_min 30 "$media/video.ivf"
[ -f "$media/audio.ogg" ] || ffmpeg -loglevel error -f lavfi -i sine=frequency=440:duration=10 -ac 2 -c:a libopus -b:a 64k -frame_duration 20 -page_duration 20000 "$media/audio.ogg"
out="$(mktemp -d "${TMPDIR:-/tmp}/egress-out.XXXXXX")"
chmod 777 "$out"
cat > "$out/egress.yaml" <<YAML
log_level: info
api_key: devkey
api_secret: secret
ws_url: ws://127.0.0.1:7880
insecure: true
redis:
  address: 127.0.0.1:6379
YAML
redis-cli del egress ended_egress rooms room_node_map nodes crabkit_node_addrs >/dev/null
cfg='redis: {address: "127.0.0.1:6379"}
webhook:
  api_key: devkey
  urls: ["http://127.0.0.1:18080"]'
if [ "$which" = livekit ]; then bin="${LIVEKIT_BIN:-livekit-server}"; else bin="$here/../target/${PROFILE:-debug}/crabkit"; fi
LIVEKIT_CONFIG="$cfg" "$bin" --dev > "$here/server.log" 2>&1 &
pid=$!
name="crabkit-e2e-egress-$$"
podman run -d --rm --name "$name" --network host --shm-size=1g -v "$out:/out" -e EGRESS_CONFIG_FILE=/out/egress.yaml "$image" > /dev/null
trap 'podman logs "$name" > "$here/egress.log" 2>&1 || true; podman stop -t 5 "$name" >/dev/null 2>&1 || true; kill $pid 2>/dev/null; sleep 1; kill -9 $pid 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
# the worker is ready once it serves StartEgress
for _ in $(seq 1 120); do
  redis-cli pubsub channels 'EgressInternal|StartEgress*' | grep -q REQ && break; sleep 0.5
done
cd "$here" && IO_E2E=egress EGRESS_OUT="$out" MEDIA_DIR="$media" go test -count=1 -timeout 300s -v ./io -run 'Egress' "${@:2}"
