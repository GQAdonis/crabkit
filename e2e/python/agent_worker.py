"""A LiveKit Agents worker used by agents_e2e.py: joins the room it is
dispatched to and announces itself through participant attributes."""

import asyncio
import os
import sys

from livekit.agents import AgentServer, JobContext, JobExecutorType

name = sys.argv[1] if len(sys.argv) > 1 else ""
server = AgentServer(
    ws_url=os.environ.get("LIVEKIT_URL", "ws://localhost:7880"),
    api_key="devkey",
    api_secret="secret",
    job_executor_type=JobExecutorType.THREAD,
    num_idle_processes=0,
    port=0,
)


@server.rtc_session(agent_name=name)
async def entrypoint(ctx: JobContext) -> None:
    await ctx.connect()
    await ctx.room.local_participant.set_attributes(
        {"greeting": f"hello from {name or 'default'}", "dispatch_meta": ctx.job.metadata}
    )
    await asyncio.Event().wait()


if __name__ == "__main__":
    asyncio.run(server.run(devmode=True))
