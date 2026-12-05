# Report real process and node stats on macOS

## Why

Part of KBD phase `macos-platform-support`: crabkit should build, run and pass its LiveKit compatibility suite natively on macOS (Apple Silicon) for development and testing, with Linux unchanged as the production platform. This change covers goals.md rule(s) 5. Evidence and gaps: `.kbd-orchestrator/phases/macos-platform-support/assessment.md`.

## What Changes

- Add a macOS path for process_stats in crates/service/src/metrics.rs: resident memory, CPU seconds and open file descriptors from libproc/getrusage; the Linux /proc path is unchanged
- Add a macOS path for SysStats in crates/service/src/cluster.rs: CPU load, CPU count, load averages and memory from host statistics, sysctl and getloadavg; the Linux /proc and /sys path is unchanged

## Out of scope

- Performance parity and macOS benchmarks (bench/ stays Linux-only)
- Intel Macs (x86_64-apple-darwin)
- Cluster split-brain scripts on macOS
- Docker on macOS as the delivery path
- Single-accept listener redesign unless B4 shows misrouting
- Even load spreading across shards on macOS

## Capabilities

- `host-metrics` (spec delta in `specs/host-metrics/spec.md`)

## Impact

Owner role: rust-implementer. Depends on: macos-portable-runtime. Acceptance scenarios: SCN-MAC-STATS-1 in `.kbd-orchestrator/phases/macos-platform-support/adopted-contract.json`.
