# Design: Report real process and node stats on macOS

Plan: `.kbd-orchestrator/phases/macos-platform-support/plan.md` (change "macos-host-metrics"). Verification is VLBV: nothing runs until the phase boundary packet.

## Decisions

- process_stats on macOS: proc_pidinfo(getpid(), PROC_PIDTASKINFO) gives resident size and user+system time (nanoseconds); proc_pidinfo(PROC_PIDLISTFDS) with a null buffer gives the fd-array byte size, divided by the size of proc_fdinfo for the count. Fall back to getrusage for CPU if needed.
- SysStats on macOS: host_statistics(HOST_CPU_LOAD_INFO) tick deltas for CPU load; available_parallelism for the CPU count; libc::getloadavg; sysctl hw.memsize for total memory and host_statistics64(HOST_VM_INFO64) free + inactive pages times the page size for available memory.
- Prefer libc. If a symbol is missing from the pinned libc, record it and use mach2, checking its version on crates.io and adding it to versions.toml if present.
- Every unsafe FFI call gets a SAFETY comment. Linux code is unchanged behind cfg(target_os = "linux").

## Risks

See plan.md "Trade-offs, cuts and risks".
