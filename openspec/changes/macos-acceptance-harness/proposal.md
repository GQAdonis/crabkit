# Add macOS acceptance scripts and the demo URL override

## Why

Part of KBD phase `macos-platform-support`: crabkit should build, run and pass its LiveKit compatibility suite natively on macOS (Apple Silicon) for development and testing, with Linux unchanged as the production platform. This change covers goals.md rule(s) 3, 4, 5. Evidence and gaps: `.kbd-orchestrator/phases/macos-platform-support/assessment.md`.

## What Changes

- Write e2e/macos/stats-probe.sh: start crabkit --dev with prometheus_port set, scrape /metrics and compare process memory, CPU and open fds with ps and lsof for the same PID; compare node load with sysctl vm.loadavg when cluster mode with a local redis-server is available
- Write e2e/macos/demo-two-party.mjs: serve demo/ with php -S, open two Playwright Chromium contexts with fake media in the same room, and check through the RoomService ListParticipants API and WebRTC getStats that each participant receives the other's tracks
- Add a TURN bad-credentials negative test to the e2e Go module (gated by TURN_E2E like turn_test.go) so run-turn.sh checks that a wrong password is rejected
- Let demo/token.php return a server URL from a CRABKIT_URL environment variable, keeping wss://crabkit.test as the default
- Add TestShutdownSingleSignalHolds to the e2e Go module (gated by SERVER_PID like shutdown_test.go): connect a participant, send one SIGTERM, assert the process is alive after 3 s, then disconnect and assert it exits within 3 s
- Write e2e/macos/neg-compat.sh: start crabkit with a scratch LIVEKIT_CONFIG whose devkey secret differs from the suite's, run TestRoomServiceAndWebhooks -v, and pass only if a FAIL line for that test with an authentication error appears
- Add e2e/macos/package.json and package-lock.json pinning playwright (version checked against the npm registry at authoring time) for demo-two-party.mjs
- Write e2e/macos/build-inventory.sh and e2e/macos/linux-only-tests.txt: count test attributes in crates/ minus the listed Linux-only tests (each with a reason), compare with cargo test -- --list for the workspace or one package (--package), and exit non-zero when fewer tests are listed than expected
- Write e2e/macos/compat-run.sh and e2e/macos/env-gated-tests.txt: run e2e/run.sh crabkit -v, collect --- SKIP test names, and fail unless they equal the committed env-gated list (TURN_E2E, SERVER_PID, IO_E2E) and no test FAILs

## Out of scope

- Performance parity and macOS benchmarks (bench/ stays Linux-only)
- Intel Macs (x86_64-apple-darwin)
- Cluster split-brain scripts on macOS
- Docker on macOS as the delivery path
- Single-accept listener redesign unless B4 shows misrouting
- Even load spreading across shards on macOS

## Capabilities

- `macos-acceptance` (spec delta in `specs/macos-acceptance/spec.md`)

## Impact

Owner role: compat-verifier. Depends on: macos-portable-runtime. Acceptance scenarios: SCN-MAC-DEMO-1 in `.kbd-orchestrator/phases/macos-platform-support/adopted-contract.json`.
