# Document macOS support and the local demo

## Why

Part of KBD phase `macos-platform-support`: crabkit should build, run and pass its LiveKit compatibility suite natively on macOS (Apple Silicon) for development and testing, with Linux unchanged as the production platform. This change covers goals.md rule(s) 3, 8. Evidence and gaps: `.kbd-orchestrator/phases/macos-platform-support/assessment.md`.

## What Changes

- Update README.md and the website docs: macOS on Apple Silicon is supported for development and testing, Linux is recommended for production and benchmarks, and the local demo runs with php -S and CRABKIT_URL=ws://localhost:7880

## Out of scope

- Performance parity and macOS benchmarks (bench/ stays Linux-only)
- Intel Macs (x86_64-apple-darwin)
- Cluster split-brain scripts on macOS
- Docker on macOS as the delivery path
- Single-accept listener redesign unless B4 shows misrouting
- Even load spreading across shards on macOS

## Capabilities

- `developer-docs` (spec delta in `specs/developer-docs/spec.md`)

## Impact

Owner role: docs-release. Depends on: macos-portable-runtime, macos-host-metrics, macos-acceptance-harness, macos-release-install. Acceptance scenarios: SCN-MAC-DOCS-1 in `.kbd-orchestrator/phases/macos-platform-support/adopted-contract.json`.
