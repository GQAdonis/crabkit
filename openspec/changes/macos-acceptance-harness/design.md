# Design: Add macOS acceptance scripts and the demo URL override

Plan: `.kbd-orchestrator/phases/macos-platform-support/plan.md` (change "macos-acceptance-harness"). Verification is VLBV: nothing runs until the phase boundary packet.

## Decisions

- Scripts live in e2e/macos/ and are written, not run, during execute.
- Oracles use sources independent of crabkit: ps, lsof and sysctl for stats; RoomService ListParticipants plus getStats for the demo; committed inventories for test counts and skips.
- The Playwright version is pinned in package-lock.json after checking the npm registry.
- The demo URL override is a two-line change to demo/token.php: getenv("CRABKIT_URL") ?: "wss://crabkit.test".
- stats-probe.sh exit codes: 0 match, 3 MISMATCH, 4 BLOCKED (redis-server unavailable).

## Risks

See plan.md "Trade-offs, cuts and risks".
