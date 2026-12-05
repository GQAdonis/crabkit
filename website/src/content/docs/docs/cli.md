---
title: CLI
description: The crabkit command line, compatible with livekit-server's.
---

Run without a subcommand, `crabkit` starts the server.

```text
crabkit [OPTIONS] [COMMAND]
```

## Options

| Flag | Environment | What it does |
|---|---|---|
| `--config <file>` | `LIVEKIT_CONFIG_FILE` | Path to the config file (YAML, or TOML if it ends in `.toml`). |
| `--config-body <yaml>` | `LIVEKIT_CONFIG` | Config as a string, typically from an environment variable in a container. |
| `--key-file <file>` | | File with API keys and secrets. |
| `--keys <keys>` | `LIVEKIT_KEYS` | API keys, as `key: secret` lines. |
| `--region <region>` | `LIVEKIT_REGION` | This node's region, for region-aware placement. |
| `--node-ip <ip>` | `NODE_IP` | IP advertised to clients. Detected automatically by default. |
| `--udp-port <port>` | `UDP_PORT` | Base UDP port for media: one per core from here. |
| `--redis-host <host:port>` | `REDIS_HOST` | Redis address. |
| `--redis-password <password>` | `REDIS_PASSWORD` | Redis password. |
| `--turn-cert <file>`, `--turn-key <file>` | | TLS certificate and key for the embedded TURN server. |
| `--bind <addr>` | | Address to listen on. Repeat for several. |
| `--port <port>` | | HTTP port for signaling and the API (default 7880). |
| `--threads <n>` | | Shards (cores) to use; 0 means one per core. Same as `crabkit.threads`. |
| `--dev` | | Development mode: keys `devkey` / `secret`, debug logging. Never in production. |

Every scalar config key is also a flag and an environment variable, such as
`--rtc.tcp_port 7881` or `LIVEKIT_ROOM_EMPTY_TIMEOUT=60`. `crabkit help-verbose`
lists them all.

## Subcommands

### `generate-keys`

Prints a new API key and secret pair.

```sh
crabkit generate-keys
```

### `ports`

Prints the TCP and UDP ports (and per-core ranges) the server will use for the
given config.

```sh
crabkit --config livekit.yaml ports
```

### `list-nodes`

Lists the cluster's nodes from Redis, with CPU, memory, load and traffic. Works on
mixed crabkit and livekit-server clusters.

```sh
crabkit --config livekit.yaml list-nodes
```

### `create-join-token`

Mints a join token with the configured keys.

```sh
crabkit --dev create-join-token --room demo --identity alice
```

### `help-verbose`

Prints the full help, including every generated configuration flag.

## Signals

| Signal | Effect |
|---|---|
| First SIGINT or SIGTERM | Drain: stop taking rooms, wait for calls to end (up to `crabkit.max_drain_time`) |
| Second SIGINT or SIGTERM | Close every room with `SERVER_SHUTDOWN` and exit |
