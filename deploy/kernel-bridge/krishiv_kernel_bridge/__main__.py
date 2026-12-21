# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The bridge's entry point: `python3 -I -m krishiv_kernel_bridge`, the user code `krishiv-sandboxd` starts.

It listens on `$PORT` on loopback, where the sandbox's exposed port is forwarded, so only the kernel relay reaches it.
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

from .bridge import Bridge
from .kernel import Client, make_connection_file, spawner
from .supervisor import Supervisor
from .transport import pump_kernel, serve_connection, to_kernel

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
        await self._ws.close(code)


async def run(port, kernel_no, kernel_python, stop, ready=None):
    """Runs one kernel and its bridge until `stop` is set; `ready` is called with the bound port."""
    with tempfile.TemporaryDirectory() as directory:
        connection_file = make_connection_file(directory)
        client = Client(connection_file)
        send, sender = to_kernel(client)
        bridge = Bridge(kernel_no, send, session=None)
        bridge.supervisor = Supervisor(bridge, spawner(kernel_python, connection_file))
        bridge.supervisor.start()
        try:
            await client.start()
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
                await stop.wait()
            pump.cancel()
        finally:
            sender.cancel()
            client.close()
            bridge.supervisor.stop()


async def main():
    stop = asyncio.Event()
    asyncio.get_running_loop().add_signal_handler(signal.SIGTERM, stop.set)
    await run(
        int(os.environ["PORT"]),
        int(os.environ.get("KRISHIV_KERNEL_NO", "1")),
        os.environ.get("KRISHIV_KERNEL_PYTHON", "python3"),
        stop,
    )


if __name__ == "__main__":
    asyncio.run(main())
