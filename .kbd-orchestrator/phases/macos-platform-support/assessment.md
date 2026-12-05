ASSESSMENT: macos-platform-support
Project: crabkit
Date: 2026-12-05
Codebase baseline: crabkit 0.1.0 (main @ 5378860) is a Linux-only, io_uring, thread-per-core LiveKit-compatible SFU; most platform-specific code is already cfg-gated, with two hard compile blockers, one Linux-only socket-spreading assumption and Linux-only /proc stats remaining.
Cross-tool progress: none

## Intended outcome and why it matters

A developer on a current Mac (Apple Silicon) can clone crabkit, build it, run it and develop against it natively, and CI proves that on every change, without degrading Linux, which stays the production and benchmark platform. Today the README badge says "platform: linux (io_uring)" and every Mac contributor must use a Linux VM or remote box. (Operator request 2026-12-05: "get this working on the mac os platform as well as linux"; scope adopted by the operator from the recommendation: native port, macOS = dev/test, Linux = production.)

## Prior lessons applied

- "Boundary gates must launch the packaged artifact" — the B4 packet must build and launch `crabkit` (the real server binary) on macOS and run e2e/run.sh against it, not only `cargo test`.
- "Discover test environment state instead of encoding checkout assumptions" — macOS CI must not inherit Linux assumptions (taskset, setsid, /proc, io_uring seccomp) in any script the macOS job runs.
- "External integrations require at least one real-service test" — the LiveKit server-sdk-go suite (real SDK, real signaling/media) and a real browser join are the macOS acceptance oracles; unit tests alone do not count.
- "Operator controls PR merges" — merges remain operator-owned.

## Knowledge gaps

None recorded in prior-context.md.

IMPLEMENTATION STATUS
- Async runtime on macOS: DONE (by dependency) — compio-driver 0.12.5 depends on `polling` (kqueue) unconditionally for `cfg(all(unix, not(target_os = "linux")))`; the workspace's `io-uring` feature only applies on Linux. ProactorBuilder methods used in crates/rt/src/lib.rs (capacity, coop_taskrun, single_issuer) and RuntimeBuilder::thread_affinity are unconditional APIs.
- CPU discovery / pinning: DONE — crates/rt/src/lib.rs:369 sched_getaffinity is cfg(linux) with available_parallelism fallback. Pinning on macOS is advisory at best (no hard affinity); acceptable for dev/test.
- Batched UDP transmit: DONE — crates/rtc/src/udp.rs:111 sendmmsg is cfg(linux); :131 non-Linux per-datagram fallback exists.
- Per-shard media UDP ports: DONE — one port per shard (base + i); bind_media_socket(*bind, false) at crates/rtc/src/lib.rs:69, no reuseport dependency on the media path.
- ICE-TCP listeners: DONE — per-shard port (cfg.rtc.tcp_port + shard, crates/service/src/net.rs:365-375); SO_REUSEPORT there is on a port unique to each shard, so macOS semantics do not matter.
- Browser demo serving: MISSING (setup undefined) — demo/index.html:121 fetches token.php, so the demo needs a PHP server (`php -S` serving demo/). Stock macOS ships no PHP (this host has Homebrew /opt/homebrew/bin/php). The plan must name the serving command, how token.php's URL/key/secret point at the local crabkit (devkey/secret in --dev), and the evidence that both participants received the other's tracks.
- Redis TCP keepalive: MISSING (compile blocker) — crates/redis/src/conn.rs:49 uses libc::TCP_KEEPIDLE, which libc does not define for Apple targets (macOS name is TCP_KEEPALIVE).
- Shutdown signal handling: MISSING (compile blocker) — crates/server/src/main.rs:287 uses libc::sigtimedwait, not available on macOS. Drain-then-force semantics (first signal drains, second forces) must be preserved, and so must the ~1 s tick that sigtimedwait's timeout provides (crates/server/src/main.rs:280-300): it paces the participant-count poll and the max_drain_time cutoff. A plain blocking sigwait would hang the drain.
- TCP listener spreading: PARTIAL (load concentration, not misrouting) — crates/service/src/net.rs:113-158 binds one SO_REUSEPORT listener per shard and crates/service/src/lib.rs:449 relies on the kernel to spread accepts. macOS accepts the binds but does not load-balance, so accepts concentrate on one shard. The cross-shard inbox (crates/service/src/lib.rs:385-420: ShardMsg::Signal → rtc::serve_handoff, SignalRelay, Link, Agent) already hands connections to the owning shard, so signaling stays correct; only accept load is uneven. Classified load-balance-only; no single-accept redesign needed for dev/test.
- Embedded TURN spreading: PARTIAL (load concentration; consistency to confirm) — crates/service/src/turn.rs:3-6: every shard binds the TURN port with SO_REUSEPORT; credentials and nonces are stateless and relay ports come from a per-shard slice. On macOS, datagrams concentrate on one socket; this is correct as long as each client 5-tuple is delivered consistently to the same socket, which is UNKNOWN until observed (e2e/run-turn.sh at B4).
- Process metrics: PARTIAL — crates/service/src/metrics.rs:121-134 reads /proc/self/statm, /proc/self/stat, /proc/self/fd (zeros on macOS); getrlimit/sysconf parts are portable.
- Cluster node load: PARTIAL — crates/service/src/cluster.rs:412-452 reads /proc/stat, /sys/devices/system/cpu/online, /proc/loadavg, /proc/meminfo (zeros on macOS → a macOS node always looks idle to node selection).
- TURN interface discovery: DONE — getifaddrs/freeifaddrs (crates/service/src/turn.rs:493) are portable.
- File-descriptor limit raise: DONE — getrlimit/setrlimit RLIMIT_NOFILE portable (macOS caps at OPEN_MAX/kern.maxfilesperproc; behavior to observe).
- sockudo-ws on aarch64-apple-darwin: DONE — sockudo-ws 3.1.1 (fetched with cargo fetch --locked) defines avx2 = ["simd"]; its AVX2/AVX-512/SSE2 code in src/simd.rs is behind cfg(target_arch = "x86_64") with a separate aarch64 path (simd.rs:75), and compio-runtime enables compio/polling. No Cargo.toml change needed.
- x86-64-v3 rustflags: DONE — .cargo/config.toml scopes target-cpu to x86_64 Linux targets only.
- e2e/run.sh: DONE (portable shell: curl, seq, go test). It skips TURN tests (e2e/turn_test.go:18 needs TURN_E2E, set only by run-turn.sh) and the shutdown test (e2e/shutdown_test.go:18-20 needs SERVER_PID, set only by run-shutdown.sh).
- e2e/run-turn.sh and run-forcetls.sh: PARTIAL — use `openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256`. macOS /usr/bin/openssl is LibreSSL 3.3.6 (observed on this host); Homebrew OpenSSL 3.6.4 is also present here. Whether LibreSSL accepts this syntax is UNKNOWN; the macOS CI job should put Homebrew openssl@3 first on PATH.
- e2e/run-shutdown.sh: DONE (portable: bash, curl, seq, kill; e2e/shutdown_test.go uses os.FindProcess and SIGTERM/Signal(0), portable to darwin). Required oracle for the sigtimedwait replacement.
- run-splitbrain.sh (setsid, socat) and bench/run.sh (taskset): Linux-only by design (excluded).
- CI: MISSING — .github/workflows/ci.yml has only ubuntu-24.04 / ubuntu-24.04-arm jobs.
- Release/install: MISSING — release.yml matrix is four Linux targets; no aarch64-apple-darwin artifact. website/public/install.sh:58 hard-refuses non-Linux ("crabkit runs on Linux only"), lines 72-80 read /proc/cpuinfo for x86-64-v3 flags, and lines 82-89 run an io_uring kernel-version check; all must become Linux-only branches with a macOS path. The download target is hardcoded as `105:TARGET="$ARCH-unknown-linux-$LIBC"` with a musl|gnu CRABKIT_LIBC check (lines 66-69): on Darwin, TARGET must become aarch64-apple-darwin, the libc check must be skipped, and x86_64 Darwin must be refused (Intel Macs excluded).
- Docs: MISSING — README declares "platform: linux (io_uring)" only.

CROSS-TOOL PROGRESS
- NONE — no cross-tool activity recorded (progress.json changes: []).

SPEC GAP SUMMARY
- openspec/specs/ is empty: no canonical spec describes platform support yet. A spec capability "platform-support" (macOS dev/test, Linux production) should be created by the Spec stage.
- Socket-spreading contract (SO_REUSEPORT semantics) is implicit in code comments, not specified. The spec should document that macOS SO_REUSEPORT concentrates accept and TURN load on one shard without spreading it, that cross-shard handoff keeps signaling correct, and that this is accepted for dev/test.

BUILD HEALTH
- build check (Linux): PASS for the last code commit — upstream sockudo/crabkit workflow `ci` concluded success on 673937d (2026-12-05T12:38Z, via gh run list). Commits since (659951f..5378860) change only agent/KBD/OpenSpec files, no Rust, e2e or CI. The fork GQAdonis/crabkit has no workflow runs at all (gh run list returns []): Actions appear not to run on the fork, which Goal 7 must address.
- build check (macOS): UNKNOWN — no recorded macOS build. Under VLBV, Assess does not run a build, compiler check, lint or test, even on unmodified code (assess protocol, Build Health). Two compile blockers are certain from source (TCP_KEEPIDLE, sigtimedwait); others are possible. The first macOS build is a B4 packet entry, so the plan must leave room for compile errors found there. goals.md was corrected to remove a promise of a baseline build during assessment.
- known violations: NONE on Linux.
- test coverage: PARTIAL — strong Linux unit/fuzz/e2e/cluster coverage; zero macOS coverage.

CONSTRAINT CHECK
- AGENTS.md violations: NONE (no "Never Do" section; managed rules only).
- constraints.md violations: NONE currently. Phase risks against constraints: livekit-compatibility (macOS must not change config/flags/ports), unsafe-justified (new macOS libc/mach calls need SAFETY comments), share-nothing-media-path (macOS accept handoff must stay off the media path), lockfile-respected (avoid new deps where socket2/libc suffice).

GOAL PROGRESS
- 1 macOS clippy + tests: NOT MET — compile blockers present; UNKNOWN beyond them.
- 2 macOS e2e/run.sh: NOT MET — depends on 1.
- 3 macOS browser demo: NOT MET — depends on 1; demo serving setup (PHP, token URL) undefined.
- 4 Multi-shard connections served on macOS: PARTIAL — signaling handoff exists; TURN consistency to observe at B4; load concentration accepted.
- 5 Real macOS stats: NOT MET — /proc and /sys readers.
- 6 Linux unchanged: MET today (upstream ci success on 673937d); must remain MET (regression risk is the main hazard of this phase).
- 7 CI + release on macOS: NOT MET.
- 8 Docs: NOT MET.

## Adopted-outcome contract inputs

- User operation: a developer on current macOS (Apple Silicon) builds crabkit from source (or installs the release binary), runs `crabkit --dev`, and connects LiveKit clients to it.
- Observed baseline: macOS build UNKNOWN beyond two certain compile errors; no macOS CI; README Linux-only. Linux: green CI.
- Desired observable result: rules 1–8 in goals.md hold; specifically clippy/tests and e2e/run.sh pass on macOS-latest CI and locally, a two-browser demo session works, Linux CI stays green.
- Supported environments: macOS current release on Apple Silicon (GitHub `macos-latest`, arm64; exact macOS version recorded from the runner at B4); Linux x86_64 and aarch64 as today.
- Required safety/security checks: no change to auth/token/webhook/TURN credential handling; every new unsafe block carries SAFETY; security-reviewer pass on the signal-handling and socket changes.
- Exclusions/deferred: macOS performance parity and benchmarks; Intel Macs; split-brain/cluster scripts on macOS; Docker-on-macOS; launchd packaging; notarization/codesigning.
- Risk acceptance: macOS fan-out performance is lower than Linux (kqueue readiness + per-datagram send); accepted for dev/test. Cluster mixing macOS and Linux nodes is not a supported production topology.
- Decision owner: the operator (repository owner); merges are operator-owned.

## Value scenario frontier (proposals, pending adoption)

| # | Actor / outcome | Source | Why now | Likelihood | Oracle |
|---|---|---|---|---|---|
| S1 | Mac developer builds and tests the workspace | operator request | blocks all Mac work | high | macos-latest: clippy -D warnings + cargo test --locked |
| S2 | Mac developer runs LiveKit compatibility suite | README compatibility claim | proves drop-in claim on Mac | high | e2e/run.sh crabkit on macOS |
| S3 | Two browser participants talk through a Mac-hosted crabkit | demo/ | real end-user value | high | agent-run browser session: both publish, both receive tracks |
| S4 | Multi-shard Mac server serves every signaling and TURN client | code (net.rs/turn.rs) | silent misrouting risk | medium | e2e with threads>1 plus TURN e2e (run-turn.sh) on macOS |
| S5 | Mac node reports real load/memory | code (metrics.rs/cluster.rs) | node selection correctness | medium | /metrics and node stats non-zero and plausible vs Activity Monitor |
| S6 | Linux behavior unchanged (rare-critical regression) | constraints | protects production | must-hold | full existing Linux CI green |
| S8 | Mac server drains on first SIGTERM and exits on second | code (main.rs:280-300) | sigtimedwait replacement is a certain change | high | e2e/run-shutdown.sh crabkit on macOS |
| S7 | Mac user installs release binary | release.yml | distribution | medium | install.sh on macOS fetches aarch64-apple-darwin and `crabkit --version` runs |

Calibration: default e2e already runs multi-shard on macOS (crates/config/src/lib.rs:622-623 and 693: threads 0 = all available cores; apply_dev_mode does not override threads), so S4 signaling coverage comes from run.sh; TURN coverage comes only from run-turn.sh. Concentration of load on one shard is accepted and is not checked. Unresolved: macOS runner version to record at B4.

## Risks and concerns

- Regression risk on Linux from cfg changes in shared hot paths (accept loops, TURN). Mitigation: macOS-specific code behind cfg, Linux path byte-identical where possible.
- TURN 5-tuple consistency on macOS is unobserved: if macOS SO_REUSEPORT does not deliver a client's datagrams to the same socket every time, TURN allocations break. Observed at B4 via run-turn.sh (multi-shard by default).
- TURN relay capacity on macOS: concentrating TURN on one shard limits relays to that shard's slice of the relay range (crates/service/src/turn.rs:3-6, range / shard count). Accepted dev/test limitation.
- macOS ephemeral-port and socket-buffer defaults (net.inet.udp.maxdgram, kern.ipc.maxsockbuf) are smaller than Linux; media under load may drop more. Accepted (dev/test).
- e2e on macOS CI runners: UDP to localhost and Go toolchain are available; any Linux-specific assumption in Go test helpers is UNKNOWN until run.

ASSESSMENT COMPLETE

## Adversarial review

Round 1 (harness-native fresh-context artifact-critic subagent; the cross-model REST judge refused with JUDGE_MODEL_COLLISION, exit 4, so this is a same-family review, not an independent cross-model one): 1 CRITICAL, 6 WARNING, 1 SUGGESTION. Findings: review/assess/findings.json.
- CRITICAL (baseline macOS build skipped): resolved by correcting goals.md. The assess protocol forbids builds in Assess, including on unmodified code; the macOS build is a B4 packet entry.
- WARNINGs resolved in this revision: sockudo-ws avx2 (DONE), Goal 4 reclassified load-balance-only, shutdown oracle added (S8, goal 8a), run-turn.sh/openssl portability recorded, multi-shard calibration answered, Linux PASS anchored to upstream CI run on 673937d; SUGGESTION applied (install.sh lines).

Round 2 (same harness-native method): 0 CRITICAL, 4 WARNING, 2 SUGGESTION; all applied in this revision (stale sockudo-ws and redesign risks removed, install.sh TARGET line added, demo serving gap added, run-shutdown.sh marked portable with the 1 s tick requirement, TURN relay-capacity limit and ICE-TCP per-shard ports recorded). Round 2 confirmed the round-1 CRITICAL resolved. Review cap (2 rounds) reached; no unresolved CRITICAL findings.
