---
title: Feature support
description: What crabkit implements of LiveKit's server feature set.
---

## Rooms and media

- **Signaling:** `/rtc` (dual peer connection) and `/rtc/v1` / `join_request`
  (single peer connection, `media_sections_requirement`). Join, resume, leave,
  trickle, ping/pong, metadata and attribute updates, `SimulateScenario`,
  protobuf and JSON WebSocket modes, refresh tokens.
- **Media:** publish (including backup codecs) and subscribe. Simulcast layers
  switch on keyframes, with sequence and timestamp munging. Dynacast
  (`SubscribedQualityUpdate` / `SubscribedAudioCodecUpdate`), TWCC-driven layer
  allocation, padding-on-mute blank frames, PLI forwarding, and active-speaker
  detection using LiveKit's algorithm.
- **Stream state:** with `rtc.congestion_control.allow_pause`, video that a
  subscriber's bandwidth estimate can't carry is paused, then resumed with
  headroom and a keyframe, reported through `StreamStateUpdate`.
- **Subscription permissions:** publishers can restrict who subscribes
  (`SubscriptionPermission`). Denied subscribers get
  `SubscriptionPermissionUpdate` and are subscribed automatically once granted.
- **Connection quality:** LiveKit's E-model scorer (codec loss weights, RTT,
  fast-down/slow-up smoothing), fed by RTCP stats from both peer connections,
  including subscriber sessions hosted on other cores.
- **E2EE** passes through unchanged, as in livekit-server.

## Data

- **Data channels:** reliable and lossy, with sender stamping, destination
  routing, nonce dedupe and buffering until the channels open.
- **Data tracks:** publish and unpublish with LiveKit's validation (handles,
  names, encodings, schemas), explicit or automatic subscription, per-subscriber
  handles (`DataTrackSubscriberHandles`), forwarding that rewrites only the 2-byte
  handle, and subscription permissions.
- **Data blobs** (`StoreDataBlob` / `GetDataBlob`) behind
  `enable_participant_data_blob`, as in LiveKit.
- **RPC** between participants, and server-initiated `PerformRpc`.

## Server APIs

- **RoomService (Twirp):** `CreateRoom`, `ListRooms`, `DeleteRoom`;
  `ListParticipants`, `GetParticipant`, `RemoveParticipant`,
  `UpdateParticipant`; `MutePublishedTrack`, `UpdateSubscriptions`, `SendData`,
  `UpdateRoomMetadata`, and `PerformRpc` with LiveKit's ack and response timeouts
  and RPC error codes. Protobuf and JSON, with JSON in Twirp's snake_case dialect.
- **[MoveParticipant and ForwardParticipant](/docs/move-forward/).**
- **AgentDispatchService, Egress, Ingress, SIP:** see
  [Agents, egress, ingress, SIP](/docs/ecosystem/).
- **Webhooks:** signed protojson payloads for room, participant, track, egress
  and ingress events.
- **Auth:** JWT HS256 and EdDSA tokens with LiveKit grant semantics.
- **Metrics and health:** Prometheus on `prometheus_port`, `/healthz` and
  `/readyz` (see [Observability](/docs/observability/)).

## Networking

- ICE over UDP and ICE-TCP, `rtc.force_tcp`, TURN/TLS fallback via
  `SwitchCandidateProtocol`.
- Embedded TURN over UDP and TLS (see [Networking and TURN](/docs/networking/)).
- [WHIP](/docs/whip/) on `/whip/v1`.

## Clustering

- Redis standalone, Cluster and Sentinel; RESP3 with RESP2 fallback.
- psrpc wire-compatible with `livekit/psrpc` v0.8.x.
- Direct forwarding between crabkit nodes; mixed clusters with livekit-server.
- LiveKit's or crabkit's native Redis keyspace (see [Clustering](/docs/clustering/)).

## Operations

- Graceful drain on the first SIGINT/SIGTERM; `SERVER_SHUTDOWN` on the second.
- Refuses to start when its ports are taken.
- `generate-keys`, `ports`, `list-nodes`, `help-verbose`, `create-join-token`.
