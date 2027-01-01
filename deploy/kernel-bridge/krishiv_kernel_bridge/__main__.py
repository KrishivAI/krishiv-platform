# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The bridge's entry point: `python3 -I -m krishiv_kernel_bridge`, the user code `krishiv-sandboxd` starts.

It listens on `$PORT` on loopback. From outside the sandbox only the kernel relay reaches it, through the agent's data
channel; code in the sandbox, the kernel's included, can open it too.
Whether a cell runs goes to the agent over the bridge's standard input (`busy`).
`/channels` is a connection that may be named the storing one; `/state` never is (it asks `krishiv_cell_state`).
`KRISHIV_KERNEL_NO` is the kernel's number in its notebook session. Because of `-I`, the image installs this
package into the bridge's own environment.
"""

import asyncio
import itertools
import os
import signal
import tempfile

from websockets.asyncio.server import serve
from websockets.exceptions import ConnectionClosed

from .bridge import KERNEL_GONE, Bridge
from .busy import reporter
from .kernel import Client, make_connection_file, spawner
from .supervisor import Supervisor
from .transport import (
    end_gone,
    pump_kernel,
    serve_connection,
    to_kernel,
    until_over,
    watch_kernel,
)

# The largest frame a connection may send: a notebook cell, not a file.
MAX_FRAME = 16 * 1024 * 1024


class Socket:
    """A `websockets` connection as `transport` wants it."""

    def __init__(self, ws):
        self._ws = ws

    async def recv(self):
        try:
            return await self._ws.recv()
        except ConnectionClosed:
            raise EOFError from None

    async def send(self, text):
        await self._ws.send(text)

    async def close(self, code):
        await self._ws.close(code, "KRISHIV_KERNEL_GONE" if code == KERNEL_GONE else "")


async def run(port, kernel_no, kernel_python, stop, ready=None, report_busy=None):
    """Runs one kernel and its bridge until `stop` is set; `ready` is called with the bound port, and `report_busy`
    with each change of whether a cell runs.

    Returns `False` when it ended on its own: the kernel process exited, or a task of the bridge ended.
    """
    with tempfile.TemporaryDirectory() as directory:
        connection_file = make_connection_file(directory)
        client = Client(connection_file)
        send, sender = to_kernel(client)
        bridge = Bridge(kernel_no, send, session=None, report_busy=report_busy)
        bridge.supervisor = Supervisor(bridge, spawner(kernel_python, connection_file))
        bridge.supervisor.start()
        watcher = asyncio.ensure_future(watch_kernel(bridge))
        try:
            starting = asyncio.ensure_future(client.start())
            await asyncio.wait({starting, watcher}, return_when=asyncio.FIRST_COMPLETED)
            if watcher.done():
                starting.cancel()
                return False
            starting.result()
            pump = asyncio.ensure_future(pump_kernel(bridge, client))
            names = itertools.count(1)

            async def handle(ws):
                state_only = ws.request.path == "/state"
                await serve_connection(
                    bridge, f"c{next(names)}", Socket(ws), "relay", state_only=state_only
                )

            async with serve(handle, "127.0.0.1", port, max_size=MAX_FRAME) as server:
                if ready is not None:
                    ready(server.sockets[0].getsockname()[1])
                stopping = asyncio.ensure_future(stop.wait())
                died = not await until_over(stopping, [watcher, pump, sender, *client.readers])
                if died:
                    stopping.cancel()
                    await end_gone(bridge)
            pump.cancel()
            return not died
        finally:
            watcher.cancel()
            sender.cancel()
            client.close()
            bridge.supervisor.stop()


async def main():
    # First of all: what starts later must not inherit the pipe.
    report_busy = reporter()
    stop = asyncio.Event()
    asyncio.get_running_loop().add_signal_handler(signal.SIGTERM, stop.set)
    ended_well = await run(
        int(os.environ["PORT"]),
        int(os.environ["KRISHIV_KERNEL_NO"]),
        os.environ.get("KRISHIV_KERNEL_PYTHON", "python3"),
        stop,
        report_busy=report_busy,
    )
    if not ended_well:
        # A non-zero exit is how the sandbox learns of the crash. No content in the line.
        raise SystemExit("the kernel process or a task of the bridge ended")


if __name__ == "__main__":
    asyncio.run(main())
