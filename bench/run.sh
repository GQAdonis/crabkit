#!/usr/bin/env bash
# Benchmark one server under one client workload.
#   bench/run.sh <server> <tool> [tool args...]
#   server: crabkit-mimalloc | crabkit-jemalloc | crabkit-snmalloc | livekit
#   tool:   load | latency          (built in bench/bin)
# Server is pinned to SERVER_CPUS (default 0-3), clients to CLIENT_CPUS (4-31).
# Prints server CPU seconds, CPU% over the run and peak RSS.
set -euo pipefail
export LC_ALL=C
here="$(cd "$(dirname "$0")" && pwd)"
server="$1"; tool="$2"; shift 2
SERVER_CPUS="${SERVER_CPUS:-0-3}"
CLIENT_CPUS="${CLIENT_CPUS:-4-31}"
ncpu=$(( $(echo "$SERVER_CPUS" | cut -d- -f2) - $(echo "$SERVER_CPUS" | cut -d- -f1) + 1 ))
case "$server" in
  livekit) cmd=(env GOMAXPROCS=$ncpu "${LIVEKIT_BIN:-livekit-server}" --dev) ;;
  crabkit-*) cmd=("$here/../target/release/$server" --dev --threads "$ncpu") ;;
  *) echo "unknown server $server"; exit 1 ;;
esac
port_free() { ! (exec 3<>/dev/tcp/127.0.0.1/7880) 2>/dev/null; }
for _ in $(seq 1 100); do port_free && break; sleep 0.2; done
port_free || { echo "port 7880 still in use"; exit 1; }
LIVEKIT_CONFIG="log_level: warn" taskset -c "$SERVER_CPUS" "${cmd[@]}" > "$here/server-$server.log" 2>&1 &
pid=$!
stop_server() { kill -9 $pid 2>/dev/null || true; wait $pid 2>/dev/null || true; }
trap stop_server EXIT
for _ in $(seq 1 100); do curl -s localhost:7880/ >/dev/null && break; sleep 0.1; done
ticks() { awk '{print $14+$15}' /proc/$pid/stat; }
t0=$(ticks); s0=$(date +%s.%N)
taskset -c "$CLIENT_CPUS" "$here/bin/$tool" "$@"
t1=$(ticks || echo "$t0"); s1=$(date +%s.%N)
kill -0 $pid 2>/dev/null || { echo "SERVER $server exited during the run"; tail -5 "$here/server-$server.log"; exit 1; }
hz=$(getconf CLK_TCK)
cpu=$(echo "($t1-$t0)/$hz" | bc -l)
wall=$(echo "$s1-$s0" | bc -l)
rss=$(grep VmHWM /proc/$pid/status | awk '{print $2}')
printf "SERVER %s: cpu=%.2fs wall=%.1fs avg_cpu=%.1f%% peak_rss=%.1fMB\n" "$server" "$cpu" "$wall" "$(echo "100*$cpu/$wall" | bc -l)" "$(echo "$rss/1024" | bc -l)"
