## ADDED Requirements

### Requirement: macOS CI job

The ci workflow SHALL include a job named macos on macos-latest that runs clippy with warnings denied, cargo test, e2e/run.sh, e2e/run-turn.sh and e2e/run-shutdown.sh, with job-level RUSTFLAGS="-D warnings". It runs on pull requests and pushes to main, like the other jobs.

#### Scenario: macOS CI job

- **WHEN** A pull request runs ci
- **THEN** the macos job runs every listed step and succeeds
- Acceptance scenario: SCN-MAC-CI-1 (adopted-contract.json)
