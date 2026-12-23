# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The bridge's own messages: replay, cell state, acks and a changed Connect session."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from krishiv_kernel_bridge.control import Control, Refused  # noqa: E402
from krishiv_kernel_bridge.ledger import Ledger  # noqa: E402


def control(kind, **content):
    return {"header": {"msg_type": kind, "msg_id": "m"}, "metadata": {}, "content": content}


def started(ledger, msg_id="r1", cell="c1"):
    ledger.on_request(
        {"header": {"msg_type": "execute_request", "msg_id": msg_id}, "metadata": {"cellId": cell}, "content": {}}
    )
    ledger.on_kernel_message(
        {"header": {"msg_type": "execute_input", "msg_id": "i"}, "parent_header": {"msg_id": msg_id}, "content": {}}
    )


class ControlTest(unittest.TestCase):
    def setUp(self):
        self.ledger = Ledger(kernel_no=1)
        self.control = Control(self.ledger, session={"id": "s0", "endpoint": "e0"})

    def test_replay_request_is_answered_with_messages_and_the_cell_table(self):
        started(self.ledger)
        answer = self.control.handle(control("krishiv_replay_request", known={}))
        self.assertEqual(answer["header"]["msg_type"], "krishiv_replay_reply")
        self.assertEqual(len(answer["content"]["messages"]), 1)
        self.assertEqual(answer["content"]["cells"][0]["cell_id"], "c1")

    def test_cell_state_asks_for_each_cell_and_none_for_an_unknown_one(self):
        started(self.ledger)
        answer = self.control.handle(control("krishiv_cell_state", cells=["c1", "zz"]))
        states = answer["content"]["cells"]
        self.assertTrue(states["c1"]["running"])
        self.assertIsNone(states["zz"])

    def test_ack_frees_the_buffer_and_answers_nothing(self):
        started(self.ledger)
        self.assertIsNone(self.control.handle(control("krishiv_ack", execution="r1", seq=0, lost=False)))
        self.assertEqual(self.ledger.buffered(), [])

    def test_session_changed_replaces_the_pair_the_kernel_is_given(self):
        self.assertIsNone(self.control.handle(control("krishiv_session_changed", id="s1", endpoint="e1")))
        self.assertEqual(self.control.session, {"id": "s1", "endpoint": "e1"})

    def test_a_page_may_send_only_replay_and_session_changed(self):
        for kind in ("krishiv_ack", "krishiv_cell_state", "krishiv_other"):
            with self.assertRaises(Refused):
                self.control.handle(control(kind), from_page=True)
        self.control.handle(control("krishiv_replay_request", known={}), from_page=True)

    def test_a_krishiv_message_of_an_unknown_kind_is_refused(self):
        with self.assertRaises(Refused):
            self.control.handle(control("krishiv_nope"))

    def test_a_malformed_message_is_refused_without_its_content(self):
        with self.assertRaises(Refused) as caught:
            self.control.handle(control("krishiv_ack", execution="secret-marker"))
        self.assertNotIn("secret-marker", str(caught.exception))

    def test_an_ack_for_an_unknown_execution_is_refused(self):
        with self.assertRaises(Refused):
            self.control.handle(control("krishiv_ack", execution="nope", seq=1, lost=False))

    def test_the_kernels_own_comm_and_other_messages_are_not_ours(self):
        self.assertFalse(Control.owns({"header": {"msg_type": "comm_msg"}}))
        self.assertTrue(Control.owns({"header": {"msg_type": "krishiv_ack"}}))


if __name__ == "__main__":
    unittest.main()
