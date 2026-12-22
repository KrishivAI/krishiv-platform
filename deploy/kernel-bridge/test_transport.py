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
from krishiv_kernel_bridge.transport import (  # noqa: E402
    Outbox,
    end_gone,
    pump_kernel,
    read_channel,
    serve_connection,
    to_kernel,
    until_over,
    watch_kernel,
)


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


    async def test_a_frame_of_the_wrong_shape_closes_with_4400(self):
        header = {"msg_type": "comm_msg", "msg_id": "m"}
        for frame in (
            {"header": header, "content": 1},
            {"header": header, "metadata": None},
            {"header": header, "channel": []},
            {"header": {"msg_type": 7, "msg_id": "m"}},
            {"header": {"msg_type": "comm_msg"}},
        ):
            kernel = []
            bridge = Bridge(1, kernel.append, session=None)
            ws = FakeWs([json.dumps(frame)])
            await serve_connection(bridge, "relay", ws, "relay")
            self.assertEqual((ws.closed, kernel), (4400, []), frame)

    async def test_a_send_that_fails_skips_that_message_only(self):
        class Kernel(FakeKernel):
            async def send(self, msg):
                if msg == "bad":
                    raise TypeError("no")
                self.got.append(msg)

        kernel = Kernel()
        send, task = to_kernel(kernel)
        send("bad")
        send("good")
        await asyncio.sleep(0.01)
        self.assertEqual(kernel.got, ["good"])
        self.assertFalse(task.done())
        task.cancel()

    async def test_a_message_the_bridge_cannot_handle_is_skipped_by_the_pump(self):
        bridge = Bridge(1, lambda m: None, session=None)
        bridge.register_secret("s3cr3t-value-123")
        seen = []
        bridge.attach("relay", type("C", (), {"send": lambda self, m: seen.append(m)})(), "relay")
        bad = {"header": {"msg_type": "stream"}, "parent_header": {"msg_id": "m"}, "content": {"text": "x"}}
        await pump_kernel(bridge, FakeKernel([bad, reply("m")]))
        self.assertEqual([m["header"]["msg_type"] for m in seen], ["krishiv_attached", "execute_reply"])

    async def test_an_unreadable_channel_message_is_skipped(self):
        items = iter([ValueError("bad signature"), "one", EOFError()])

        async def get():
            item = next(items)
            if isinstance(item, BaseException):
                raise item
            return item

        got = []
        with self.assertRaises(EOFError):
            await read_channel(get, got.append)
        self.assertEqual(got, ["one"])

    async def test_a_task_that_ends_is_not_a_stop(self):
        async def fail():
            raise RuntimeError("x")

        stop = asyncio.Event()
        stopping = asyncio.ensure_future(stop.wait())
        self.assertFalse(await until_over(stopping, [asyncio.ensure_future(fail())]))
        stop.set()
        idle = asyncio.ensure_future(asyncio.sleep(10))
        self.assertTrue(await until_over(stopping, [idle]))
        idle.cancel()

    async def test_a_connection_that_cannot_be_written_to_is_closed(self):
        ws = FakeWs([])

        async def send(text):
            raise ConnectionError

        ws.send = send
        outbox = Outbox(ws)
        outbox.send({})
        await outbox.finish()
        self.assertEqual(ws.closed, 1011)


if __name__ == "__main__":
    unittest.main()
