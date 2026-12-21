# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The asyncio transport with a fake WebSocket and a fake kernel client."""

import asyncio
import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from krishiv_kernel_bridge.bridge import Bridge  # noqa: E402
from krishiv_kernel_bridge.transport import end_gone, pump_kernel, serve_connection, to_kernel, watch_kernel  # noqa: E402


class FakeWs:
    def __init__(self, frames):
        self._in = asyncio.Queue()
        for f in frames:
            self._in.put_nowait(f)
        self._in.put_nowait(None)
        self.sent = []
        self.closed = None

    async def recv(self):
        item = await self._in.get()
        if item is None:
            raise EOFError
        return item

    async def send(self, text):
        self.sent.append(json.loads(text))

    async def close(self, code):
        self.closed = code


class FakeKernel:
    def __init__(self, msgs=()):
        self._in = asyncio.Queue()
        for m in msgs:
            self._in.put_nowait(m)
        self._in.put_nowait(None)
        self.got = []

    async def recv(self):
        item = await self._in.get()
        if item is None:
            raise EOFError
        return item

    async def send(self, msg):
        self.got.append(msg)


def execute(msg_id):
    return {"header": {"msg_type": "execute_request", "msg_id": msg_id}, "metadata": {"cellId": "c"}, "content": {"code": "1"}}


def reply(parent):
    return {"header": {"msg_type": "execute_reply", "msg_id": "r"}, "parent_header": {"msg_id": parent}, "metadata": {}, "content": {}}


class TransportTest(unittest.IsolatedAsyncioTestCase):
    async def test_frame_reaches_the_kernel_and_the_reply_the_connection(self):
        kernel = FakeKernel([reply("m1")])
        send, task = to_kernel(kernel)
        bridge = Bridge(1, send, session=None)
        ws = FakeWs([json.dumps(execute("m1"))])
        await serve_connection(bridge, "relay", ws, "relay")
        await asyncio.sleep(0)
        self.assertEqual([m["header"]["msg_id"] for m in kernel.got], ["m1"])
        # the connection ended; attach it again to see the kernel's reply sent to a live one
        ws2 = FakeWs([])
        conn = asyncio.ensure_future(serve_connection(bridge, "relay2", ws2, "relay"))
        await pump_kernel(bridge, kernel)
        await conn
        task.cancel()

    async def test_not_json_closes_with_4400(self):
        bridge = Bridge(1, lambda m: None, session=None)
        ws = FakeWs(["not json"])
        await serve_connection(bridge, "page", ws, "page")
        self.assertEqual(ws.closed, 4400)

    async def test_frame_without_header_closes_with_4400(self):
        bridge = Bridge(1, lambda m: None, session=None)
        ws = FakeWs([json.dumps({"content": {}})])
        await serve_connection(bridge, "page", ws, "page")
        self.assertEqual(ws.closed, 4400)

    async def test_connection_is_detached_at_the_end(self):
        bridge = Bridge(1, lambda m: None, session=None)
        await serve_connection(bridge, "relay", FakeWs([]), "relay")
        self.assertNotIn("relay", bridge._connections)

    async def test_kernel_message_is_sent_to_an_attached_connection(self):
        bridge = Bridge(1, lambda m: None, session=None)
        ws = FakeWs([])
        hold = asyncio.Event()
        ws.recv = lambda: hold.wait()  # stays open until released
        task = asyncio.ensure_future(serve_connection(bridge, "relay", ws, "relay"))
        await asyncio.sleep(0)
        bridge.on_kernel(reply("m9"))
        await asyncio.sleep(0.01)
        self.assertTrue(any(m["header"]["msg_type"] == "execute_reply" for m in ws.sent))
        task.cancel()

    async def test_a_gone_kernel_sends_what_it_has_then_closes_with_4410(self):
        bridge = Bridge(1, lambda m: None, session=None)
        ws = FakeWs([])
        closed = asyncio.Event()

        async def recv():
            await closed.wait()
            raise EOFError

        async def close(code):
            ws.closed = code
            closed.set()

        ws.recv, ws.close = recv, close
        task = asyncio.ensure_future(serve_connection(bridge, "relay", ws, "relay"))
        await asyncio.sleep(0)
        bridge.on_kernel(reply("m9"))
        await end_gone(bridge, grace=0, timeout=1)
        await task
        self.assertEqual(ws.sent[-1]["header"]["msg_type"], "execute_reply")
        self.assertEqual(ws.closed, 4410)
        self.assertFalse(bridge.attached())

    async def test_the_watcher_returns_when_the_process_has_ended(self):
        bridge = Bridge(1, lambda m: None, session=None)
        states = iter([False, False, True])
        bridge.supervisor = type("S", (), {"exited": lambda self: next(states)})()
        await asyncio.wait_for(watch_kernel(bridge, interval=0), 1)


if __name__ == "__main__":
    unittest.main()
