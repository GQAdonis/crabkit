---
title: Move and forward participants
description: MoveParticipant and ForwardParticipant, LiveKit Cloud's room-to-room APIs, in an open-source server.
---

`RoomService.MoveParticipant` and `RoomService.ForwardParticipant` are part of
LiveKit's API, but open-source livekit-server answers both with
`not implemented`; they work on LiveKit Cloud. crabkit implements them, on one
node and across nodes.

Both need the `roomAdmin` grant for the source room and the `destinationRoom`
grant for the destination.

## Move

The participant leaves its room and joins the destination with its tracks.

```go
_, err := roomClient.MoveParticipant(ctx, &livekit.MoveParticipantRequest{
    Room:            "lobby",
    Identity:        "alice",
    DestinationRoom: "stage",
})
```

- The client gets a `RoomMovedResponse` with the new room, a token for it and its
  participants. The SDKs handle this event.
- If both rooms are on the same core, the move happens in place, without
  reconnecting.
- Otherwise, including when the destination is on another crabkit or
  livekit-server node, the client gets the same response and a reconnect request,
  and rejoins the destination.

## Forward

A mirror of the participant appears in the destination room, while the original
stays where it is.

```go
_, err := roomClient.ForwardParticipant(ctx, &livekit.ForwardParticipantRequest{
    Room:            "stage",
    Identity:        "speaker",
    DestinationRoom: "overflow-1",
})
```

- The mirror has the same sid, identity and tracks, with kind detail `FORWARDED`.
- It follows the source's metadata, attributes, data messages and speaking state,
  and leaves when the source does. Removing the mirror ends the forward.
- Data sent to the mirror reaches the source, so RPC works in both directions
  between the rooms, and `PerformRpc` to the mirror runs against the source.
- Room-wide broadcasts in the destination stay there.

### Across nodes: forward links

On one node, media reaches the destination's core over the fan-out relay. To
another crabkit node, it travels over a **forward link**, like LiveKit Cloud's
relayed tracks:

- The source core opens a TCP connection to the destination node's HTTP port: an
  upgrade to `/crabkit/link`, authorized with a token from the cluster's API keys.
  The connection lands on the destination room's core.
- There, the mirror publishes real local tracks fed from the link, so simulcast
  selection, dynacast, active speaker and subscription permissions work as for
  any other publisher.
- The source treats the link as one more subscriber of each forwarded track.
  Packets flow only while the destination has subscribers. Keyframe requests, and
  the layers the destination needs, come back over the link.

The nodes must be able to reach each other directly. If they can't,
`ForwardParticipant` answers `unavailable: destination node unreachable`.

## Use cases

- **Overflow rooms:** forward a stage's speakers into overflow rooms on other
  nodes, each with its own audience.
- **Breakouts:** move participants between a main room and breakout rooms without
  a client-side reconnect flow of your own.
- **Interpreters and moderators** who need to appear in several rooms at once.
