---
title: Observability
description: Prometheus metrics, health endpoints, logs and what to alert on.
---

## Metrics

Set `prometheus_port` (for example 6789) and scrape `/metrics` on it. crabkit
exports LiveKit's metric names where they exist (`livekit_participant_total`,
`livekit_room_total`, and so on), plus its own `crabkit_*` metrics for
connections, webhooks, Redis and the cluster, and the standard `process_*`
metrics.

## Alerts worth having

| Metric | Alert when |
|---|---|
| `crabkit_cluster_heartbeat_age_seconds` | above `node_dead_after / 2` |
| `crabkit_redis_connection_errors_total` | rate above 0 for minutes |
| `crabkit_tcp_connections` / `crabkit_tcp_connections_limit` | above 80% |
| `crabkit_tcp_connections_refused_total` | rising (limits too low, or an attack) |
| `crabkit_webhook_dropped_total`, `crabkit_webhook_failed_total` | rising |
| `crabkit_udp_dropped_total{kind="send"}` | rising (NIC or socket buffers full) |
| `crabkit_cluster_rooms_evicted_total` | any increase (a split brain was resolved) |
| `process_open_fds` / `process_max_fds` | above 80% |
| `livekit_participant_total`, `livekit_room_total` | capacity planning |

## Health endpoints

| Endpoint | Meaning |
|---|---|
| `GET /` and `/healthz` | Liveness: the process serves HTTP. |
| `GET /readyz` | Readiness: 503 while draining, before the first cluster heartbeat, or while heartbeats to Redis fail. |

Point load-balancer health checks at `/readyz`, so a draining node stops getting
new sessions while its calls finish.

## Logs

Logs go to stderr. Set `logging.json: true` for one JSON object per line, and
`logging.level` (`debug`, `info`, `warn`, `error`) as in livekit-server.
Third-party crates log at `warn` at most; set `CRABKIT_LOG_DEPS=1` to let them
log at the configured level too.

## Node stats

`crabkit list-nodes` prints each node's CPU, memory, load and bytes and packets
per second, in the same table as `livekit-server list-nodes`. The packet counts
come from crabkit's media sockets rather than the network interface's queueing
discipline (see [Known differences](/docs/differences/)).
