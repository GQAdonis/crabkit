# Design: Compile and shut down cleanly on macOS

Plan: `.kbd-orchestrator/phases/macos-platform-support/plan.md` (change "macos-portable-runtime"). Verification is VLBV: nothing runs until the phase boundary packet.

## Decisions

- Keepalive: use socket2::SockRef::from(&stream).set_tcp_keepalive(&TcpKeepalive::new().with_time(..).with_interval(..)[.with_retries(..)]), with each builder call gated to the targets socket2 supports. This removes the libc constants on every platform; the Linux socket options stay the same.
- Shutdown: keep the Linux sigtimedwait loop unchanged behind cfg(target_os = "linux"). On macOS, block SIGINT and SIGTERM with pthread_sigmask as today, spawn one thread that calls sigwait in a loop and sends each signal over std::sync::mpsc, and have the main loop call recv_timeout(1 s). A timeout plays the role of sigtimedwait's EAGAIN, so the participant poll and the max_drain_time cutoff keep their 1 s cadence.
- Shard count: log "shards: N" at info level where the runtime spawns the shards.
- Comments: state the platform difference where SO_REUSEPORT is used (lib.rs accept loops, net.rs listener(), turn.rs header).

## Risks

See plan.md "Trade-offs, cuts and risks".
