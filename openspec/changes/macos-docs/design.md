# Design: Document macOS support and the local demo

Plan: `.kbd-orchestrator/phases/macos-platform-support/plan.md` (change "macos-docs"). Verification is VLBV: nothing runs until the phase boundary packet.

## Decisions

- The README platform section and the website install/getting-started pages say: macOS on Apple Silicon is supported for development and testing; Linux is recommended for production and benchmarks.
- Document the local demo (php -S -t demo, CRABKIT_URL=ws://localhost:7880) and CRABKIT_REPO.
- Remove the "Linux only" claims.

## Risks

See plan.md "Trade-offs, cuts and risks".
