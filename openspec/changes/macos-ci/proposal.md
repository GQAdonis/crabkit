# Add a macOS job to CI

## Why

Part of KBD phase `macos-platform-support`: crabkit should build, run and pass its LiveKit compatibility suite natively on macOS (Apple Silicon) for development and testing, with Linux unchanged as the production platform. This change covers goals.md rule(s) 7. Evidence and gaps: `.kbd-orchestrator/phases/macos-platform-support/assessment.md`.

## What Changes

- Add a job with id macos on macos-latest to .github/workflows/ci.yml that runs clippy with warnings denied, cargo test, builds crabkit-server, and runs e2e/run.sh, e2e/run-turn.sh (Homebrew openssl@3 first on PATH) and e2e/run-shutdown.sh; Linux jobs unchanged. The macos job sets job-level env RUSTFLAGS="-D warnings" (as the arm64 job does), overriding the workflow-level x86-64-v3 flags

## Out of scope

- Performance parity and macOS benchmarks (bench/ stays Linux-only)
- Intel Macs (x86_64-apple-darwin)
- Cluster split-brain scripts on macOS
- Docker on macOS as the delivery path
- Single-accept listener redesign unless B4 shows misrouting
- Even load spreading across shards on macOS

## Capabilities

- `ci-platforms` (spec delta in `specs/ci-platforms/spec.md`)

## Impact

Owner role: docs-release. Depends on: macos-portable-runtime, macos-host-metrics. Acceptance scenarios: SCN-MAC-CI-1 in `.kbd-orchestrator/phases/macos-platform-support/adopted-contract.json`.
