# Publish an Apple Silicon binary and install it with install.sh

## Why

Part of KBD phase `macos-platform-support`: crabkit should build, run and pass its LiveKit compatibility suite natively on macOS (Apple Silicon) for development and testing, with Linux unchanged as the production platform. This change covers goals.md rule(s) 7. Evidence and gaps: `.kbd-orchestrator/phases/macos-platform-support/assessment.md`.

## What Changes

- Add an aarch64-apple-darwin entry to .github/workflows/release.yml built natively on a macOS runner with cargo build --release, with the same smoke test and packaging; update the Linux-only header comment
- Add a Darwin branch to website/public/install.sh: arm64 maps to TARGET aarch64-apple-darwin, the CRABKIT_LIBC check is skipped, x86_64 Darwin is refused with a message containing "Intel Macs are not supported", and the /proc/cpuinfo and io_uring kernel checks run only on Linux; add a documented CRABKIT_REPO override (default sockudo/crabkit) so a fork release can be installed, and list it in the header comment

## Out of scope

- Performance parity and macOS benchmarks (bench/ stays Linux-only)
- Intel Macs (x86_64-apple-darwin)
- Cluster split-brain scripts on macOS
- Docker on macOS as the delivery path
- Single-accept listener redesign unless B4 shows misrouting
- Even load spreading across shards on macOS

## Capabilities

- `release-distribution` (spec delta in `specs/release-distribution/spec.md`)

## Impact

Owner role: docs-release. Depends on: macos-portable-runtime. Acceptance scenarios: SCN-MAC-RELEASE-1 in `.kbd-orchestrator/phases/macos-platform-support/adopted-contract.json`.
