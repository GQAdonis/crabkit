"""End-to-end test with LiveKit's Python SDK (libwebrtc, like browsers).

A publisher sends real libwebrtc-encoded simulcast video, audio and a data
message; a subscriber must decode video frames, receive audio frames and the
data payload. Exit status 0 on success.

    python rtc_e2e.py [ws://localhost:7880]
"""

import asyncio
import math
import sys
import time

from livekit import api, rtc

URL = sys.argv[1] if len(sys.argv) > 1 else "ws://localhost:7880"
KEY, SECRET = "devkey", "secret"
ROOM = f"py-e2e-{int(time.time() * 1000)}"
W, H = 640, 360


def token(identity: str) -> str:
    return (
        api.AccessToken(KEY, SECRET)
        .with_identity(identity)
        .with_grants(api.VideoGrants(room_join=True, room=ROOM))
        .to_jwt()
    )


async def publish(room: rtc.Room, stop: asyncio.Event) -> None:
    vsrc = rtc.VideoSource(W, H)
    asrc = rtc.AudioSource(48000, 1)
    vtrack = rtc.LocalVideoTrack.create_video_track("cam", vsrc)
    atrack = rtc.LocalAudioTrack.create_audio_track("mic", asrc)
    vopts = rtc.TrackPublishOptions(source=rtc.TrackSource.SOURCE_CAMERA, simulcast=True)
    aopts = rtc.TrackPublishOptions(source=rtc.TrackSource.SOURCE_MICROPHONE)
    await room.local_participant.publish_track(vtrack, vopts)
    await room.local_participant.publish_track(atrack, aopts)

    frame = rtc.VideoFrame(W, H, rtc.VideoBufferType.RGBA, bytearray(W * H * 4))
    samples = 480  # 10 ms @ 48 kHz
    aframe = rtc.AudioFrame.create(48000, 1, samples)
    n = 0
    while not stop.is_set():
        # moving gradient so the encoder produces real (non-trivial) frames
        buf = frame.data
        shade = (n * 4) % 256
        buf[0 : W * 4 * 8] = bytes([shade, 255 - shade, 128, 255]) * (W * 8)
        vsrc.capture_frame(frame)
        for _ in range(3):
            data = aframe.data
            for i in range(samples):
                data[i] = int(8000 * math.sin(2 * math.pi * 440 * (n * 30 + i) / 48000))
            await asrc.capture_frame(aframe)
        n += 1
        await asyncio.sleep(1 / 30)


async def main() -> int:
    got_video = asyncio.Event()
    got_audio = asyncio.Event()
    got_data = asyncio.Event()
    stats = {"video_frames": 0, "audio_frames": 0, "max_width": 0}

    sub = rtc.Room()

    async def consume_video(track: rtc.RemoteVideoTrack) -> None:
        async for ev in rtc.VideoStream(track):
            stats["video_frames"] += 1
            stats["max_width"] = max(stats["max_width"], ev.frame.width)
            if stats["video_frames"] >= 30:
                got_video.set()

    async def consume_audio(track: rtc.RemoteAudioTrack) -> None:
        async for _ in rtc.AudioStream(track):
            stats["audio_frames"] += 1
            if stats["audio_frames"] >= 50:
                got_audio.set()

    @sub.on("track_subscribed")
    def on_track(track, publication, participant):
        if track.kind == rtc.TrackKind.KIND_VIDEO:
            asyncio.ensure_future(consume_video(track))
        elif track.kind == rtc.TrackKind.KIND_AUDIO:
            asyncio.ensure_future(consume_audio(track))

    @sub.on("data_received")
    def on_data(packet: rtc.DataPacket):
        if packet.data == b"hello-libwebrtc" and packet.topic == "e2e":
            got_data.set()

    await sub.connect(URL, token("py-sub"))
    pub = rtc.Room()
    await pub.connect(URL, token("py-pub"))
    stop = asyncio.Event()
    task = asyncio.ensure_future(publish(pub, stop))

    ok = True
    try:
        await asyncio.wait_for(asyncio.gather(got_video.wait(), got_audio.wait()), 20)
        await pub.local_participant.publish_data(b"hello-libwebrtc", reliable=True, topic="e2e")
        await asyncio.wait_for(got_data.wait(), 5)
    except asyncio.TimeoutError:
        ok = False
    stop.set()
    await task
    print(
        f"video_frames={stats['video_frames']} max_width={stats['max_width']} "
        f"audio_frames={stats['audio_frames']} data={got_data.is_set()}"
    )
    await pub.disconnect()
    await sub.disconnect()
    print("PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
