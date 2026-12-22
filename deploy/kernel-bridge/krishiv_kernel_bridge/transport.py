# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The asyncio side of the bridge: WebSocket connections and the kernel client, both passed in.

`websockets` and `jupyter_client` are imported by the entry point, not here, so this module and its tests need
only the standard library. A WebSocket is anything with `async recv()` raising `ConnectionClosed`-like
`EOFError` at the end, `async send(text)` and `async close(code)`. A kernel client is anything with
`async send(msg)` and `async recv()`.

One bad message is skipped or refused and never ends a task; a task that ends all the same ends the bridge
(`until_over`). A line printed about a skipped message names no content.
"""

import asyncio
import json
import sys

from .bridge import REFUSED


def _note(what, error):
    """A content-free line for the sandbox's log."""
    print(f"kernel bridge: {what} ({type(error).__name__})", file=sys.stderr)


def well_formed(msg):
    """Whether a frame has the shape the bridge and the kernel client rely on."""
    if not isinstance(msg, dict) or not isinstance(msg.get("header"), dict):
        return False
    if not all(isinstance(msg["header"].get(k), str) for k in ("msg_type", "msg_id")):
        return False
    if not isinstance(msg.get("channel", ""), str):
        return False
    return all(isinstance(msg.get(k, {}), dict) for k in ("parent_header", "metadata", "content"))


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
            if what == "close":
                await self._ws.close(value)
                return
            try:
                await self._ws.send(value)
            except Exception as error:  # this connection is broken: close it, so that it is detached
                _note("a connection could not be written to", error)
                await self._ws.close(1011)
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
            except (ValueError, TypeError, RecursionError):
                msg = None
            if not well_formed(msg):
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
        try:
            bridge.on_kernel(msg)
        except Exception as error:  # not forwarded: an unmasked or unmarked message must not leave
            _note("a message of the kernel was skipped", error)


async def read_channel(get, put):
    """Reads one kernel channel for ever; a message that cannot be decoded is skipped."""
    while True:
        try:
            put(await get())
        except (ValueError, TypeError, KeyError, RecursionError) as error:
            _note("an unreadable message of the kernel was skipped", error)


async def until_over(stopping, tasks):
    """Waits for `stopping` or for any of `tasks` to end; true when only `stopping` ended."""
    done, _ = await asyncio.wait({stopping, *tasks}, return_when=asyncio.FIRST_COMPLETED)
    for task in done:
        if task is not stopping and not task.cancelled() and task.exception() is not None:
            _note("a task of the bridge failed", task.exception())
    return done == {stopping}


async def watch_kernel(bridge, interval=0.2):
    """Returns when the kernel process has ended on its own."""
    while not bridge.supervisor.exited():
        await asyncio.sleep(interval)


async def end_gone(bridge, grace=0.5, timeout=2.0):
    """Ends the connections of a bridge whose kernel is gone: what the kernel sent last goes out first.

    No new process is started: after a crash the next kernel is a new one, with a new id.
    """
    await asyncio.sleep(grace)
    bridge.gone()
    loop = asyncio.get_running_loop()
    end = loop.time() + timeout
    while bridge.attached() and loop.time() < end:
        await asyncio.sleep(0.05)


def to_kernel(client):
    """The bridge's `to_kernel` callback for a client: the send runs as a task, in order."""
    queue = asyncio.Queue()

    async def drain():
        while True:
            msg = await queue.get()
            try:
                await client.send(msg)
            except Exception as error:
                _note("a message for the kernel was skipped", error)

    task = asyncio.ensure_future(drain())
    return queue.put_nowait, task
