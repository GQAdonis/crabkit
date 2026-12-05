---
type: SessionRecord
id: karpathy-session-cd389e636ea430e9
title: Karpathy session cd389e636ea4
tags:
- karpathy
- session-learning
sources:
- resource: session:f62fcf1d-5e1b-4f51-bd55-b9fd5ad7ffc2
generated:
  by: pk/1.11.0
  at: 2026-12-05T18:59:49.066391+00:00
created_at: 2026-12-05T18:59:49.066391+00:00
updated_at: 2026-12-05T18:59:49.066391+00:00
revision: 0
---

## Delta

My recommendation is a native macOS port, with macOS supported for development and testing and Linux remaining the production platform. The codebase is closer to portable than its "Linux only" label suggests. Nearly everything compiles and runs on macOS already; the real work is a few compile fixes, one design issue around shared ports, and some missing system stats.

All of this comes from reading the code and the dependency sources. I haven't built crabkit on this Mac yet.

### What's already portable

- **The async runtime:** on macOS, `compio` (the I/O runtime) automatically uses kqueue, macOS's built-in event system, instead of io_uring; its own `Cargo.toml` sets this up. The runtime settings crabkit uses (`capacity`, `coop_taskrun`, `single_issuer`) still exist on macOS.
- **Linux-only calls already guarded:** the batched UDP send (`sendmmsg`) has a non-Linux fallback in `crates/rtc/src/udp.rs:131`. CPU discovery in `crates/rt/src/lib.rs:369` is Linux-only and falls back to the available core count.
- **Media ports:** each core has its own UDP port, which works the same on macOS.

### What needs to change

1. **Two compile errors.** The `libc` crate doesn't define these for macOS:
   - `crates/redis/src/conn.rs:49` uses `TCP_KEEPIDLE`. Fix: use `socket2`'s `TcpKeepalive`, which already handles both systems.
   - `crates/server/src/main.rs:287` uses `sigtimedwait` for shutdown signals. Fix: a small signal thread using `sigwait`, which both systems have.
   - I couldn't check one more: the workspace turns on `sockudo-ws`'s `avx2` feature. AVX2 is an Intel CPU feature, and that crate's source isn't downloaded locally, so I don't know yet whether it builds on Apple Silicon.

2. **Shared ports behave differently (the main design issue).** On Linux, the per-core TCP listeners (`crates/service/src/net.rs:113`) and TURN sockets share one port, and the kernel spreads connections across cores. macOS lets the sockets share the port but doesn't spread the traffic, so one core would end up with every connection. The fix is that on macOS a single listener accepts connections and passes them to the other cores through the existing cross-core message queues. Linux keeps its current behaviour, and the media path doesn't change.

3. **Missing system stats.** `crates/service/src/metrics.rs` and `crates/service/src/cluster.rs` read memory and CPU figures from `/proc` and `/sys`, which don't exist on macOS. They would report zero there, so a multi-node cluster would treat every macOS node as idle. The fix is to read the same figures through macOS's own system calls.

4. **Scripts.**
   - `e2e/run.sh` (the LiveKit compatibility suite) runs on macOS as-is.
   - `bench/run.sh` uses `taskset` and `e2e/run-splitbrain.sh` uses `setsid`, both Linux-only. Keep both Linux-only, so benchmark numbers stay comparable with the published ones.

5. **CI and releases.**
   - Add a CI job on GitHub's `macos-latest` runner (Apple Silicon) running clippy, the tests and `e2e/run.sh`. It tracks whatever macOS release GitHub is currently on, which is the practical way to stay on the latest version.
   - Add a macOS build to `release.yml` and teach `install.sh` to detect macOS.

### What I'd leave out

- Matching Linux performance or publishing macOS benchmarks. kqueue plus the one-at-a-time send fallback is good enough for development, not for heavy production fan-out.
- Intel Macs, unless you want them; it would be one extra build target.
- Docker on macOS as the solution. Docker runs a Linux VM, and getting WebRTC's UDP media through the VM's network address translation is unreliable.

### Proposed acceptance for this phase

On the current macOS on Apple Silicon:
- `cargo clippy` and `cargo test` pass for the whole workspace.
- `e2e/run.sh crabkit` passes the LiveKit compatibility suite.
- Two browser participants can publish to and subscribe from each other in the demo room on localhost.

And on both systems:
- Linux CI stays green with no change to behaviour.

## Root Cause

No explicit root-cause section was captured; preserve this as a session record, not an inferred diagnosis.

## Corrective Actions

Review and promote only reusable findings.

## Session Metadata

- Harness: claude-code
- Session: f62fcf1d-5e1b-4f51-bd55-b9fd5ad7ffc2
- Captured: 2026-12-05T18:59:48.446153Z
- Project: /Volumes/T7/Projects/references/crabkit

## Changed Paths

- .kbd-orchestrator/current-waypoint.json
- .kbd-orchestrator/project.json
- .kbd-orchestrator/phases/
