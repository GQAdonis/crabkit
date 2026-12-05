## 1. Report real process and node stats on macOS

- [x] 1.1 Add a macOS path for process_stats in crates/service/src/metrics.rs: resident memory, CPU seconds and open file descriptors from libproc/getrusage; the Linux /proc path is unchanged
- [x] 1.2 Add a macOS path for SysStats in crates/service/src/cluster.rs: CPU load, CPU count, load averages and memory from host statistics, sysctl and getloadavg; the Linux /proc and /sys path is unchanged

Task model assignments: see `.kbd-orchestrator/phases/macos-platform-support/plan.md`, section "TASK MODEL ASSIGNMENTS", rows with Change ID `macos-host-metrics`. Verification happens only at the phase boundary (VLBV B4).
