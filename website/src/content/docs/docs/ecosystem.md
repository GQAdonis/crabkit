---
title: Agents, egress, ingress, SIP
description: Running LiveKit's Agents framework and its egress, ingress and SIP workers against crabkit.
---

LiveKit's workers talk to the server over WebSockets (Agents) or psrpc over Redis
(egress, ingress, SIP). crabkit implements both sides, so the official worker
images and the Agents framework run against it unchanged.

## Agents

LiveKit Agents workers connect on `/agent` (protobuf or JSON frames).

- Registration, availability, assignment with a minted agent token, job status,
  load-weighted worker choice, and termination when the agent leaves.
- Room, publisher and participant jobs.
- Dispatches come from the room or token `agents` config (default: unnamed
  agents) or from the `AgentDispatchService` API (`CreateDispatch`,
  `DeleteDispatch`, `ListDispatch`).
- With Redis, dispatch is cluster-wide over psrpc (`AgentInternal`), as in
  livekit-server, so a room's jobs reach workers on any node.

Tested with LiveKit Agents 1.9: automatic and explicit dispatch, on one node and
with workers on another node, with the same results as livekit-server.

## Egress

`livekit.Egress` drives LiveKit's egress workers: every `Start*Egress`,
`UpdateLayout`, `UpdateStream`, `ListEgress` and `StopEgress`, with the
`roomRecord` grant.

- Auto egress from `RoomEgress` (room composite, participant, track) can come
  from `CreateRoom` or a token's `roomConfig`.
- State lives in Redis under LiveKit's keys (`egress`, `egress:room:*`,
  `ended_egress`, swept after 24 h).
- The `egress_started`, `egress_updated` and `egress_ended` webhooks also go to a
  request's own `webhooks`.
- As in livekit-server, if a room composite can't start, `CreateRoom` fails within
  the psrpc timeout (the room stays created), while a join whose token asks for
  one goes ahead without it.
- Recorders set the room's `active_recording` and bypass subscription
  permissions.

## Ingress

`livekit.Ingress` (`Create`, `Update`, `List`, `Delete`; `ingressAdmin` grant),
with LiveKit's validation, the `ingress:` config section, the IOInfo methods and
webhooks.

- State uses LiveKit's `{ingress}` keys. LiveKit's `WATCH` transactions become Lua
  compare-and-set scripts on keys in the same hash slot, so Redis Cluster works.
- RTMP, WHIP and URL pull all work. WHIP without transcoding goes through
  crabkit's own [`/whip/v1`](/docs/whip/).

## SIP

`livekit.SIP`: inbound and outbound trunks (and legacy trunks) and dispatch rules
(direct, individual, callee; PINs), with LiveKit's validation and conflict checks.

- `CreateSIPParticipant` and `TransferSIPParticipant` work, as do trunk
  authentication and dispatch-rule evaluation for the SIP service.
- Trunks and rules are stored in LiveKit's `sip_*` hashes. Trunks match by number,
  allowed numbers and source address. Rules apply by priority, with LiveKit's room
  naming and `sip.*` participant attributes.
- Grants are `sip.admin` and `sip.call`.
- Twirp errors keep the SIP status, so `SIPStatusFrom` works in the SDKs.

## Shared state with livekit-server

SIP trunks and rules, and ingress, written through crabkit read back through
livekit-server on the same Redis, and the reverse. You can move the API traffic
for these services between the two servers freely.
