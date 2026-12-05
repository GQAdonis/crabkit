## 1. Compile and shut down cleanly on macOS

- [x] 1.1 Replace the libc TCP keepalive calls in crates/redis/src/conn.rs with socket2 TcpKeepalive (idle, interval, retries where the platform supports them)
- [x] 1.2 Make the shutdown signal wait in crates/server/src/main.rs portable: keep sigtimedwait on Linux; on macOS wait in a dedicated sigwait thread that feeds a channel read with a 1 s timeout, preserving the drain tick, max_drain_time and drain-then-force
- [x] 1.3 Correct the SO_REUSEPORT comments in crates/service/src/lib.rs, net.rs and turn.rs: Linux spreads connections; macOS concentrates them and cross-shard handoff keeps signaling correct
- [x] 1.4 Log the shard count once at startup at info level as "shards: N" (crates/server or crates/rt), so operators and the boundary packet can see how many shards run

Task model assignments: see `.kbd-orchestrator/phases/macos-platform-support/plan.md`, section "TASK MODEL ASSIGNMENTS", rows with Change ID `macos-portable-runtime`. Verification happens only at the phase boundary (VLBV B4).
