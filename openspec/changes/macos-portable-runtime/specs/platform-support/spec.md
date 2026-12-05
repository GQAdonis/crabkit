## ADDED Requirements

### Requirement: macOS build and tests

On current macOS on Apple Silicon (aarch64-apple-darwin), the workspace SHALL pass `cargo clippy --workspace --all-targets --locked` with warnings denied and `cargo test --workspace --locked`.

#### Scenario: macOS build and tests

- **WHEN** A contributor runs the lint and test commands on an Apple Silicon Mac
- **THEN** clippy reports no warnings, and every listed test passes with no fewer tests than the inventory expects
- Acceptance scenario: SCN-MAC-BUILD-1 (adopted-contract.json)
- Evidence: crates/redis/src/conn.rs:49 (TCP_KEEPIDLE) and crates/server/src/main.rs:287 (sigtimedwait) block compilation today.
- Exceptions: tests that are Linux-only by design are listed with reasons in e2e/macos/linux-only-tests.txt.
- Unknowns: further compile errors first seen at B4.

### Requirement: macOS LiveKit compatibility

A macOS-built crabkit SHALL pass the server-sdk-go e2e suite (`e2e/run.sh crabkit`), skipping only the env-gated tests.

#### Scenario: macOS LiveKit compatibility

- **WHEN** The e2e suite runs against crabkit --dev on macOS
- **THEN** no test fails and only the TURN_E2E, SERVER_PID and IO_E2E gated tests skip
- Acceptance scenario: SCN-MAC-COMPAT-1 (adopted-contract.json)
- Evidence: the same suite passed on Linux in upstream ci for 673937d.

### Requirement: Multi-shard connections on macOS

A multi-shard macOS server SHALL serve signaling and TURN clients correctly. macOS SO_REUSEPORT concentrates accepts and TURN datagrams on one shard; cross-shard handoff (ShardMsg::Signal/Link/Agent) keeps signaling correct, and even load spreading is not required. The server SHALL log "shards: N" once at startup.

#### Scenario: Multi-shard connections on macOS

- **WHEN** crabkit runs with threads 0 on a Mac with more than one logical core and TURN enabled
- **THEN** TURN relay-only clients connect, bad credentials get 401, and the startup log reports one shard per logical core
- Acceptance scenario: SCN-MAC-SHARD-1 (adopted-contract.json)
- Exceptions: load distribution is not measured.
- Unknowns: whether macOS keeps each TURN 5-tuple on one socket.

### Requirement: Graceful shutdown on macOS

On macOS the first SIGTERM SHALL start a drain (no new rooms; the server waits for participants, polling about once a second and honoring max_drain_time), and a second SIGTERM SHALL force exit with SERVER_SHUTDOWN, as on Linux.

#### Scenario: Graceful shutdown on macOS

- **WHEN** A participant is connected and the server receives one SIGTERM, then a second
- **THEN** after the first signal the server keeps running while the participant is connected; after the second it exits within 5 s
- Acceptance scenario: SCN-MAC-SHUTDOWN-1 (adopted-contract.json)

### Requirement: Linux unchanged

Linux behavior SHALL stay as it is: io_uring, SO_REUSEPORT spreading, sigtimedwait shutdown, /proc and /sys stats and the media path, all kept behind cfg(target_os = "linux").

#### Scenario: Linux unchanged

- **WHEN** The ci workflow runs on a pull request with the phase changes
- **THEN** every Linux job (check, arm64, fuzz, e2e, cluster, docker) succeeds
- Acceptance scenario: SCN-LINUX-1 (adopted-contract.json)
- Evidence: the upstream ci run for 673937d succeeded.
