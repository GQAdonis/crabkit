## ADDED Requirements

### Requirement: Real stats on macOS

On macOS, process_resident_memory_bytes, process_cpu_seconds_total and process_open_fds on /metrics, and the cluster node stats (CPU load, load averages, memory), SHALL report real values from the OS instead of 0.

#### Scenario: Real stats on macOS

- **WHEN** crabkit runs on macOS with prometheus_port set (and cluster mode with Redis for node stats)
- **THEN** each value is non-zero and within tolerance of ps, lsof and sysctl for the same process at the same moment
- Acceptance scenario: SCN-MAC-STATS-1 (adopted-contract.json)
- Evidence: crates/service/src/metrics.rs and cluster.rs read /proc and /sys only.
- Exceptions: none.
- Unknowns: whether libc exposes every needed libproc or mach symbol.
