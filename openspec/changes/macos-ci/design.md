# Design: Add a macOS job to CI

Plan: `.kbd-orchestrator/phases/macos-platform-support/plan.md` (change "macos-ci"). Verification is VLBV: nothing runs until the phase boundary packet.

## Decisions

- New job `macos` on macos-latest, with job-level env RUSTFLAGS="-D warnings" (the workflow level sets x86-64-v3 flags).
- Install Go with actions/setup-go as in the e2e job. Put Homebrew openssl@3 first on PATH for run-turn.sh.
- Steps: clippy, cargo test, cargo build -p crabkit-server, e2e/run.sh crabkit, e2e/run-turn.sh crabkit, e2e/run-shutdown.sh crabkit.
- Linux jobs are unchanged.

## Risks

See plan.md "Trade-offs, cuts and risks".
