---
title: WHIP
description: Publishing into rooms over WHIP (RFC 9725) with /whip/v1.
---

crabkit serves WHIP ([RFC 9725](https://www.rfc-editor.org/rfc/rfc9725)) on
`/whip/v1`, so OBS, GStreamer, ffmpeg and other WHIP clients can publish into a
room without a LiveKit SDK.

```sh
curl -X POST http://localhost:7880/whip/v1 \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/sdp" \
  --data-binary @offer.sdp
```

The token is a normal join token for the room and identity.

## What's supported

- **One-shot signaling:** `POST` an offer, get an answer and a session URL.
- **Tracks from the offer's m-lines.**
- **Subscription to well-known tracks** through `X-LiveKit-ClientInfo` and
  `subscribedParticipantTrackNames`; the answer waits until those tracks are
  available.
- **Trickle ICE** with `PATCH`, checking the ICE session, bundle mid and
  credentials.
- **ICE restart** with `If-Match: *`. The server keeps its credentials, like pion.
  Media resumes after the restart, which it doesn't in livekit-server.
- **`DELETE`** ends the session. Deleting a session twice returns livekit-server's
  `404 no response from servers`.

LiveKit's ingress service uses `/whip/v1` for WHIP without transcoding, and gets
`WHIPRTCConnectionNotify` reports. In a cluster, WHIP works through any node
(`WHIP.Create`, `WHIPParticipant`), whichever node owns the room.
