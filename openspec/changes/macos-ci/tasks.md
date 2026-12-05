## 1. Add a macOS job to CI

- [x] 1.1 Add a job with id macos on macos-latest to .github/workflows/ci.yml that runs clippy with warnings denied, cargo test, builds crabkit-server, and runs e2e/run.sh, e2e/run-turn.sh (Homebrew openssl@3 first on PATH) and e2e/run-shutdown.sh; Linux jobs unchanged. The macos job sets job-level env RUSTFLAGS="-D warnings" (as the arm64 job does), overriding the workflow-level x86-64-v3 flags

Task model assignments: see `.kbd-orchestrator/phases/macos-platform-support/plan.md`, section "TASK MODEL ASSIGNMENTS", rows with Change ID `macos-ci`. Verification happens only at the phase boundary (VLBV B4).
