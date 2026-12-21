# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The bridge's routing between pages, the relay and the kernel, with fake transports."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from krishiv_kernel_bridge.bridge import Bridge  # noqa: E402


def request(msg_id, cell="c1"):
    return {"header": {"msg_type": "execute_request", "msg_id": msg_id}, "metadata": {"cellId": cell}, "content": {"code": "1"}}


def kernel_msg(kind, parent, **content):
    return {"header": {"msg_type": kind, "msg_id": kind}, "parent_header": {"msg_id": parent}, "metadata": {}, "content": content}


def krishiv(kind, **content):
    return {"header": {"msg_type": kind, "msg_id": kind}, "metadata": {}, "content": content}


class Fake:
    def __init__(self):
        self.sent = []
        self.closed = None

    def send(self, msg):
        self.sent.append(msg)

    def close(self, code):
        self.closed = code


class BridgeTest(unittest.TestCase):
    def setUp(self):
        self.kernel = []
        self.bridge = Bridge(kernel_no=1, to_kernel=self.kernel.append, session={"id": "s", "endpoint": "e"})
        self.relay = Fake()
        self.page = Fake()
        self.bridge.attach("relay", self.relay, role="relay")
        self.bridge.attach("page", self.page, role="page")

    def test_an_execute_request_reaches_the_kernel_and_is_noted(self):
        self.bridge.on_frame("page", request("r1"))
        self.assertEqual(self.kernel[0]["header"]["msg_id"], "r1")
        self.bridge.on_kernel(kernel_msg("execute_input", "r1"))
        self.assertTrue(self.bridge.ledger.busy())

    def test_kernel_output_goes_to_every_connection_marked(self):
        self.bridge.on_frame("page", request("r1"))
        self.bridge.on_kernel(kernel_msg("execute_input", "r1"))
        for conn in (self.relay, self.page):
            self.assertEqual(conn.sent[-1]["metadata"]["krishiv"]["seq"], 0)

    def test_a_page_message_of_ours_other_than_replay_closes_with_4400(self):
        self.bridge.on_frame("page", krishiv("krishiv_ack", execution="r1", seq=0, lost=False))
        self.assertEqual(self.page.closed, 4400)

    def test_the_relay_may_ask_cell_state_and_gets_the_answer_alone(self):
        self.bridge.on_frame("relay", krishiv("krishiv_cell_state", cells=["c1"]))
        self.assertEqual(self.relay.sent[-1]["header"]["msg_type"], "krishiv_cell_state_reply")
        self.assertEqual(self.page.sent, [])

    def test_krishiv_messages_never_reach_the_kernel(self):
        self.bridge.on_frame("page", krishiv("krishiv_replay_request", known={}))
        self.assertEqual(self.kernel, [])
        self.assertEqual(self.page.sent[-1]["header"]["msg_type"], "krishiv_replay_reply")

    def test_a_session_change_is_kept_for_the_next_kernel_process(self):
        self.bridge.on_frame("page", krishiv("krishiv_session_changed", id="s2", endpoint="e2"))
        self.assertEqual(self.bridge.session, {"id": "s2", "endpoint": "e2"})

    def test_attach_tells_the_connection_whether_it_stores(self):
        other = Fake()
        self.assertTrue(self.bridge.attach("q", other, role="relay")["stores"] is False)
        self.assertTrue(self.bridge.attach("r", Fake(), role="relay", state_only=True)["stores"] is False)

    def test_detach_passes_storing_to_the_next(self):
        self.bridge.detach("relay")
        self.assertEqual(self.bridge.ledger.storer(), "page")

    def test_other_messages_go_to_the_kernel_unchanged(self):
        msg = {"header": {"msg_type": "comm_msg", "msg_id": "c"}, "metadata": {}, "content": {}}
        self.bridge.on_frame("page", msg)
        self.assertEqual(self.kernel, [msg])

    def test_a_frame_from_an_unknown_connection_is_ignored(self):
        self.bridge.on_frame("ghost", request("r9"))
        self.assertEqual(self.kernel, [])


class BusyReportTest(unittest.TestCase):
    def test_the_busy_state_is_reported_on_change_only(self):
        seen = []
        bridge = Bridge(1, lambda m: None, {"id": "s", "endpoint": "e"}, report_busy=seen.append)
        bridge.attach("page", Fake(), role="page")
        bridge.on_frame("page", request("r1"))
        bridge.on_kernel(kernel_msg("execute_input", "r1"))
        bridge.on_kernel(kernel_msg("stream", "r1", name="stdout", text="x"))
        bridge.on_kernel(kernel_msg("execute_reply", "r1", status="ok"))
        self.assertEqual(seen, [True, False])


if __name__ == "__main__":
    unittest.main()


class MaskingTest(unittest.TestCase):
    def test_a_registered_secret_never_leaves(self):
        sent = []

        class Conn:
            def send(self, m):
                sent.append(m)

            def close(self, code):
                pass

        b = Bridge(1, lambda m: None, "s1")
        b.attach("relay", Conn(), "relay")
        b.register_secret("s3cr3t-value-123")
        b.on_kernel({"header": {"msg_type": "stream"}, "parent_header": {"msg_id": "r1"}, "metadata": {}, "content": {"name": "stdout", "text": "x s3cr3t-value-123\n"}})
        self.assertNotIn("s3cr3t-value-123", repr(sent))
        self.assertIn("[REDACTED]", repr(sent))
