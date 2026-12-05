## 1. Add macOS acceptance scripts and the demo URL override

- [x] 1.1 Write e2e/macos/stats-probe.sh: start crabkit --dev with prometheus_port set, scrape /metrics and compare process memory, CPU and open fds with ps and lsof for the same PID; compare node load with sysctl vm.loadavg when cluster mode with a local redis-server is available
- [x] 1.2 Write e2e/macos/demo-two-party.mjs: serve demo/ with php -S, open two Playwright Chromium contexts with fake media in the same room, and check through the RoomService ListParticipants API and WebRTC getStats that each participant receives the other's tracks
- [x] 1.3 Add a TURN bad-credentials negative test to the e2e Go module (gated by TURN_E2E like turn_test.go) so run-turn.sh checks that a wrong password is rejected
- [x] 1.4 (owner docs-release, single writer of demo/) Let demo/token.php return a server URL from a CRABKIT_URL environment variable, keeping wss://crabkit.test as the default
- [x] 1.5 Add TestShutdownSingleSignalHolds to the e2e Go module (gated by SERVER_PID like shutdown_test.go): connect a participant, send one SIGTERM, assert the process is alive after 3 s, then disconnect and assert it exits within 3 s
- [x] 1.6 Write e2e/macos/neg-compat.sh: start crabkit with a scratch LIVEKIT_CONFIG whose devkey secret differs from the suite's, run TestRoomServiceAndWebhooks -v, and pass only if a FAIL line for that test with an authentication error appears
- [x] 1.7 Add e2e/macos/package.json and package-lock.json pinning playwright (version checked against the npm registry at authoring time) for demo-two-party.mjs
- [x] 1.8 Write e2e/macos/build-inventory.sh and e2e/macos/linux-only-tests.txt: count test attributes in crates/ minus the listed Linux-only tests (each with a reason), compare with cargo test -- --list for the workspace or one package (--package), and exit non-zero when fewer tests are listed than expected
- [x] 1.9 Write e2e/macos/compat-run.sh and e2e/macos/env-gated-tests.txt: run e2e/run.sh crabkit -v, collect --- SKIP test names, and fail unless they equal the committed env-gated list (TURN_E2E, SERVER_PID, IO_E2E) and no test FAILs

Task model assignments: see `.kbd-orchestrator/phases/macos-platform-support/plan.md`, section "TASK MODEL ASSIGNMENTS", rows with Change ID `macos-acceptance-harness`. Verification happens only at the phase boundary (VLBV B4).
