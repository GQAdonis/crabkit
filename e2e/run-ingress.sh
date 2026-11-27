#!/usr/bin/env bash
# Ingress e2e: the server plus LiveKit's own ingress worker (livekit/ingress,
# run with podman): RTMP (ffmpeg), WHIP (pion) and URL pull.
#   e2e/run-ingress.sh [crabkit|livekit] [go test args...]
# Needs Redis on 127.0.0.1:6379, podman, ffmpeg.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
which="${1:-crabkit}"
image="${INGRESS_IMAGE:-docker.io/livekit/ingress:latest}"
redis-cli ping >/dev/null
media="$here/io/.media"
mkdir -p "$media"
[ -f "$media/video.ivf" ] || ffmpeg -loglevel error -f lavfi -i testsrc=size=640x360:rate=30 -t 10 -c:v libvpx -b:v 600k -g 30 -keyint_min 30 "$media/video.ivf"
[ -f "$media/audio.ogg" ] || ffmpeg -loglevel error -f lavfi -i sine=frequency=440:duration=10 -ac 2 -c:a libopus -b:a 64k -frame_duration 20 -page_duration 20000 "$media/audio.ogg"
[ -f "$media/av.flv" ] || ffmpeg -loglevel error -f lavfi -i testsrc=size=640x360:rate=30 -f lavfi -i sine=frequency=440 -t 10 -c:v libx264 -preset veryfast -g 30 -pix_fmt yuv420p -c:a aac -ar 48000 "$media/av.flv"
[ -f "$media/av.mp4" ] || ffmpeg -loglevel error -f lavfi -i testsrc=size=640x360:rate=30 -f lavfi -i sine=frequency=440 -t 30 -c:v libx264 -preset veryfast -g 30 -pix_fmt yuv420p -c:a aac -ar 48000 -movflags +faststart "$media/av.mp4"
cfgdir="$(mktemp -d "${TMPDIR:-/tmp}/ingress-cfg.XXXXXX")"
cat > "$cfgdir/ingress.yaml" <<YAML
log_level: info
api_key: devkey
api_secret: secret
ws_url: ws://127.0.0.1:7880
redis:
  address: 127.0.0.1:6379
rtmp_port: 1935
whip_port: 8080
http_relay_port: 9090
health_port: 9091
cpu_cost:
  rtmp_cpu_cost: 1
  whip_cpu_cost: 1
  whip_bypass_transcoding_cpu_cost: 0.1
  url_cpu_cost: 1
  min_idle_ratio: 0.01
rtc_config:
  udp_port: 7950
  use_external_ip: false
  enable_loopback_candidate: true
YAML
redis-cli del ingress '{ingress}_stream_key' rooms room_node_map nodes crabkit_node_addrs >/dev/null
cfg='redis: {address: "127.0.0.1:6379"}
ingress:
  rtmp_base_url: rtmp://127.0.0.1:1935/x
  whip_base_url: http://127.0.0.1:8080/w
webhook:
  api_key: devkey
  urls: ["http://127.0.0.1:18080"]'
if [ "$which" = livekit ]; then bin="${LIVEKIT_BIN:-livekit-server}"; else bin="$here/../target/${PROFILE:-debug}/crabkit"; fi
LIVEKIT_CONFIG="$cfg" "$bin" --dev > "$here/server.log" 2>&1 &
pid=$!
name="crabkit-e2e-ingress-$$"
podman run -d --rm --name "$name" --network host -v "$cfgdir:/cfg:z" -e INGRESS_CONFIG_FILE=/cfg/ingress.yaml "$image" > /dev/null
trap 'podman logs "$name" > "$here/ingress.log" 2>&1 || true; podman stop -t 5 "$name" >/dev/null 2>&1 || true; kill $pid 2>/dev/null; sleep 1; kill -9 $pid 2>/dev/null || true' EXIT
for _ in $(seq 1 50); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
for _ in $(seq 1 120); do
  redis-cli pubsub channels 'IngressInternal|StartIngress*' | grep -q REQ && break; sleep 0.5
done
sleep 3   # the worker accepts sessions once it has sampled its CPU load
cd "$here" && IO_E2E=ingress MEDIA_DIR="$media" go test -count=1 -timeout 300s -v ./io -run 'Ingress' "${@:2}"
