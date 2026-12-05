---
type: SessionRecord
id: karpathy-session-350efb84f229ed9d
title: Karpathy session 350efb84f229
tags:
- karpathy
- session-learning
sources:
- resource: session:f62fcf1d-5e1b-4f51-bd55-b9fd5ad7ffc2
generated:
  by: pk/1.11.0
  at: 2026-12-05T20:08:23.533824+00:00
created_at: 2026-12-05T20:08:23.533824+00:00
updated_at: 2026-12-05T20:08:23.533824+00:00
revision: 0
---

## Delta

All 6 changes and their 19 tasks are written. Nothing has been compiled, run or tested yet; under VLBV that all happens once at the B4 boundary, which needs your approval first. Execute stays open.

The task ledger is consistent: `kbd-apply reconcile` reports `Tasks (runtime): 19/19`, `(projection): 19/19`, `(backend): 19/19`, clean.

**What changed, by worker**
- **W1, Rust (Opus):**
  - **Redis keepalive:** `crates/redis` uses socket2's keepalive, and its `libc` dependency was swapped for `socket2`, which was already in `Cargo.lock`.
  - **Shutdown:** `crates/server/src/main.rs` keeps the Linux code unchanged; macOS gets a signal thread with the same drain behaviour.
  - **Shard log:** `crates/rt` logs `shards: N` at startup.
  - **Comments:** the shared-port comments in `crates/service` are corrected.
  - **macOS stats:** real values in `metrics.rs` and `cluster.rs`. After my correction, both files gate code three ways (Linux, macOS, everything else), which is what the contract's Linux-unchanged check expects.
- **W2, test harness (Opus):** under `e2e/macos/`:
  - the stats probe, the two-browser demo script, the wrong-key compatibility check, the test-count check and the skipped-test check
  - `package.json` pinning playwright 1.65.2

  It also added two Go tests, `TestTURNBadCredentials` and `TestShutdownSingleSignalHolds`.
- **W3, CI/release/docs (Sonnet):**
  - a `macos` job in `ci.yml`
  - a native Apple Silicon build in `release.yml`
  - a macOS branch in `install.sh`, plus the `CRABKIT_REPO` override
  - the `CRABKIT_URL` override in `demo/token.php`
  - README and 7 website pages, with no "Linux only" wording left

**Where workers deviated from the plan (each will be tested at B4)**
- **CPU time on macOS** comes from `getrusage`, not the task-info fields, which may not be in nanoseconds. W1 worked this out from memory, not from source.
- **A deprecated Apple function** (`mach_host_self`) is declared locally to get past clippy's deprecation error. That could trip a different lint.
- **No skipped-on-macOS tests:** the list of tests excluded on macOS is empty, because no test currently sits in Linux-only code.

**Added without being asked:** a CI step that uploads e2e logs when the job fails (W3), and `e2e/macos/.gitignore` (W2). Keep or drop, your call.

**Risks for B4**
- macOS has never compiled this code, so more compile errors are likely. The budget allows 2 repair rounds.
- The stats check reports BLOCKED without redis.
- The demo check needs network access for npm and the LiveKit client.

**Approvals I need before running B4**
1. **Push and PR:** push a branch and open a PR. Either your fork with Actions turned on, or upstream to `sockudo/crabkit`. This decides whether the Linux-unchanged and macOS CI checks can pass or stay BLOCKED.
2. **Fork pre-release:** publish one on your fork, for the install-on-macOS check.
3. **`brew install redis`**, for the stats check.
4. **Playwright:** `npm ci` in `e2e/macos` plus the Chromium download, for the demo check.

Any of these can be refused; the matching check is then recorded as BLOCKED, and B4 still runs once. Nothing is committed yet. Should the phase files and code be committed onto a feature branch as part of step 1?

## Root Cause

No explicit root-cause section was captured; preserve this as a session record, not an inferred diagnosis.

## Corrective Actions

Review and promote only reusable findings.

## Session Metadata

- Harness: claude-code
- Session: f62fcf1d-5e1b-4f51-bd55-b9fd5ad7ffc2
- Captured: 2026-12-05T20:08:22.609601Z
- Project: /Volumes/T7/Projects/references/crabkit

## Changed Paths

- .github/workflows/ci.yml
- .github/workflows/release.yml
- .kbd-orchestrator/current-waypoint.json
- .kbd-orchestrator/project.json
- Cargo.lock
- README.md
- crates/redis/Cargo.toml
- crates/redis/src/conn.rs
- crates/rt/src/lib.rs
- crates/server/src/main.rs
- crates/service/src/cluster.rs
- crates/service/src/lib.rs
- crates/service/src/metrics.rs
- crates/service/src/net.rs
- crates/service/src/turn.rs
- demo/token.php
- e2e/go.mod
- website/public/install.sh
- website/src/content/docs/docs/differences.md
- website/src/content/docs/docs/index.mdx
- website/src/content/docs/docs/installation.mdx
- website/src/content/docs/docs/quick-start.mdx
- website/src/content/docs/docs/releases.md
- website/src/content/docs/docs/rewrite.md
- .kbd-orchestrator/model-preflight.json
- .kbd-orchestrator/phases/
- .kbd-orchestrator/position-reminder.txt
- .kbd-orchestrator/position.json
- .prometheus/project.json
- e2e/macos/
- e2e/shutdown_hold_test.go
- e2e/turn_auth_test.go
- openspec/changes/macos-acceptance-harness/
- openspec/changes/macos-ci/
- openspec/changes/macos-docs/
- openspec/changes/macos-host-metrics/
- openspec/changes/macos-portable-runtime/
- openspec/changes/macos-release-install/
