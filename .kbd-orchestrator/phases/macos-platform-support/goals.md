# Goals

Outcome: crabkit builds, runs and passes its LiveKit compatibility suite natively on the current macOS release on Apple Silicon, as a supported development and test platform, while Linux remains the production platform with unchanged behavior.

## Business rules (acceptance)

1. **macOS build and unit tests.** On the current macOS (Apple Silicon, GitHub `macos-latest`), `cargo clippy --workspace --all-targets --locked` with warnings denied and `cargo test --workspace --locked` pass.
2. **macOS LiveKit compatibility.** `cargo build --locked -p crabkit-server && e2e/run.sh crabkit` (server-sdk-go suite) passes on macOS.
3. **macOS real use.** Two browser participants in the demo room on localhost can publish and subscribe to each other's audio/video against a macOS-built crabkit.
4. **Connections are served correctly on macOS with multiple shards.** Signaling (TCP) and TURN clients are all served on a multi-shard macOS server. macOS SO_REUSEPORT concentrates accepts and TURN datagrams on one shard; existing cross-shard handoff (ShardMsg::Signal/Link/Agent) keeps signaling correct, so even load spreading is not required for dev/test. A single-accept redesign is out of scope unless B4 shows misrouting.
5. **macOS stats are real.** Process memory/CPU/open-fd metrics and cluster node load report real values on macOS (no zeros from missing /proc and /sys).
6. **Linux unchanged.** Existing Linux CI (check, arm64, fuzz, e2e, cluster, docker) stays green; Linux keeps io_uring, SO_REUSEPORT spreading and the media path as-is.
7. **CI and release.** CI gains a macOS job (clippy, tests, e2e/run.sh, e2e/run-turn.sh, e2e/run-shutdown.sh). release.yml publishes an aarch64-apple-darwin binary; website/public/install.sh stops refusing macOS (line 58) and keeps its x86-64-v3 /proc/cpuinfo check (lines 72-80) and io_uring kernel check (lines 82-89) Linux-only.
8a. **Graceful shutdown on macOS.** First SIGTERM drains (no new rooms, wait for participants), second forces exit, as on Linux; oracle e2e/run-shutdown.sh on macOS.
8. **Docs.** README and website state macOS is supported for development and testing; Linux is recommended for production and benchmarks.

## Known work (from pre-assessment code reading)

- Compile blockers: `TCP_KEEPIDLE` (crates/redis/src/conn.rs:49) and `sigtimedwait` (crates/server/src/main.rs:287) are absent from libc on macOS. sockudo-ws 3.1.1 gates its avx2 code with cfg(target_arch = "x86_64") and has an aarch64 path, so the workspace features are safe on Apple Silicon.
- SO_REUSEPORT listener/TURN spreading (crates/service/src/net.rs, turn.rs) needs a macOS path.
- /proc and /sys readers in crates/service/src/metrics.rs and cluster.rs need macOS equivalents.

## Exclusions

- Performance parity and macOS benchmarks (bench/ stays Linux-only, uses taskset).
- Intel Macs (x86_64-apple-darwin) unless requested.
- Cluster split-brain scripts on macOS (use setsid/socat; stay Linux-only).
- Docker-on-macOS as the delivery path.

## Unknowns

- The full macOS compile error list beyond the two certain blockers. Under VLBV, Assess does not run cargo; the first macOS build is the B4 packet entry, so the plan must budget for additional compile errors found there (corrected 2026-12-05: an earlier draft of this file said the baseline build would run during assessment, which the assess protocol forbids).
- Whether macOS SO_REUSEPORT delivers each TURN 5-tuple consistently to one socket (correct but concentrated) — observed at B4 via run-turn.sh.
