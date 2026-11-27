"""Agent dispatch end to end with the LiveKit Agents framework:
automatic dispatch on room start, explicit dispatch through
AgentDispatchService, listing, and deletion (the agent leaves)."""

import asyncio
import os
import subprocess
import sys
import time

from livekit import api, rtc

URL = os.environ.get("LIVEKIT_URL", "ws://localhost:7880")
HTTP = URL.replace("ws://", "http://")
HERE = os.path.dirname(os.path.abspath(__file__))


def token(identity: str, room: str) -> str:
    return (
        api.AccessToken("devkey", "secret")
        .with_identity(identity)
        .with_grants(api.VideoGrants(room_join=True, room=room))
        .to_jwt()
    )


async def wait_for(cond, timeout: float, what: str):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        v = cond()
        if v:
            return v
        await asyncio.sleep(0.1)
    raise AssertionError(f"timed out waiting for {what}")


def agents(room: rtc.Room):
    return [p for p in room.remote_participants.values() if p.kind == rtc.ParticipantKind.PARTICIPANT_KIND_AGENT]


async def main() -> None:
    # workers may connect to another node of the cluster (WORKER_URL)
    env = dict(os.environ, LIVEKIT_URL=os.environ.get("WORKER_URL", URL))
    workers = [
        subprocess.Popen(
            [sys.executable, os.path.join(HERE, "agent_worker.py"), n],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=env,
        )
        for n in ("", "named")
    ]
    try:
        await asyncio.sleep(4)  # workers register
        room_name = f"agents-{int(time.time() * 1000)}"
        room = rtc.Room()
        await room.connect(URL, token("user", room_name))

        # 1. the unnamed worker is dispatched when the room starts
        default = await wait_for(
            lambda: next((p for p in agents(room) if p.attributes.get("greeting") == "hello from default"), None),
            20,
            "default agent",
        )
        assert default.attributes.get("lk.agent_name") == "", default.attributes
        print("auto dispatch ok:", default.identity)

        # 2. the named worker only comes on an explicit dispatch
        lk = api.LiveKitAPI(HTTP, "devkey", "secret")
        d = await lk.agent_dispatch.create_dispatch(
            api.CreateAgentDispatchRequest(agent_name="named", room=room_name, metadata="m1")
        )
        named = await wait_for(
            lambda: next((p for p in agents(room) if p.attributes.get("greeting") == "hello from named"), None),
            20,
            "named agent",
        )
        assert named.attributes.get("dispatch_meta") == "m1", named.attributes
        assert named.attributes.get("lk.agent_name") == "named", named.attributes
        print("explicit dispatch ok:", named.identity)

        # 3. list
        ds = await lk.agent_dispatch.list_dispatch(room_name=room_name)
        by_name = {x.agent_name: x for x in ds}
        assert set(by_name) == {"", "named"}, [x.agent_name for x in ds]
        assert by_name["named"].metadata == "m1" and by_name["named"].id == d.id, by_name["named"]
        print("list ok:", len(ds), "dispatches")

        # 4. delete: the named agent's job is terminated and it leaves
        await lk.agent_dispatch.delete_dispatch(d.id, room_name)
        await wait_for(lambda: named.identity not in room.remote_participants, 20, "named agent to leave")
        assert any(p.identity == default.identity for p in agents(room))
        print("delete ok")

        await room.disconnect()

        # 5. dispatch declared in the creating participant's token
        room2_name = room_name + "-tok"
        tok = (
            api.AccessToken("devkey", "secret")
            .with_identity("user2")
            .with_grants(api.VideoGrants(room_join=True, room=room2_name))
            .with_room_config(api.RoomConfiguration(agents=[api.RoomAgentDispatch(agent_name="named", metadata="tok")]))
            .to_jwt()
        )
        room2 = rtc.Room()
        await room2.connect(URL, tok)
        p = await wait_for(
            lambda: next((p for p in agents(room2) if p.attributes.get("dispatch_meta") == "tok"), None), 20, "token agent"
        )
        assert p.attributes.get("lk.agent_name") == "named", p.attributes
        # the token's dispatch replaces the default one
        assert not any(a.attributes.get("greeting") == "hello from default" for a in agents(room2))
        print("token dispatch ok:", p.identity)
        await room2.disconnect()
        await lk.aclose()
        print("PASS")
    finally:
        for w in workers:
            w.terminate()
        for w in workers:
            try:
                w.wait(10)
            except subprocess.TimeoutExpired:
                w.kill()


if __name__ == "__main__":
    asyncio.run(main())
