# PLAN: macos-platform-support
Project: crabkit
Date: 2026-12-05
OpenSpec available: YES (2.3.0, pack-pinned; refresh receipt 2026-12-05T19:19Z: already current)
Changes to implement: 6
Verification method: VLBV. No build, test, lint or script runs until the B4 boundary packet.

## User outcome and why it matters

A crabkit contributor or LiveKit SDK user on an Apple Silicon Mac can build, run and test crabkit natively, use it with the browser demo and SDKs, and install a released binary. Linux stays the production platform with unchanged behavior. Today the workspace does not compile on macOS, so Mac users cannot run crabkit at all without a Linux VM.

Business rules: goals.md rules 1–8 (operator-approved 2026-12-05). Acceptance contract: `adopted-contract.json` (10 scenarios; digest in "Adoption record" below).

## Lessons from prior context that shape this plan

- "External integrations require at least one real-service test": SCN-LINUX-1 and SCN-MAC-CI-1 use a real GitHub Actions pull-request run. They become BLOCKED, not PASS, if no run exists.
- "Default MVP verification demos to agent-run with recorded authorization": the browser demo (SCN-MAC-DEMO-1) is agent-run with Playwright.
- "Installer behavior tests must exercise installer dispatch": SCN-MAC-RELEASE-1 runs the real install.sh against a real release asset, and its negative control runs install.sh itself.
- "Require OpenSpec spec deltas during planning": every change carries a spec delta before execute.
- "Boundary gates must launch the packaged artifact": scenarios start the built crabkit binary through its real entry points.
- "Collect zero-question execution approvals at dispatch": B4 approvals are listed once below so they can be collected together.

## CHANGE LIST (ordered)

1. macos-portable-runtime: Compile and shut down cleanly on macOS
   - Scope: Rust crates
   - Depends on: NONE
   - Recommended agent: rust-implementer (Claude Code native subagent)
   - Goals covered: 1, 4, 8a
   - Spec delta: openspec/changes/macos-portable-runtime/specs/platform-support/spec.md
   - Est. complexity: M
   - Customer value: HIGH
   - Tasks:
     - 1.1 Replace the libc TCP keepalive calls in crates/redis/src/conn.rs with socket2 TcpKeepalive (idle, interval, retries where the platform supports them)
     - 1.2 Make the shutdown signal wait in crates/server/src/main.rs portable: keep sigtimedwait on Linux; on macOS wait in a dedicated sigwait thread that feeds a channel read with a 1 s timeout, preserving the drain tick, max_drain_time and drain-then-force
     - 1.3 Correct the SO_REUSEPORT comments in crates/service/src/lib.rs, net.rs and turn.rs: Linux spreads connections; macOS concentrates them and cross-shard handoff keeps signaling correct
     - 1.4 Log the shard count once at startup at info level as "shards: N" (crates/server or crates/rt), so operators and the boundary packet can see how many shards run

2. macos-host-metrics: Report real process and node stats on macOS
   - Scope: Rust crates
   - Depends on: macos-portable-runtime
   - Recommended agent: rust-implementer (Claude Code native subagent)
   - Goals covered: 5
   - Spec delta: openspec/changes/macos-host-metrics/specs/host-metrics/spec.md
   - Est. complexity: M
   - Customer value: MEDIUM
   - Tasks:
     - 1.1 Add a macOS path for process_stats in crates/service/src/metrics.rs: resident memory, CPU seconds and open file descriptors from libproc/getrusage; the Linux /proc path is unchanged
     - 1.2 Add a macOS path for SysStats in crates/service/src/cluster.rs: CPU load, CPU count, load averages and memory from host statistics, sysctl and getloadavg; the Linux /proc and /sys path is unchanged

3. macos-acceptance-harness: Add macOS acceptance scripts and the demo URL override
   - Scope: e2e scripts (and demo/token.php via docs-release)
   - Depends on: macos-portable-runtime
   - Recommended agent: compat-verifier (Claude Code native subagent)
   - Goals covered: 3, 4, 5
   - Spec delta: openspec/changes/macos-acceptance-harness/specs/macos-acceptance/spec.md
   - Est. complexity: L
   - Customer value: HIGH
   - Tasks:
     - 1.1 Write e2e/macos/stats-probe.sh: start crabkit --dev with prometheus_port set, scrape /metrics and compare process memory, CPU and open fds with ps and lsof for the same PID; compare node load with sysctl vm.loadavg when cluster mode with a local redis-server is available
     - 1.2 Write e2e/macos/demo-two-party.mjs: serve demo/ with php -S, open two Playwright Chromium contexts with fake media in the same room, and check through the RoomService ListParticipants API and WebRTC getStats that each participant receives the other's tracks
     - 1.3 Add a TURN bad-credentials negative test to the e2e Go module (gated by TURN_E2E like turn_test.go) so run-turn.sh checks that a wrong password is rejected
     - 1.4 (owner docs-release, single writer of demo/) Let demo/token.php return a server URL from a CRABKIT_URL environment variable, keeping wss://crabkit.test as the default
     - 1.5 Add TestShutdownSingleSignalHolds to the e2e Go module (gated by SERVER_PID like shutdown_test.go): connect a participant, send one SIGTERM, assert the process is alive after 3 s, then disconnect and assert it exits within 3 s
     - 1.6 Write e2e/macos/neg-compat.sh: start crabkit with a scratch LIVEKIT_CONFIG whose devkey secret differs from the suite's, run TestRoomServiceAndWebhooks -v, and pass only if a FAIL line for that test with an authentication error appears
     - 1.7 Add e2e/macos/package.json and package-lock.json pinning playwright (version checked against the npm registry at authoring time) for demo-two-party.mjs
     - 1.8 Write e2e/macos/build-inventory.sh and e2e/macos/linux-only-tests.txt: count test attributes in crates/ minus the listed Linux-only tests (each with a reason), compare with cargo test -- --list for the workspace or one package (--package), and exit non-zero when fewer tests are listed than expected
     - 1.9 Write e2e/macos/compat-run.sh and e2e/macos/env-gated-tests.txt: run e2e/run.sh crabkit -v, collect --- SKIP test names, and fail unless they equal the committed env-gated list (TURN_E2E, SERVER_PID, IO_E2E) and no test FAILs

4. macos-ci: Add a macOS job to CI
   - Scope: CI, release, installer, docs
   - Depends on: macos-portable-runtime, macos-host-metrics
   - Recommended agent: docs-release (Claude Code native subagent)
   - Goals covered: 7
   - Spec delta: openspec/changes/macos-ci/specs/ci-platforms/spec.md
   - Est. complexity: S
   - Customer value: MEDIUM
   - Tasks:
     - 1.1 Add a job with id macos on macos-latest to .github/workflows/ci.yml that runs clippy with warnings denied, cargo test, builds crabkit-server, and runs e2e/run.sh, e2e/run-turn.sh (Homebrew openssl@3 first on PATH) and e2e/run-shutdown.sh; Linux jobs unchanged. The macos job sets job-level env RUSTFLAGS="-D warnings" (as the arm64 job does), overriding the workflow-level x86-64-v3 flags

5. macos-release-install: Publish an Apple Silicon binary and install it with install.sh
   - Scope: CI, release, installer, docs
   - Depends on: macos-portable-runtime
   - Recommended agent: docs-release (Claude Code native subagent)
   - Goals covered: 7
   - Spec delta: openspec/changes/macos-release-install/specs/release-distribution/spec.md
   - Est. complexity: M
   - Customer value: MEDIUM
   - Tasks:
     - 1.1 Add an aarch64-apple-darwin entry to .github/workflows/release.yml built natively on a macOS runner with cargo build --release, with the same smoke test and packaging; update the Linux-only header comment
     - 1.2 Add a Darwin branch to website/public/install.sh: arm64 maps to TARGET aarch64-apple-darwin, the CRABKIT_LIBC check is skipped, x86_64 Darwin is refused with a message containing "Intel Macs are not supported", and the /proc/cpuinfo and io_uring kernel checks run only on Linux; add a documented CRABKIT_REPO override (default sockudo/crabkit) so a fork release can be installed, and list it in the header comment

6. macos-docs: Document macOS support and the local demo
   - Scope: CI, release, installer, docs
   - Depends on: macos-portable-runtime, macos-host-metrics, macos-acceptance-harness, macos-release-install
   - Recommended agent: docs-release (Claude Code native subagent)
   - Goals covered: 3, 8
   - Spec delta: openspec/changes/macos-docs/specs/developer-docs/spec.md
   - Est. complexity: S
   - Customer value: MEDIUM
   - Tasks:
     - 1.1 Update README.md and the website docs: macOS on Apple Silicon is supported for development and testing, Linux is recommended for production and benchmarks, and the local demo runs with php -S and CRABKIT_URL=ws://localhost:7880

### Ordering rationale

1. `macos-portable-runtime` goes first: nothing on macOS works until the workspace compiles, and the shutdown rewrite is part of the same compile blocker.
2. Round 2 runs three changes in parallel, each depending only on the runtime change:
   - `macos-host-metrics` closes the last Rust gap.
   - `macos-acceptance-harness` supplies the oracles and negative controls for the demo, stats, TURN, shutdown and compatibility, plus the demo URL override that the demo scenario needs.
   - `macos-release-install` is independent of the others.
3. `macos-ci` waits for the metrics change, so the macOS job runs the complete workspace.
4. `macos-docs` comes last, so it documents the commands, the installer variable and the demo flow that were actually built.

### Rejected alternatives

- **Single accept listener with handoff on macOS.** Cross-shard handoff already keeps signaling correct (assessment), so this redesign is excluded unless B4 shows misrouting.
- **Forcing one shard on macOS.** It would hide multi-shard bugs from Mac developers.
- **The `sysinfo` crate for stats.** It is a large dependency for four numbers. The plan prefers `libc` (libproc, getrusage, getloadavg, sysctl, host statistics). If `libc` lacks a symbol, the implementer records it and `mach2` is the fallback, checked against crates.io first.
- **Linux checks in local Docker.** Docker's default seccomp profile blocks io_uring, so the evidence would not represent production. GitHub Actions is the oracle.
- **Installing from an upstream pre-release.** We do not control upstream releases. A documented `CRABKIT_REPO` override (default `sockudo/crabkit`, so behavior is unchanged) lets a fork pre-release serve as evidence. This adds a new public installer variable; docs cover it.

## TASK MODEL ASSIGNMENTS

| Phase path | Change ID | Backend task ID | Requirements | Provider/model | Reasoning effort | Rationale and dated evidence | Harness and route | Worker launch and handoff | Native alternative | Availability and verification | Prerequisites |
|---|---|---|---|---|---|---|---|---|---|---|---|
| macos-platform-support | macos-portable-runtime | 1.1 | Replace the libc TCP keepalive calls in crates/redis/src/conn.rs with socket2 TcpKeepalive (idle, in | anthropic/claude-opus-5-5 | high | Unsafe FFI to libproc/mach and signal handling need careful reasoning about safety and cfg gating; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type rust-implementer, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills prometheus-rust-workspace, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-portable-runtime | 1.2 | Make the shutdown signal wait in crates/server/src/main.rs portable: keep sigtimedwait on Linux | anthropic/claude-opus-5-5 | high | Unsafe FFI to libproc/mach and signal handling need careful reasoning about safety and cfg gating; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type rust-implementer, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills prometheus-rust-workspace, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-portable-runtime | 1.3 | Correct the SO_REUSEPORT comments in crates/service/src/lib.rs, net.rs and turn.rs: Linux spreads co | anthropic/claude-opus-5-5 | high | Unsafe FFI to libproc/mach and signal handling need careful reasoning about safety and cfg gating; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type rust-implementer, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills prometheus-rust-workspace, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-portable-runtime | 1.4 | Log the shard count once at startup at info level as "shards: N" (crates/server or crates/rt), so op | anthropic/claude-opus-5-5 | high | Unsafe FFI to libproc/mach and signal handling need careful reasoning about safety and cfg gating; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type rust-implementer, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills prometheus-rust-workspace, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-host-metrics | 1.1 | Add a macOS path for process_stats in crates/service/src/metrics.rs: resident memory, CPU seconds an | anthropic/claude-opus-5-5 | high | Unsafe FFI to libproc/mach and signal handling need careful reasoning about safety and cfg gating; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type rust-implementer, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills prometheus-rust-workspace, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-host-metrics | 1.2 | Add a macOS path for SysStats in crates/service/src/cluster.rs: CPU load, CPU count, load averages a | anthropic/claude-opus-5-5 | high | Unsafe FFI to libproc/mach and signal handling need careful reasoning about safety and cfg gating; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type rust-implementer, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills prometheus-rust-workspace, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-acceptance-harness | 1.1 | Write e2e/macos/stats-probe.sh: start crabkit --dev with prometheus_port set, scrape /metrics and co | anthropic/claude-opus-5-5 | medium | Scripted oracles must stay independent of the system under test; moderate reasoning, multi-tool; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type compat-verifier, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-acceptance-harness | 1.2 | Write e2e/macos/demo-two-party.mjs: serve demo/ with php -S, open two Playwright Chromium contexts w | anthropic/claude-opus-5-5 | medium | Scripted oracles must stay independent of the system under test; moderate reasoning, multi-tool; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type compat-verifier, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-acceptance-harness | 1.3 | Add a TURN bad-credentials negative test to the e2e Go module (gated by TURN_E2E like turn_test.go)  | anthropic/claude-opus-5-5 | medium | Scripted oracles must stay independent of the system under test; moderate reasoning, multi-tool; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type compat-verifier, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-acceptance-harness | 1.4 | Let demo/token.php return a server URL from a CRABKIT_URL environment variable, keeping wss://crabki | anthropic/claude-sonnet-5-5 | medium | Bounded YAML, shell and prose edits with clear specs; Sonnet suits it at lower cost; evidence: Agent tool schema in this session (2026-12-05) exposes model "sonnet" for subagents | Claude Code (this session), native | Agent tool, subagent_type docs-release, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-acceptance-harness | 1.5 | Add TestShutdownSingleSignalHolds to the e2e Go module (gated by SERVER_PID like shutdown_test.go):  | anthropic/claude-opus-5-5 | medium | Scripted oracles must stay independent of the system under test; moderate reasoning, multi-tool; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type compat-verifier, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-acceptance-harness | 1.6 | Write e2e/macos/neg-compat.sh: start crabkit with a scratch LIVEKIT_CONFIG whose devkey secret diffe | anthropic/claude-opus-5-5 | medium | Scripted oracles must stay independent of the system under test; moderate reasoning, multi-tool; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type compat-verifier, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-acceptance-harness | 1.7 | Add e2e/macos/package.json and package-lock.json pinning playwright (version checked against the npm | anthropic/claude-opus-5-5 | medium | Scripted oracles must stay independent of the system under test; moderate reasoning, multi-tool; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type compat-verifier, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-acceptance-harness | 1.8 | Write e2e/macos/build-inventory.sh and e2e/macos/linux-only-tests.txt: count test attributes in crat | anthropic/claude-opus-5-5 | medium | Scripted oracles must stay independent of the system under test; moderate reasoning, multi-tool; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type compat-verifier, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-acceptance-harness | 1.9 | Write e2e/macos/compat-run.sh and e2e/macos/env-gated-tests.txt: run e2e/run.sh crabkit -v, collect  | anthropic/claude-opus-5-5 | medium | Scripted oracles must stay independent of the system under test; moderate reasoning, multi-tool; evidence: Agent tool schema in this session (2026-12-05) exposes model "opus" for subagents | Claude Code (this session), native | Agent tool, subagent_type compat-verifier, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-ci | 1.1 | Add a job with id macos on macos-latest to .github/workflows/ci.yml that runs clippy with warnings d | anthropic/claude-sonnet-5-5 | medium | Bounded YAML, shell and prose edits with clear specs; Sonnet suits it at lower cost; evidence: Agent tool schema in this session (2026-12-05) exposes model "sonnet" for subagents | Claude Code (this session), native | Agent tool, subagent_type docs-release, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-release-install | 1.1 | Add an aarch64-apple-darwin entry to .github/workflows/release.yml built natively on a macOS runner  | anthropic/claude-sonnet-5-5 | medium | Bounded YAML, shell and prose edits with clear specs; Sonnet suits it at lower cost; evidence: Agent tool schema in this session (2026-12-05) exposes model "sonnet" for subagents | Claude Code (this session), native | Agent tool, subagent_type docs-release, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-release-install | 1.2 | Add a Darwin branch to website/public/install.sh: arm64 maps to TARGET aarch64-apple-darwin, the CRA | anthropic/claude-sonnet-5-5 | medium | Bounded YAML, shell and prose edits with clear specs; Sonnet suits it at lower cost; evidence: Agent tool schema in this session (2026-12-05) exposes model "sonnet" for subagents | Claude Code (this session), native | Agent tool, subagent_type docs-release, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |
| macos-platform-support | macos-docs | 1.1 | Update README.md and the website docs: macOS on Apple Silicon is supported for development and testi | anthropic/claude-sonnet-5-5 | medium | Bounded YAML, shell and prose edits with clear specs; Sonnet suits it at lower cost; evidence: Agent tool schema in this session (2026-12-05) exposes model "sonnet" for subagents | Claude Code (this session), native | Agent tool, subagent_type docs-release, cwd /Volumes/T7/Projects/references/crabkit, scope = files named in the task, skills none, result = edited files + note in execution.md; no cargo, go or node runs | Codex or OpenCode with an equivalent frontier model: documentation-verified only | configured (native Claude Code); not exercised yet | none |

Reviewer and security-reviewer stay dormant until B4, then run once over the whole phase diff. The cross-model judge was unavailable in assess and in plan (JUDGE_MODEL_COLLISION), so the plan reviews were same-family.

## EXECUTION ROUND ORDER

- Round 1: macos-portable-runtime
- Round 2 (parallel): macos-host-metrics, macos-acceptance-harness, macos-release-install
- Round 3: macos-ci
- Round 4: macos-docs

Single-writer rule: rust-implementer is the only writer of `crates/**`, compat-verifier of `e2e/**`, and docs-release of `.github/**`, `website/**`, `README.md` and `demo/**` (including harness task 1.4).

## COMMANDS TO RUN (emit change structures)

node "$KBD_ORCHESTRATOR_ROOT/shared/openspec/cli.mjs" run --project /Volumes/T7/Projects/references/crabkit -- new change macos-portable-runtime
node "$KBD_ORCHESTRATOR_ROOT/shared/openspec/cli.mjs" run --project /Volumes/T7/Projects/references/crabkit -- new change macos-host-metrics
node "$KBD_ORCHESTRATOR_ROOT/shared/openspec/cli.mjs" run --project /Volumes/T7/Projects/references/crabkit -- new change macos-acceptance-harness
node "$KBD_ORCHESTRATOR_ROOT/shared/openspec/cli.mjs" run --project /Volumes/T7/Projects/references/crabkit -- new change macos-ci
node "$KBD_ORCHESTRATOR_ROOT/shared/openspec/cli.mjs" run --project /Volumes/T7/Projects/references/crabkit -- new change macos-release-install
node "$KBD_ORCHESTRATOR_ROOT/shared/openspec/cli.mjs" run --project /Volumes/T7/Projects/references/crabkit -- new change macos-docs

## Contract binding

- Contract: `.kbd-orchestrator/phases/macos-platform-support/adopted-contract.json` (v2).
- Calibration: `calibration.json`, sha256 `36530c2227770e687fec76fab1580bfa9dfcf61e14bd187f7b0ba09c7e67cdd5`. Its examples come from the operator-approved goals.md; there was no separate owner review of examples.
- Method: VLBV, pack 1.24.0, reference sha256 `83becd79…80c2`. The specDeltaDigest is stamped at adoption.
- Freshness: per-scenario `invalidationKeys`.
- Budgets: 240 min, 400 tool calls, 2 repair attempts, a no-progress limit of 3, tokens UNKNOWN (falls back to the tool-call ceiling). Exhaustion means checkpoint and BLOCKED.
- Worker route: Claude Code, claude-opus-5-5 lead, native subagents per the table above, at most 2 review rounds.

### Scenario → task coverage

| Scenario | Mandatory | Owner tasks | Packet commands |
|---|---|---|---|
| SCN-MAC-BUILD-1 | yes | macos-portable-runtime/1.1<br>macos-portable-runtime/1.2<br>macos-host-metrics/1.1<br>macos-host-metrics/1.2<br>macos-acceptance-harness/1.8 | scn-build-1, neg-build-1 |
| SCN-MAC-COMPAT-1 | yes | macos-portable-runtime/1.1<br>macos-portable-runtime/1.2<br>macos-acceptance-harness/1.6<br>macos-acceptance-harness/1.9 | scn-compat-1, neg-compat-1 |
| SCN-MAC-DEMO-1 | yes | macos-acceptance-harness/1.2<br>macos-acceptance-harness/1.4<br>macos-acceptance-harness/1.7 | scn-demo-1, neg-demo-1 |
| SCN-MAC-SHARD-1 | yes | macos-portable-runtime/1.3<br>macos-portable-runtime/1.4<br>macos-acceptance-harness/1.3 | scn-shard-1, neg-shard-1 |
| SCN-MAC-STATS-1 | yes | macos-host-metrics/1.1<br>macos-host-metrics/1.2<br>macos-acceptance-harness/1.1 | scn-stats-1, neg-stats-1 |
| SCN-MAC-SHUTDOWN-1 | yes | macos-portable-runtime/1.2<br>macos-acceptance-harness/1.5 | scn-shutdown-1, neg-shutdown-1 |
| SCN-LINUX-1 | yes | macos-portable-runtime/1.1<br>macos-portable-runtime/1.2<br>macos-host-metrics/1.1<br>macos-host-metrics/1.2<br>macos-ci/1.1 | scn-linux-1, neg-linux-1 |
| SCN-MAC-CI-1 | yes | macos-ci/1.1 | scn-linux-1, neg-ci-1 |
| SCN-MAC-RELEASE-1 | yes | macos-release-install/1.1<br>macos-release-install/1.2 | scn-release-1, neg-release-1 |
| SCN-MAC-DOCS-1 | no | macos-docs/1.1 | scn-docs-1, neg-docs-1 |

### Boundary packet (B4, run once after all six changes are written)

1. `build-lint` (clippy with `RUSTFLAGS="-D warnings"`), then `build-server`.
2. Local scenarios and negative controls on this Mac (macOS 26.7.4 arm64; Go 1.27.4, PHP 8.5.10, Homebrew OpenSSL 3.6.4 and yq are present; redis-server is not installed, so STATS-1 is BLOCKED unless `brew install redis` is approved):
   - BUILD, COMPAT, SHUTDOWN, SHARD, STATS, DEMO
3. Remote: push `feat/macos-platform-support` and open a pull request, then run `scn-linux-1`. It waits for the ci run whose head SHA matches HEAD and records LINUX-1 and CI-1.
4. RELEASE-1 with an operator-approved fork pre-release (`CRABKIT_TAG`). Without one it is BLOCKED.
5. DOCS-1 guards.
6. Cleanup and receipts. Then a one-time adversarial diff review (reviewer and security-reviewer).

**Approvals needed at B4:**
- `brew install redis`, for the node-load part of SCN-MAC-STATS-1 (without it STATS-1 is BLOCKED)
- push the branch and open a PR (fork-internal against `GQAdonis/crabkit` main with Actions enabled, or upstream to `sockudo/crabkit`)
- publish a fork pre-release
- `npm install` in `e2e/macos`, plus the Playwright Chromium download

## Trade-offs, cuts and risks (stated plainly)

- **More compile errors are likely at B4.** Only two macOS compile errors are known, and under VLBV the first macOS build happens at B4. The budget allows 2 repair attempts; once they are used up the phase is BLOCKED.
- **Uneven shard load is accepted, not measured.** The shard scenario checks correctness and the shard count, not distribution.
- **Three scenarios depend on decisions outside the code.** LINUX-1 and CI-1 need a pull-request CI run (ci.yml runs only on pushes to main and on PRs, and the fork has no runs today). RELEASE-1 needs a fork pre-release. Any of them can end BLOCKED even if the code is correct.
- **Node load needs Redis.** It is only observable in cluster mode with Redis, which is not installed here. Without the `brew install redis` approval, SCN-MAC-STATS-1 is BLOCKED, not PASS.
- **The demo uses fake media.** It also needs network access for the livekit-client CDN. Real cameras and Safari are not covered.
- **`neg-linux-1` is a static guard.** Real Linux discrimination comes only from CI.
- **Review was same-family (Claude reviewing Claude) in both stages.**

## Adoption record

- Contract: `adopted-contract.json`, sha256 `acf8c30f8956612c6407f8020b14572364b1b105d2fcd33ec745d410941871d2`
- Decision: `contract-adoption-macos-platform-support-acf8c30f`, bound at plan revision 1
- specDeltaDigest: `9e2b0ea5cc217ba76624a8f176f03a7a658510f5044f332c8b2700b3b9e7c201`
- Registered: 6 changes and 19 tasks. Backend task IDs are the tasks.md ordinals shown by `kbd-apply list`; scenarios qualify them as `<change>/<id>`.
- OpenSpec: `validate --all --strict` passes (6/6).

## Adversarial review

- **Round 1** (harness-native artifact-critic, same family; the REST judge returned JUDGE_MODEL_COLLISION, exit 4): 6 CRITICAL, 9 WARNING, 2 SUGGESTION. All were addressed in revision 2. Recorded in `review/plan/findings-r1.json`.
- **Round 2:** 3 CRITICAL, 5 WARNING, 1 SUGGESTION. All were applied in revision 3:
  - scn-linux-1 now asserts job conclusions and greps the macos job log
  - scn-build-1 now enforces the inventory comparison via build-inventory.sh
  - scn-shard-1 now asserts the shard count from a new "shards: N" startup log line (task 1.4)
  - release assertions added; refusal wording fixed
  - redis approval added, with STATS-1 BLOCKED rather than partly passing
  - neg-build-1 replaced with a cfg-gating fixture
  - SKIP set enforced via compat-run.sh
  - CI-1 renamed

## Unresolved review findings

- The review cap (2 rounds) has been reached. The round-2 fixes were applied but **not re-reviewed**. B4's reviewer should check the boundary commands first.
- No reviewer has seen the boundary commands run. They can still contain shell mistakes that only show up at B4. One B5 repair attempt is budgeted for packet defects as well as product defects.

PLAN COMPLETE
