# Compile and shut down cleanly on macOS

## Why

Part of KBD phase `macos-platform-support`: crabkit should build, run and pass its LiveKit compatibility suite natively on macOS (Apple Silicon) for development and testing, with Linux unchanged as the production platform. This change covers goals.md rule(s) 1, 4, 8a. Evidence and gaps: `.kbd-orchestrator/phases/macos-platform-support/assessment.md`.

## What Changes

- Replace the libc TCP keepalive calls in crates/redis/src/conn.rs with socket2 TcpKeepalive (idle, interval, retries where the platform supports them)
- Make the shutdown signal wait in crates/server/src/main.rs portable: keep sigtimedwait on Linux; on macOS wait in a dedicated sigwait thread that feeds a channel read with a 1 s timeout, preserving the drain tick, max_drain_time and drain-then-force
- Correct the SO_REUSEPORT comments in crates/service/src/lib.rs, net.rs and turn.rs: Linux spreads connections; macOS concentrates them and cross-shard handoff keeps signaling correct
- Log the shard count once at startup at info level as "shards: N" (crates/server or crates/rt), so operators and the boundary packet can see how many shards run

## Out of scope

- Performance parity and macOS benchmarks (bench/ stays Linux-only)
- Intel Macs (x86_64-apple-darwin)
- Cluster split-brain scripts on macOS
- Docker on macOS as the delivery path
- Single-accept listener redesign unless B4 shows misrouting
- Even load spreading across shards on macOS

## Capabilities

- `platform-support` (spec delta in `specs/platform-support/spec.md`)

## Impact

Owner role: rust-implementer. Depends on: none. Acceptance scenarios: SCN-MAC-BUILD-1, SCN-MAC-COMPAT-1, SCN-MAC-SHARD-1, SCN-MAC-SHUTDOWN-1, SCN-LINUX-1 in `.kbd-orchestrator/phases/macos-platform-support/adopted-contract.json`.
