"""Demo bot: joins a crabkit room, publishes an animated test pattern and a
quiet tone, and answers chat messages. Uses the LiveKit Python SDK (libwebrtc).

    python demo/bot.py [room]      (connects to ws://localhost:7880, keys devkey/secret)
"""

import asyncio
import math
import sys
import time

import numpy as np
from livekit import api, rtc

ROOM = sys.argv[1] if len(sys.argv) > 1 else "demo"
W, H, FPS = 640, 360, 30


def token() -> str:
    return (
        api.AccessToken("devkey", "secret")
        .with_identity("crab-bot")
        .with_name("🦀 crab bot")
        .with_grants(api.VideoGrants(room_join=True, room=ROOM))
        .to_jwt()
    )


async def video(source: rtc.VideoSource) -> None:
    yy, xx = np.mgrid[0:H, 0:W]
    t0 = time.monotonic()
    while True:
        t = time.monotonic() - t0
        frame = np.empty((H, W, 4), dtype=np.uint8)
        frame[..., 0] = (127 + 127 * np.sin(xx / 40 + t * 2)).astype(np.uint8)
        frame[..., 1] = (127 + 127 * np.sin(yy / 30 + t * 3)).astype(np.uint8)
        frame[..., 2] = (127 + 127 * np.sin((xx + yy) / 60 - t)).astype(np.uint8)
        frame[..., 3] = 255
        # a moving white square so motion is obvious
        cx = int((W - 60) * (0.5 + 0.5 * math.sin(t)))
        frame[150:210, cx : cx + 60, :3] = 255
        source.capture_frame(rtc.VideoFrame(W, H, rtc.VideoBufferType.RGBA, frame.tobytes()))
        await asyncio.sleep(1 / FPS)


async def audio(source: rtc.AudioSource) -> None:
    sr, n = 48000, 480
    phase = 0.0
    while True:
        t = (np.arange(n) + phase) / sr
        tone = (0.03 * np.sin(2 * np.pi * 440 * t) * (np.sin(2 * np.pi * 0.5 * t) > 0)).astype(np.float32)
        await source.capture_frame(rtc.AudioFrame((tone * 32767).astype(np.int16).tobytes(), sr, 1, n))
        phase += n


async def main() -> None:
    room = rtc.Room()

    async def on_chat(reader: rtc.TextStreamReader, identity: str) -> None:
        text = await reader.read_all()
        who = room.remote_participants.get(identity)
        name = who.name if who else identity
        await room.local_participant.send_text(f"hi {name}, you said: {text!r} 🦀", topic="lk.chat")

    room.register_text_stream_handler("lk.chat", lambda r, i: asyncio.ensure_future(on_chat(r, i)))
    await room.connect("ws://localhost:7880", token())
    print(f"bot joined room {ROOM!r}")

    vsrc = rtc.VideoSource(W, H)
    await room.local_participant.publish_track(
        rtc.LocalVideoTrack.create_video_track("pattern", vsrc),
        rtc.TrackPublishOptions(source=rtc.TrackSource.SOURCE_CAMERA, simulcast=True),
    )
    asrc = rtc.AudioSource(48000, 1)
    await room.local_participant.publish_track(
        rtc.LocalAudioTrack.create_audio_track("tone", asrc),
        rtc.TrackPublishOptions(source=rtc.TrackSource.SOURCE_MICROPHONE),
    )
    await asyncio.gather(video(vsrc), audio(asrc))


if __name__ == "__main__":
    asyncio.run(main())
