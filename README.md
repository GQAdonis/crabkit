<img src="assets/icon.svg" width="64" height="64" alt="">

# crabkit

A LiveKit-compatible SFU written in Rust: thread-per-core on io_uring
([compio](https://github.com/compio-rs/compio)), sans-IO WebRTC
([str0m](https://github.com/algesten/str0m)), wire-compatible with the official
LiveKit client and server SDKs.

It runs with the same config file, flags, environment variables, ports,
tokens, signaling protocol, Twirp API and webhooks as `livekit-server`, so it
is meant as a drop-in replacement.

> **Early-stage.** crabkit is at 0.1: APIs, config and behaviour may still change.

crabkit is part of the [Sockudo](https://github.com/sockudo) family of
protocol-compatible realtime servers in Rust, alongside
[Sockudo](https://github.com/sockudo/sockudo) (Pusher-compatible) and
[sockudo-ws](https://github.com/sockudo/sockudo-ws), the WebSocket library
crabkit is built on. It is not affiliated with or endorsed by LiveKit.

## Status

Verified against LiveKit's own test suites, unmodified:

| Suite | Result |
|---|---|
| `server-sdk-go` integration tests (`integration_test.go`, `datatrack_integration_test.go`) | 30/30 pass (dual- and single-PC, simulcast, backup codecs, resume/ICE restart, dynacast, E2EE, DTMF, data streams, data tracks incl. reconnect faults, agent dispatch API, **ForceTLS** via `e2e/run-forcetls.sh`); also with every subscriber on a remote core |
| `e2e/` RoomService, webhooks, PerformRpc, peer RPC, subscription permissions, connection quality (official SDK client, LiveKit's webhook verifier) | pass; identical results on upstream livekit-server |
| `e2e/python` — LiveKit Python SDK (**libwebrtc**, the browser stack): real simulcast video + audio + data, over UDP and ICE-TCP only | pass |
| `e2e/run-cluster.sh`: two nodes sharing Redis; signaling forwarded to the room's owner; media, data, API and PerformRpc through either node | pass (Redis standalone, Cluster and Sentinel) |
| `e2e/run-cluster.sh direct\|psrpc\|fallback`: `TestClusterTwoNodes` and `TestMixedCluster` between two crabkit nodes, forwarding directly, always over psrpc, or falling back to psrpc because one node advertises a closed port | pass |
| `e2e/run-shutdown.sh`: first SIGTERM drains, second closes rooms with `SERVER_SHUTDOWN` | pass; same behaviour as upstream livekit-server |
| `e2e/python/run-agents.sh`: **LiveKit Agents** 1.9 workers: automatic dispatch, explicit `AgentDispatchService` dispatch, listing, deletion, token `roomConfig.agents` | pass; identical results on upstream livekit-server |
| `e2e/python/run-agents-cluster.sh`: the same with the workers on node B and the room on node A (dispatch and termination over psrpc) | pass; identical results on two upstream livekit-server nodes |
| `e2e/run-turn.sh`: relay-only clients through the embedded TURN (UDP), TURN over TLS (allocation, relay policy, auth) | pass |
| `crabkit-redis` live tests: cluster routing plus a live slot migration (`MOVED`), and a Sentinel failover | pass |
| `crabkit-psrpc` live tests over Redis: claimed queue RPCs across two servers (one handles each request), affinity bidding, multi RPCs, error codes, recovery after the pub/sub connections are killed | pass |
| psrpc interop with LiveKit's own code: egress (psrpc v0.8.0), ingress and SIP (v0.8.2) workers in both directions; upstream livekit-server (v0.8.3) dispatching agent jobs to crabkit's `AgentInternal` handler | pass |
| Shared state: SIP trunks/rules and ingress written through crabkit read back through upstream livekit-server on the same Redis, and the reverse | pass |
| `e2e/run-egress.sh`: LiveKit's **egress** worker (`livekit/egress` image) over psrpc: track egress to Ogg, room composite (Chrome) and participant egress to MP4, checked with ffprobe; auto track egress from `RoomEgress`; webhooks; `active_recording`; UpdateLayout; StopEgress | pass; identical results on upstream livekit-server |
| `e2e/run-sip.sh`: LiveKit's **SIP** service (`livekit/sip` image), calls looped back through the worker: outbound trunk → inbound trunk + dispatch rule → second room; SIP participant kind and `sip.*` attributes on both legs, audio and DTMF across rooms, hangup, TransferSIPParticipant (REFER), a rejected call's SIP status in the Twirp error (`SIPStatusFrom`); trunk/rule validation and conflicts | pass; identical results on upstream livekit-server |
| `e2e/run-ingress.sh`: LiveKit's **ingress** worker (`livekit/ingress` image): RTMP (ffmpeg), WHIP without transcoding (pion, via crabkit's `/whip/v1`), URL pull; media received by a subscriber; Update/Delete while live; webhooks | pass; identical results on upstream livekit-server |
| `e2e/run-egress.sh` `TestAutoParticipantEgress`, `TestRoomCompositeFromConfig`: participant egress on first publish; a room composite from CreateRoom and from a token's `roomConfig` | pass; identical results on upstream livekit-server |
| `TestWHIP` (`e2e/run.sh`): `/whip/v1` publish plus subscription to well-known tracks (`X-LiveKit-ClientInfo`), trickle (session, mid and credential checks), ICE restart, DELETE | pass; same answers as upstream livekit-server up to the restart response (after an ICE restart livekit-server's media does not resume; crabkit's does) |
| `e2e/run-mixed.sh` `TestMixedCluster`: **a crabkit node and a livekit-server node in one cluster**. For a room on either node: CreateRoom through the other node's API (`node_id`), a participant whose WebSocket lands on the other node (LiveKit's psrpc signal relay), media and data, and the whole RoomService and AgentDispatch API through both nodes (List/Get/Update/Remove participant, Mute, SendData, UpdateRoomMetadata, PerformRpc, DeleteRoom). Plus WHIP through the other node (`WHIP.Create`, `WHIPParticipant`), including ICE restart and media after it on a crabkit-owned room | pass |
| `crabkit list-nodes` / `livekit-server list-nodes` on a mixed cluster and under load | identical tables (CPU, memory, load, bytes/packets per second) |
| `TestMoveParticipant`, `TestForwardParticipant` (`e2e/run.sh`, also with `LIVEKIT_CRABKIT_THREADS=1`): move in place and by reconnect (RoomMoved, destination token, media both ways afterwards, room membership); forward within and across cores (mirror with `FORWARDED`, media, active speaker, data both ways, RPC both ways and from the API, metadata following the source, removing and re-forwarding, the source leaving); permission and validation errors | pass; identical errors to upstream livekit-server, which answers `not implemented` to the calls themselves |
| `TestMixedCluster/move-from-*`: MoveParticipant to a room on another node (crabkit→livekit-server, crabkit→crabkit in all three forwarding modes) | pass |
| `TestMixedCluster/forward-from-*` (`e2e/run-cluster.sh direct\|psrpc\|fallback`): ForwardParticipant into a room on the other crabkit node over a forward link, both ways. Covers audio and three-layer simulcast VP8 (keyframes, switching the viewer to the low layer, the destination's layer needs reaching the source), active speaker, data and RPC in both directions, API PerformRpc to the mirror, metadata, removing and re-forwarding, the source leaving; an unreachable node gives a clear error | pass |
| Workspace unit tests | pass |


**Implemented**
- **Signaling.** `/rtc` (dual peer connection) and `/rtc/v1` / `join_request`
  (single peer connection, `media_sections_requirement`). Also join, resume,
  leave, trickle, ping/pong, metadata/attributes updates, `SimulateScenario`,
  protobuf and JSON WebSocket modes, and refresh tokens.
- **Media.** Publish (including backup codecs), subscribe, simulcast layer
  switching on keyframes, seq/timestamp munging, and dynacast
  (`SubscribedQualityUpdate` / `SubscribedAudioCodecUpdate`). Also
  TWCC-driven layer allocation, padding-on-mute blank frames, PLI forwarding,
  and active-speaker detection (LiveKit's algorithm).
- **Data.** Reliable and lossy data channels, sender stamping, destination
  routing, nonce dedupe, and buffering until channels open.
- **Data tracks.** Publish/unpublish with LiveKit's validation (handles,
  names, encodings, schemas), explicit or automatic subscription,
  per-subscriber handles (`DataTrackSubscriberHandles`), packet forwarding that
  rewrites only the 2-byte handle, and subscription permissions. Data blobs
  (`StoreDataBlob`/`GetDataBlob`) sit behind `enable_participant_data_blob`, as
  in LiveKit.
- **API.** Twirp `livekit.RoomService`: Create/List/Delete room, List/Get/
  Remove/Update participant, MutePublishedTrack, UpdateSubscriptions,
  SendData, UpdateRoomMetadata and PerformRpc (LiveKit's ack/response
  timeouts and RPC error codes). It speaks protobuf and JSON, with JSON in
  Twirp's snake_case dialect.
- **MoveParticipant / ForwardParticipant** (LiveKit Cloud's room-to-room
  APIs, which need `roomAdmin` for the source room and the `destinationRoom`
  grant).
  - **Move:** the participant leaves its room and joins the destination with
    its tracks, and gets `RoomMovedResponse` with the new room, a token for
    it and its participants. If both rooms are on the same core this happens
    in place, without reconnecting. Otherwise, including a destination on
    another crabkit or livekit-server node, the client gets the same response
    and a reconnect request, and rejoins the destination.
  - **Forward:** a mirror of the participant (same sid, identity and tracks,
    kind detail `FORWARDED`) appears in the destination room. It follows the
    source's changes, data messages and speaking state, and leaves with it;
    removing the mirror ends the forward. Data that destination participants
    address to the mirror reaches the source participant, so RPC works both
    ways between the rooms, and the RoomService's PerformRpc to the mirror
    runs against the source. Room-wide broadcasts in the destination stay
    there. On one node, its media reaches the
    destination's core over the fan-out relay. To a room on another crabkit
    node it travels over a **forward link**, like LiveKit Cloud's relayed
    tracks:
    - The source core opens a TCP connection to the destination node's HTTP
      port: an upgrade to `/crabkit/link`, authorized by a token from the
      cluster's API keys. The connection lands on the destination room's
      core.
    - There the mirror publishes real local tracks fed from the link, so
      simulcast selection, dynacast, active speaker and subscription
      permissions work as for any publisher.
    - The source treats the link as one more subscriber of each forwarded
      track. Packets flow only while the destination has subscribers, and
      keyframe requests and the layers the destination needs come back over
      the link.
    - Forward links need the nodes to reach each other directly. If they
      can't, ForwardParticipant answers `unavailable: destination node
      unreachable`.
- **Subscription permissions.** Publishers can restrict who subscribes
  (`SubscriptionPermission`); denied subscribers get
  `SubscriptionPermissionUpdate` and are subscribed automatically once
  granted.
- **Stream state.** With `rtc.congestion_control.allow_pause`, video that a
  subscriber's bandwidth estimate cannot carry is paused and resumed (with
  headroom and a keyframe), reported via `StreamStateUpdate`.
- **Ports.** Like livekit-server, crabkit refuses to start when its ports are
  taken (`listen tcp …: bind: address already in use`). Its cores share ports
  with `SO_REUSEPORT`, which on its own would let a second process bind the
  same port and quietly take part of the traffic.
- **Graceful shutdown.** The first SIGINT/SIGTERM marks the node
  `SHUTTING_DOWN` in the cluster and waits for participants to leave. A second
  signal closes every room with `SERVER_SHUTDOWN`. The node then removes itself
  from Redis.
- **Connection quality.** LiveKit's E-model scorer (codec loss weights, RTT,
  fast-down/slow-up smoothing) fed by RTCP stats from both peer connections,
  including subscriber sessions hosted on other cores.
- **Webhooks.** Signed protojson payloads for room, participant and track
  events.
- **Auth.** JWT HS256 and EdDSA tokens with LiveKit grant semantics.

- **Transport.** ICE over UDP and ICE-TCP (RFC 6544 passive candidates and
  RFC 4571 framing on `rtc.tcp_port + shard`), with `rtc.force_tcp` support.
- **Metrics.** Prometheus on `prometheus_port`.
- **Agents.** LiveKit Agents workers on `/agent` (protobuf or JSON frames):
  registration, availability, assignment with a minted agent token, job
  status, load-weighted worker choice and termination when the agent leaves.
  Room, publisher and participant jobs are supported. Dispatches come from the
  room/token `agents` config (default: unnamed agents) or from the
  `AgentDispatchService` Twirp API (Create/Delete/List). Workers are held on
  core 0 and rooms on any core post requests to it. With Redis, dispatch is
  cluster-wide over psrpc like livekit-server (`AgentInternal`: CheckEnabled
  with the WorkerRegistered cache invalidation, JobRequest bids weighted by
  spare capacity, JobTerminate), so a room's jobs reach workers on any node.
- **ICE fallback.** `SwitchCandidateProtocol(TLS)` makes the participant's next
  join TURN/TLS-only with `force_relay`, as in LiveKit.
- **Embedded TURN** (`turn.enabled`). UDP and TLS (or plain TCP behind a TLS
  load balancer with `external_tls`). Credentials are issued per participant in
  the join/reconnect ICE servers and derived statelessly from the API secret.
  They expire for new allocations only, as in LiveKit, and are limited to 12
  allocations per user. Each core runs its own TURN server on a shared
  `SO_REUSEPORT` port with its own slice of the relay range, so nothing is
  shared between cores. Relays may only target this node's media sockets. Unlike
  LiveKit, which also relays to any public address, this is not an open relay,
  and it works on private networks with no allowlist.

- **Multi-node cluster over Redis.** It uses LiveKit's key layout: `nodes`
  (with CPU load, load averages and memory, as livekit-server reports),
  `room_node_map`, `rooms` and `room_participants:<room>`. Node stats are
  reported every `node_stats.stats_update_interval`, with livekit's rate
  windows (bytes, packets, CPU and memory over
  `node_stats.stats_rate_measurement_intervals`). Between crabkit
  nodes, requests for a room owned by another node are forwarded straight to
  its HTTP port: WebSocket signaling is spliced at layer 4 and Twirp calls are
  forwarded, with no per-message work and nothing through Redis. While that
  port cannot be reached (connect fails or takes over 1 s; retried after
  10 s), the node falls back to psrpc, the way livekit-server nodes talk. So a
  cluster whose nodes only share Redis still works.
  `crabkit.cluster_forwarding: psrpc` always uses psrpc, and
  `crabkit.advertise_address` sets the address other nodes connect to. Rooms
  on dead nodes are reassigned, and CreateRoom honours `node_id`.
- **Mixed clusters with livekit-server.** crabkit and livekit-server nodes can
  share one Redis. crabkit serves what livekit-server expects of a room's node:
  - `Signal.RelaySignal`: a psrpc stream carrying `StartSession`, then batches
    numbered by `seq` and retried, with pings answered on the signal node;
  - `RoomManager.CreateRoom`;
  - the per-room `Room` and `AgentDispatchInternal` topics and the
    per-participant `Participant` and `WHIPParticipant` topics;
  - `WHIP.Create`.

  It calls the same services for rooms on livekit-server nodes: WebSocket
  sessions are relayed, and the RoomService, AgentDispatch, egress
  UpdateLayout, SIP transfer and WHIP endpoints work through any node.
- **Redis client.** Standalone, **Redis Cluster** (hash slots, `MOVED`/`ASK`)
  and **Sentinel** (primary watch with failover). It speaks **RESP3** via
  `HELLO 3` and falls back to RESP2.

- **psrpc** (`crabkit-psrpc`): LiveKit's RPC framework over Redis pub/sub,
  wire-compatible with github.com/livekit/psrpc v0.8.x: requests, claims and
  affinity bidding, queue RPCs (deduplicated with psrpc's `SET NX` lock),
  multi RPCs, streams (open/ack, per-message acks, expiry, close with error),
  gzip'd payloads, and LiveKit's retry policies. One pub/sub connection runs
  on core 0; other cores hand their calls to it.
- **Egress.** Twirp `livekit.Egress` (all `Start*Egress`, UpdateLayout,
  UpdateStream, ListEgress, StopEgress; `roomRecord` grant) driving LiveKit's
  egress workers, and the `rpc.IOInfo` server they report to. Egress state
  lives in Redis under LiveKit's keys (`egress`, `egress:room:*`,
  `ended_egress`, swept after 24 h); `egress_started/updated/ended` webhooks
  (also to a request's own `webhooks`). Auto egress from `RoomEgress` (room
  composite on creation, participant egress on first publish, track egress per
  track, from CreateRoom or the token's `roomConfig`). As in livekit-server, a
  room composite that cannot start fails CreateRoom within the psrpc timeout
  (the room stays created), while a join whose token asks for one goes ahead
  without it. Recorders set the room's `active_recording` and bypass
  subscription permissions.
- **Ingress.** Twirp `livekit.Ingress` (Create/Update/List/Delete;
  `ingressAdmin`) with LiveKit's validation, `ingress:` config, the ingress
  IOInfo methods and `ingress_started/ended` webhooks. Ingress state uses
  LiveKit's `{ingress}` keys; LiveKit's `WATCH` transactions become Lua
  compare-and-set scripts (same slot, so Redis Cluster works).
- **WHIP** (`/whip/v1`, RFC 9725): LiveKit's native WHIP endpoint, with
  one-shot signalling and tracks taken from the offer's m-lines. A client can
  subscribe to well-known tracks (`X-LiveKit-ClientInfo`
  `subscribedParticipantTrackNames`; the answer waits for them). `PATCH`
  trickles candidates (ICE session, bundle mid and credential checks), and
  `If-Match: *` does an ICE restart, which keeps the server's credentials, like
  pion. `DELETE` ends the session; deleting again gets livekit-server's `404 no
  response from servers`. The ingress service also uses it for WHIP without
  transcoding, with `WHIPRTCConnectionNotify` reports.

- **SIP.** Twirp `livekit.SIP`: inbound/outbound trunks (and legacy
  trunks), dispatch rules (direct, individual, callee; PINs), with LiveKit's
  validation and conflict checks, stored in LiveKit's `sip_*` hashes;
  CreateSIPParticipant and TransferSIPParticipant through the SIP service
  (`sip.admin` / `sip.call` grants). The IOInfo/IOInfoSIP side answers the SIP
  service's trunk authentication and dispatch-rule evaluation (trunk
  matching by number, allowed numbers and source address; rule priority;
  room naming; `sip.*` participant attributes). psrpc errors keep their
  details: Twirp errors carry `error_details` and the SIP status meta, so
  `SIPStatusFrom` works in the SDKs.

**Known differences from livekit-server**
- `MoveParticipant` / `ForwardParticipant` work. Open-source livekit-server
  answers `not implemented` for both; LiveKit Cloud has them.
- `NodeStats` "system" packet counts come from the media sockets rather than
  the network interface's queueing discipline, which livekit-server reads.
- After a WHIP ICE restart, livekit-server's media does not resume; crabkit's
  does.

## Architecture

```
            SO_REUSEPORT :7880                      per-shard UDP port (7882 + n)
                  │                                              │
   ┌──────────────┼──────────────┐                ┌──────────────┼──────────────┐
   │ shard 0 (core 0)            │   crossfire    │ shard 1 (core 1)            │
   │  HTTP/WS (sockudo-ws)       │◄──── mesh ────►│  HTTP/WS                    │
   │  Twirp RoomService          │  (control +    │  ...                        │
   │  Engine:                    │   Arc packets) │  Engine:                    │
   │   rooms hashed to shard 0   │                │   rooms hashed to shard 1   │
   │   publisher PCs (str0m)     │                │   subscriber sessions of    │
   │   subscriber sessions       │                │   large rooms on any shard  │
   └─────────────────────────────┘                └─────────────────────────────┘
```

- **Shards.** One pinned compio/io_uring runtime per core. A room lives on the
  shard chosen by `hash(room) % shards`. A WebSocket that lands elsewhere is
  handed over by fd duplication. Nothing is shared or locked on the media
  path.
- **Multi-core fan-out.** A participant's subscriber connection and its
  downtracks form a `SubSession`. It stays on the room's shard until the room
  has more than `crabkit.fanout_threshold` (default 16) local subscribers;
  after that, new sessions go to the least-loaded shard. Each packet crosses
  cores once per shard, as an `Arc`, and every shard then encrypts and sends
  to its own subscribers in parallel.
- **UDP.** Each shard owns its own UDP port, so ICE candidates steer media
  straight to the owning core. Receive runs on io_uring; transmit is batched
  with `sendmmsg`, so a fan-out burst costs one syscall per 64 packets.
- **Zero-copy fan-out.** The payload is a shared `Arc<[u8]>`. Only the
  per-subscriber SRTP serialization copies it.

### Crates

| crate | purpose |
|---|---|
| `crabkit-proto` | LiveKit protobufs (prost), generated by `cargo xtask proto` and checked in, so builds never run protoc |
| `crabkit-protojson` | protojson in both LiveKit dialects (prost-reflect + sonic-rs) |
| `crabkit-auth` | access tokens and grants (aws-lc-rs, sonic-rs) |
| `crabkit-config` | `livekit.yaml` schema and defaults (serde-saphyr) |
| `crabkit-rt` | thread-per-core runtime and cross-shard mesh (compio, crossfire) |
| `crabkit-http` | HTTP/1.1 server and WebSocket upgrade (httparse, sockudo-ws) |
| `crabkit-sfu` | sans-IO media logic: codecs and keyframes, RTP munger, simulcast selector, audio levels |
| `crabkit-rtc` | shard engine: rooms, participants, str0m sessions, fan-out, dynacast, data |
| `crabkit-webhook` | webhook delivery (cyper) |
| `crabkit-redis` | pipelined Redis client on compio: RESP3/RESP2, Cluster, Sentinel, pub/sub (redis-protocol codec) |
| `crabkit-psrpc` | LiveKit psrpc over Redis pub/sub (requests, claims/affinity, queues, multi, streams) |
| `crabkit-io` | IOInfo service: egress/ingress/SIP state in Redis (LiveKit's keys), webhooks, validation, SIP trunk matching and dispatch rules |
| `crabkit-turn` | embedded TURN server, sans-IO: STUN/TURN codec (RFC 5769 vectors), allocations, stateless credentials |
| `crabkit-service` | routing, `/rtc` sessions, Twirp, WHIP, shard wiring, forward links, livekit-server node services and signal relay |
| `crabkit-server` | the `crabkit` binary (CLI compatible with livekit-server) |

## Benchmarks

All numbers below come from one 16-core Ryzen 9 7950X. The server is pinned
to 4 cores and the clients (Go SDK, pion) to the other 28. Each run is one
publisher sending VP8-framed RTP at 240 pkt/s × 1200 B to N subscribers in a
single room. Latency is the one-way time from publisher write to subscriber
read, measured on the same clock (`bench/`).

| subscribers | crabkit p50 / p99 | livekit p50 / p99 | CPU s (crabkit / livekit) | peak RSS (crabkit / livekit) |
|---|---|---|---|---|
| 20 | **0.58 / 1.26 ms** | 0.66 / 1.29 ms | **0.88** / 1.15 | — |
| 100 | **0.98 / 1.94 ms** | 2.59 / 5.22 ms | **3.55** / 4.32 | — |
| 250 | **2.30 / 4.6 ms** | 6.49 / 13.5 ms | **9.0** / 10.4 | **308** / 655 MB |

Sequential join latency (`bench/cmd/jointime`): 12.6 ms for crabkit against
11.6 ms for livekit.

Allocators measured at 250 subscribers: mimalloc v3 and jemalloc were within
noise of each other, and snmalloc used about 9% more CPU. mimalloc is the
default; switch with `--no-default-features --features jemalloc` (or
`snmalloc`).

Reproduce with:

```sh
cargo build --release -p crabkit-server && cp target/release/crabkit target/release/crabkit-mimalloc
cd bench && go build -o bin/latency ./cmd/latency && ./run.sh crabkit-mimalloc latency --subscribers 250
./run.sh livekit latency --subscribers 250   # needs livekit-server on PATH
```

## Running

```sh
cargo build --release -p crabkit-server
./target/release/crabkit --dev                          # devkey / secret, like livekit-server --dev
./target/release/crabkit --config livekit.yaml          # existing LiveKit configs work as-is
```

The command line is livekit-server's (parsed with clap):
- base flags: `--config`, `--config-body`, `--key-file`, `--keys`, `--region`,
  `--node-ip`, `--udp-port`, `--redis-host`, `--redis-password`, `--turn-cert`,
  `--turn-key`, `--bind`, `--dev`, with their `LIVEKIT_*` environment
  variables;
- every scalar config key as a generated flag and variable (`--rtc.tcp_port
  7881`, `LIVEKIT_ROOM_EMPTY_TIMEOUT=60`; `crabkit help-verbose` lists them);
- the subcommands `generate-keys`, `ports`, `list-nodes`, `help-verbose` and
  `create-join-token`.

crabkit-specific settings:

```yaml
crabkit:
  threads: 0             # shards; 0 = one per core
  pin_threads: true
  fanout_threshold: 16   # local subscribers per room before spreading across cores
  cluster_forwarding: direct   # or psrpc: reach other nodes only through Redis
  advertise_address: ""        # host:port other crabkit nodes forward to (default: bind/node IP + port)
```

Notes:
- Each shard listens on its own UDP port starting at `rtc.udp_port` (default
  7882), so open `7882 .. 7882+cores-1`.
- As in LiveKit, the server runs full ICE unless `rtc.use_ice_lite: true` is
  set.

## Testing

```sh
cargo test --workspace
e2e/run.sh            # RoomService, webhooks, RPC, permissions, connection quality
e2e/run-cluster.sh [direct|psrpc|fallback]   # two crabkit nodes over Redis
e2e/run-shutdown.sh   # graceful drain / SERVER_SHUTDOWN
e2e/run-turn.sh       # embedded TURN (relay-only clients, TURN over TLS)
e2e/python/run.sh     # libwebrtc (LiveKit Python SDK) over UDP and ICE-TCP
e2e/run-egress.sh     # LiveKit's egress worker (podman), Redis on 6379; `livekit` arg = upstream
e2e/run-ingress.sh    # LiveKit's ingress worker (podman): RTMP, WHIP, URL pull
e2e/run-sip.sh        # LiveKit's SIP service (podman), calls looped back through it
e2e/python/run-agents-cluster.sh  # agents on another node (psrpc dispatch), Redis on 6379
e2e/run-mixed.sh      # a crabkit node and a livekit-server node in one cluster
# the official SDK integration suite, against a running `crabkit --dev`:
cd server-sdk-go && LIVEKIT_KEYS="devkey: secret" go test -run 'TestJoin|TestPubSub|TestResume|TestDataTrack' .
```

## License

Apache-2.0. The protobufs in `crates/proto/protos` are from
[livekit/protocol](https://github.com/livekit/protocol) (Apache-2.0).
