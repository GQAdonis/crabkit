# Execution: macos-platform-support

Date: 2026-12-05T19:43:41.067Z
Backend: **hybrid**. OpenSpec changes are driven through kbd-apply for task boundaries; implementation is done by native Claude Code subagents (Agent tool) per the plan's task model assignments.
Readiness: `kbd-phase-readiness-check.sh` → READY (digest acf8c30f…, plan revision 1). method-context: RESOLVED_REFERENCES.
Stage gate: passes with KBD_PACK_ROOT set to the installed pack (without it the gate looked in ~/.claude/shared and failed; noted as install drift).

## Lessons applied (prior-context.md)

- Boundary gates must launch the packaged artifact → no worker runs anything; B4 launches the real binary.
- Collect zero-question approvals at dispatch → the B4 approvals are listed below and requested from the operator before B4.
- Installer tests exercise installer dispatch → the release scenario runs install.sh itself.

## Dispatch (VLBV: workers write code only; no cargo build/check/test/clippy, go test, node or script execution)

| Worker | subagent_type | Model (plan assignment) | Changes / tasks |
|---|---|---|---|
| W1 | rust-implementer | opus (claude-opus-5-5), high | macos-portable-runtime 1.1–1.4; macos-host-metrics 1.1–1.2 |
| W2 | compat-verifier | opus (claude-opus-5-5), medium | macos-acceptance-harness 1.1–1.3, 1.5–1.9 |
| W3 | docs-release | sonnet (claude-sonnet-5-5), medium | macos-acceptance-harness 1.4; macos-release-install 1.1–1.2; macos-ci 1.1; macos-docs 1.1 |

Each route matches the plan's TASK MODEL ASSIGNMENTS rows; nothing was substituted. Allowed non-execution commands: reading the registry sources; `cargo update -w --offline` for lockfile resolution only (W1, if a dependency is added); `npm view` and `npm install --package-lock-only --ignore-scripts` (W2, lockfile only).

Single writer: W1 owns crates/**, Cargo.toml and Cargo.lock; W2 owns e2e/**; W3 owns .github/**, website/**, README.md and demo/**.

## B4 approvals needed from the operator (requested once, before B4)

1. Push feat/macos-platform-support and open a PR (fork-internal with Actions enabled, or upstream).
2. Publish a fork pre-release (CRABKIT_TAG) for SCN-MAC-RELEASE-1.
3. `brew install redis` for SCN-MAC-STATS-1.
4. `npm ci` in e2e/macos plus the Playwright Chromium download.

## Task log

