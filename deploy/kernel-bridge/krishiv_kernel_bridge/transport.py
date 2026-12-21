# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The asyncio side of the bridge: WebSocket connections and the kernel client, both passed in.

`websockets` and `jupyter_client` are imported by the entry point, not here, so this module and its tests need
only the standard library. A WebSocket is anything with `async recv()` raising `ConnectionClosed`-like
`EOFError` at the end, `async send(text)` and `async close(code)`. A kernel client is anything with
`async send(msg)` and `async recv()`.
"""

import asyncio
import json

from .bridge import REFUSED


class Outbox:
    """What the (synchronous) bridge sees as a connection: `send` queues, a writer task sends in order."""

    def __init__(self, ws):
        self._ws = ws
        self._queue = asyncio.Queue()
        self._task = asyncio.ensure_future(self._write())

    def send(self, msg):
        self._queue.put_nowait(("send", json.dumps(msg)))

    def close(self, code):
        self._queue.put_nowait(("close", code))

    async def _write(self):
        while True:
            what, value = await self._queue.get()
            if what == "send":
                await self._ws.send(value)
            else:
                await self._ws.close(value)
                return

    async def finish(self):
        """Lets what is queued go out, then stops the writer."""
        if not self._task.done():
            self._queue.put_nowait(("close", 1000))
        try:
            await self._task
        except Exception:  # the socket is already gone; nothing more to send
            pass


async def serve_connection(bridge, name, ws, role, state_only=False):
    """Runs one connection until it ends: frames in go to the bridge, a frame that is not JSON closes it with 4400."""
    outbox = Outbox(ws)
    bridge.attach(name, outbox, role, state_only=state_only)
    try:
        while True:
            try:
                raw = await ws.recv()
            except EOFError:
                return
            try:
                msg = json.loads(raw)
                msg["header"]["msg_type"]
            except (ValueError, TypeError, KeyError):
                outbox.close(REFUSED)
                return
            bridge.on_frame(name, msg)
    finally:
        bridge.detach(name)
        await outbox.finish()


async def pump_kernel(bridge, client):
    """Hands every message of the kernel to the bridge until the client ends (`EOFError`)."""
    while True:
        try:
            msg = await client.recv()
        except EOFError:
            return
        bridge.on_kernel(msg)


def to_kernel(client):
    """The bridge's `to_kernel` callback for a client: the send runs as a task, in order."""
    queue = asyncio.Queue()

    async def drain():
        while True:
            await client.send(await queue.get())

    task = asyncio.ensure_future(drain())
    return queue.put_nowait, task
