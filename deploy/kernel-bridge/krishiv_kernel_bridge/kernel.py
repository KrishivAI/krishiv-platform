# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The kernel process and its ZeroMQ client on loopback: the one module that needs `jupyter_client`.

The kernel runs on its own Python (`KRISHIV_KERNEL_PYTHON`), which has `ipykernel`; nothing of the bridge's
environment is on it. Binary buffers of a message are dropped: the bridge's frames are JSON text.
"""

import asyncio
import json
import os
import subprocess

from jupyter_client import AsyncKernelClient
from jupyter_client.connect import write_connection_file
from jupyter_client.jsonutil import json_default

from .transport import read_channel

_READ = ("iopub", "shell", "stdin", "control")
_SEND = {"shell": "shell", "stdin": "stdin", "control": "control"}


class KernelProcess(subprocess.Popen):
    """A `Popen` whose `kill` also waits, so a restart finds the ports free."""

    def kill(self):
        super().kill()
        self.wait()


def make_connection_file(directory):
    """A connection file with fresh loopback ports and a signing key, readable by this user only."""
    path = os.path.join(directory, "kernel.json")
    write_connection_file(path, ip="127.0.0.1", key=os.urandom(32).hex().encode())
    return path


def spawner(python, connection_file):
    """`spawn` for the `Supervisor`. The session is not handed on: in 0.2 the kernel makes its own."""

    def spawn(_session):
        return KernelProcess([python, "-m", "ipykernel_launcher", "-f", connection_file])

    return spawn


class Client:
    """What `transport` asks of a kernel client: `send(msg)` and `recv()`, with the channel in the message."""

    def __init__(self, connection_file):
        self._client = AsyncKernelClient(connection_file=connection_file)
        self._client.load_connection_file()
        self._queue = asyncio.Queue()
        #: The reader tasks, one per channel; one that ends ends the bridge.
        self.readers = []

    async def start(self, timeout=60):
        """Connects and waits for the kernel to answer; raises `RuntimeError` when it does not."""
        # No heartbeat: without a kernel manager, one missed one-second beat reads as "Kernel died", which a
        # kernel that is still starting on a busy sandbox can do.
        self._client.start_channels(hb=False)
        await self._client.wait_for_ready(timeout=timeout)
        self.readers = [asyncio.ensure_future(self._read(name)) for name in _READ]

    async def _read(self, name):
        channel = getattr(self._client, f"{name}_channel")

        def put(msg):
            msg.pop("buffers", None)
            msg["channel"] = name
            self._queue.put_nowait(json.loads(json.dumps(msg, default=json_default)))

        await read_channel(channel.get_msg, put)

    async def send(self, msg):
        channel = getattr(self._client, f"{_SEND.get(msg.get('channel'), 'shell')}_channel")
        channel.send(
            {
                "header": msg["header"],
                "parent_header": msg.get("parent_header") or {},
                "metadata": msg.get("metadata") or {},
                "content": msg.get("content") or {},
            }
        )

    async def recv(self):
        return await self._queue.get()

    def close(self):
        for reader in self.readers:
            reader.cancel()
        self._client.stop_channels()
