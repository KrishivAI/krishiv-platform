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
        self.relay.sent.clear()
        self.page.sent.clear()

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

    def test_attach_says_who_stores_and_a_new_storer_is_told(self):
        bridge = Bridge(1, lambda m: None, None)
        first, asking, second = Fake(), Fake(), Fake()
        bridge.attach("first", first, role="relay")
        bridge.attach("asking", asking, role="relay", state_only=True)
        bridge.attach("second", second, role="relay")
        self.assertEqual([c.sent[0]["content"]["stores"] for c in (first, asking, second)], [True, False, False])
        bridge.detach("first")
        self.assertEqual(second.sent[-1]["header"]["msg_type"], "krishiv_attached")
        self.assertTrue(second.sent[-1]["content"]["stores"])
        self.assertEqual(len(asking.sent), 1)

    def test_interrupt_and_restart_act_on_the_process_and_never_reach_the_kernel(self):
        done = []

        class Process:
            def interrupt(self):
                done.append("interrupt")

            def restart(self):
                done.append("restart")

        self.bridge.supervisor = Process()
        for kind, content, status in (
            ("interrupt_request", {}, "ok"),
            ("shutdown_request", {"restart": True}, "ok"),
            ("shutdown_request", {"restart": False}, "error"),
        ):
            self.bridge.on_frame("relay", krishiv(kind, **content))
            reply = self.relay.sent[-1]
            self.assertEqual(reply["header"]["msg_type"], kind.replace("_request", "_reply"))
            self.assertEqual(reply["content"]["status"], status)
            self.assertEqual(reply["parent_header"]["msg_type"], kind)
        self.assertEqual(done, ["interrupt", "restart"])
        self.assertEqual(self.kernel, [])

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


class AckAndMaskTest(unittest.TestCase):
    SECRET = "s3cr3t-value-123"

    def setUp(self):
        self.bridge = Bridge(1, lambda m: None, None)
        self.first, self.second = Fake(), Fake()
        self.bridge.attach("first", self.first, role="relay")
        self.bridge.attach("second", self.second, role="relay")
        self.bridge.on_frame("first", request("r1"))

    def test_only_the_storing_connection_may_ack(self):
        self.bridge.on_kernel(kernel_msg("execute_input", "r1"))
        ack = krishiv("krishiv_ack", execution="r1", seq=0, lost=True)
        self.bridge.on_frame("second", ack)
        self.assertEqual(self.second.closed, 4400)
        self.assertEqual(len(self.bridge.ledger.buffered()), 1)
        self.bridge.on_frame("first", ack)
        self.assertEqual(self.bridge.ledger.buffered(), [])

    def test_a_held_tail_waits_for_idle_not_for_the_reply_or_busy(self):
        self.bridge.register_secret(self.SECRET)
        self.bridge.on_kernel(kernel_msg("stream", "r1", name="stdout", text=self.SECRET[:6]))
        self.bridge.on_kernel(kernel_msg("status", "r1", execution_state="busy"))
        self.bridge.on_kernel(kernel_msg("execute_reply", "r1", status="ok"))
        self.bridge.on_kernel(kernel_msg("stream", "r1", name="stdout", text=self.SECRET[6:]))
        self.bridge.on_kernel(kernel_msg("status", "r1", execution_state="idle"))
        text = "".join(m["content"]["text"] for m in self.first.sent if m["header"]["msg_type"] == "stream")
        self.assertEqual(text, "[REDACTED]")

    def test_input_comm_and_prompt_messages_are_masked(self):
        self.bridge.register_secret(self.SECRET)
        for kind in ("execute_input", "comm_msg", "comm_open", "input_request"):
            self.bridge.on_kernel(kernel_msg(kind, "r1", data={self.SECRET: [self.SECRET]}))
        self.assertNotIn(self.SECRET, repr(self.first.sent))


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
