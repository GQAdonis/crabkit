---
title: Benchmarks
description: Fan-out latency, CPU and memory against livekit-server, with the method and how to reproduce.
---

These benchmarks compare crabkit 0.1.0 with livekit-server on the same machine,
the same cores and the same client load. The scripts are in the repository's
`bench/` folder, so you can run them on your own hardware.

## Results

One publisher sends VP8-framed RTP at 240 packets/s × 1200 bytes to N subscribers
in a single room.

| Subscribers | Latency p50 / p99, crabkit | Latency p50 / p99, livekit-server | CPU seconds, crabkit / livekit-server | Peak RSS, crabkit / livekit-server |
|---:|---|---|---|---|
| 20 | **0.58 / 1.26 ms** | 0.66 / 1.29 ms | **0.88** / 1.15 | – |
| 100 | **0.98 / 1.94 ms** | 2.59 / 5.22 ms | **3.55** / 4.32 | – |
| 250 | **2.30 / 4.6 ms** | 6.49 / 13.5 ms | **9.0** / 10.4 | **308** / 655 MB |

What this shows:

- **Latency.** At 20 subscribers the two are close. At 100, crabkit's median is
  2.6× lower; at 250, 2.8× lower, with a p99 of 4.6 ms against 13.5 ms. The gap
  grows with room size because crabkit spreads a large room's subscribers across
  cores and sends to them in parallel.
- **CPU.** 13% to 23% fewer CPU seconds for the same work.
- **Memory.** At 250 subscribers, 308 MB peak RSS against 655 MB.

### Join time

Sequential join latency (`bench/cmd/jointime`) is **12.6 ms** for crabkit and
**11.6 ms** for livekit-server: on par, with livekit-server slightly ahead.

## Method

- **Latency** is the one-way time from the publisher's write to the subscriber's
  read, measured on the same clock (both clients run on the same host).
- **Hardware:** one AMD Ryzen 9 7950X (16 cores, 32 threads).
- **Isolation:** the server is pinned to 4 hardware threads and the clients (Go
  SDK, pion) to the other 28, so client load doesn't compete with the server.
- **CPU seconds** and **peak RSS** are the server process's, as reported by
  `bench/run.sh`.
- crabkit used its default allocator, mimalloc.

### Allocators

At 250 subscribers, mimalloc v3 and jemalloc were within noise of each other, and
snmalloc used about 9% more CPU. mimalloc is the default; switch with
`--no-default-features --features jemalloc` (or `snmalloc`).

## Reproduce

```sh
cargo build --release -p crabkit-server
cp target/release/crabkit target/release/crabkit-mimalloc
cd bench && go build -o bin/latency ./cmd/latency
./run.sh crabkit-mimalloc latency --subscribers 250
./run.sh livekit latency --subscribers 250   # needs livekit-server on PATH
```

`bench/run.sh` pins the server to `SERVER_CPUS` (default `0-3`) and the clients
to `CLIENT_CPUS` (default `4-31`). It prints the server's CPU seconds, average
CPU and peak RSS. Adjust both ranges to your machine's core count.

## Caveats

- One machine, loopback networking: this measures the server's own cost, not
  network effects.
- One publisher per room. Rooms with many publishers, simulcast switching under
  loss, and audio-only rooms behave differently; measure your own traffic mix
  before sizing a fleet (see [Running in production](/docs/production/#scaling-model)).
