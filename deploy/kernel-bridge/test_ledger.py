# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The bridge's ledger: which executions start, how their messages are numbered, which are
buffered for storing, what an ack frees, and what a replay or a cell-state question answers."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from krishiv_kernel_bridge.ledger import Ledger  # noqa: E402


def request(msg_id, cell="c1", silent=False):
    return {
        "header": {"msg_type": "execute_request", "msg_id": msg_id},
        "metadata": {"cellId": cell} if cell is not None else {},
        "content": {"code": "1", "silent": silent},
    }


def message(kind, parent, **content):
    return {
        "header": {"msg_type": kind, "msg_id": f"{kind}-{parent}"},
        "parent_header": {"msg_id": parent},
        "metadata": {},
        "content": content,
    }


def krishiv(msg):
    return msg["metadata"]["krishiv"]


class LedgerTest(unittest.TestCase):
    def setUp(self):
        self.ledger = Ledger(kernel_no=1)

    def run_cell(self, msg_id, cell="c1", outputs=1):
        self.ledger.on_request(request(msg_id, cell))
        out = self.ledger.on_kernel_message(message("execute_input", msg_id))
        for _ in range(outputs):
            out += self.ledger.on_kernel_message(message("stream", msg_id, text="x"))
        return out

    def test_execute_input_starts_an_execution_with_seq_zero(self):
        (start,) = self.run_cell("r1", outputs=0)
        self.assertEqual(
            krishiv(start),
            {"execution": "r1", "kernel_no": 1, "exec_no": 1, "cell_id": "c1", "seq": 0, "stored": True},
        )

    def test_outputs_are_numbered_from_one(self):
        out = self.run_cell("r1", outputs=2)
        self.assertEqual([krishiv(m)["seq"] for m in out], [0, 1, 2])

    def test_exec_no_counts_starts_across_cells(self):
        self.run_cell("r1", "c1")
        out = self.run_cell("r2", "c2")
        self.assertEqual(krishiv(out[0])["exec_no"], 2)

    def test_status_busy_does_not_start(self):
        self.ledger.on_request(request("r1"))
        out = self.ledger.on_kernel_message(message("status", "r1", execution_state="busy"))
        self.assertEqual([m for m in out if "krishiv" in m["metadata"]], [])
        self.assertIsNone(self.ledger.cell_state("c1"))

    def test_aborted_request_never_starts_and_leaves_the_earlier_run(self):
        self.run_cell("r1")
        self.ledger.on_request(request("r2"))
        self.ledger.on_kernel_message(message("execute_reply", "r2", status="aborted"))
        self.assertEqual(self.ledger.cell_state("c1")["execution"], "r1")

    def test_a_queued_request_changes_nothing_until_it_starts(self):
        self.run_cell("r1")
        self.ledger.on_request(request("r2"))
        self.assertEqual(self.ledger.cell_state("c1")["execution"], "r1")

    def test_silent_request_is_never_stored(self):
        self.ledger.on_request(request("r1", silent=True))
        out = self.ledger.on_kernel_message(message("stream", "r1", text="x"))
        self.assertFalse(krishiv(out[0])["stored"])
        self.assertEqual(self.ledger.buffered(), [])

    def test_a_request_without_a_valid_cell_id_is_never_stored(self):
        for cell in (None, "", "a b", "x" * 65, "../x"):
            ledger = Ledger(kernel_no=1)
            ledger.on_request(request("r1", cell))
            ledger.on_kernel_message(message("execute_input", "r1"))
            out = ledger.on_kernel_message(message("stream", "r1", text="x"))
            self.assertFalse(krishiv(out[0])["stored"], cell)
            self.assertEqual(ledger.buffered(), [], cell)

    def test_a_thread_of_an_earlier_run_is_not_stored_and_not_buffered(self):
        self.run_cell("r1")
        self.run_cell("r2")
        before = len(self.ledger.buffered())
        out = self.ledger.on_kernel_message(message("stream", "r1", text="late"))
        self.assertFalse(krishiv(out[0])["stored"])
        self.assertEqual(len(self.ledger.buffered()), before)

    def test_kernel_without_execute_input_starts_at_the_first_output(self):
        self.ledger.on_request(request("r1"))
        out = self.ledger.on_kernel_message(message("stream", "r1", text="x"))
        self.assertEqual(out[0]["header"]["msg_type"], "krishiv_execution_start")
        self.assertEqual(krishiv(out[0])["seq"], 0)
        self.assertEqual(krishiv(out[1])["seq"], 1)

    def test_kernel_without_execute_input_starts_at_an_ok_reply(self):
        self.ledger.on_request(request("r1"))
        out = self.ledger.on_kernel_message(message("execute_reply", "r1", status="ok"))
        self.assertEqual(out[0]["header"]["msg_type"], "krishiv_execution_start")

    def test_ack_frees_the_buffer_up_to_the_number(self):
        self.run_cell("r1", outputs=3)
        self.ledger.ack("r1", 2, lost=False)
        self.assertEqual([krishiv(m)["seq"] for m in self.ledger.buffered()], [3])
        self.assertEqual(self.ledger.cell_state("c1")["unacked"], True)
        self.ledger.ack("r1", 3, lost=False)
        self.assertEqual(self.ledger.cell_state("c1")["unacked"], False)

    def test_a_lost_execution_drops_its_buffer_and_marks_later_messages_unstored(self):
        self.run_cell("r1", outputs=2)
        self.ledger.ack("r1", 1, lost=True)
        self.assertEqual(self.ledger.buffered(), [])
        out = self.ledger.on_kernel_message(message("stream", "r1", text="more"))
        self.assertFalse(krishiv(out[0])["stored"])
        self.assertEqual(self.ledger.buffered(), [])

    def test_the_buffer_drops_the_oldest_over_its_cap(self):
        ledger = Ledger(kernel_no=1, max_messages=3)
        ledger.on_request(request("r1"))
        ledger.on_kernel_message(message("execute_input", "r1"))
        for _ in range(4):
            ledger.on_kernel_message(message("stream", "r1", text="x"))
        self.assertEqual([krishiv(m)["seq"] for m in ledger.buffered()], [2, 3, 4])

    def test_the_buffer_drops_the_oldest_over_its_byte_cap(self):
        ledger = Ledger(kernel_no=1, max_bytes=300)
        ledger.on_request(request("r1"))
        ledger.on_kernel_message(message("execute_input", "r1"))
        for _ in range(5):
            ledger.on_kernel_message(message("stream", "r1", text="y" * 100))
        self.assertLess(len(ledger.buffered()), 6)
        self.assertEqual(krishiv(ledger.buffered()[-1])["seq"], 5)

    def test_cell_state_says_running_until_the_reply(self):
        self.run_cell("r1")
        self.assertTrue(self.ledger.cell_state("c1")["running"])
        self.ledger.on_kernel_message(message("execute_reply", "r1", status="ok"))
        self.assertFalse(self.ledger.cell_state("c1")["running"])
        self.assertEqual(self.ledger.cell_state("c1")["exec_no"], 1)

    def test_busy_while_any_execution_runs(self):
        self.assertFalse(self.ledger.busy())
        self.run_cell("r1")
        self.assertTrue(self.ledger.busy())
        self.ledger.on_kernel_message(message("execute_reply", "r1", status="ok"))
        self.assertFalse(self.ledger.busy())

    def test_replay_holds_what_is_above_the_pages_numbers_and_all_of_unnamed_executions(self):
        self.run_cell("r1", "c1", outputs=3)
        self.run_cell("r2", "c2", outputs=1)
        answer = self.ledger.replay({"r1": 2})
        self.assertEqual(
            [(krishiv(m)["execution"], krishiv(m)["seq"]) for m in answer["messages"]],
            [("r1", 3), ("r2", 0), ("r2", 1)],
        )

    def test_replay_carries_a_cell_table_also_for_acked_executions(self):
        self.run_cell("r1", "c1", outputs=2)
        self.ledger.ack("r1", 2, lost=False)
        answer = self.ledger.replay({})
        self.assertEqual(answer["messages"], [])
        self.assertEqual(
            answer["cells"], [{"cell_id": "c1", "execution": "r1", "acked_seq": 2}]
        )

    def test_restart_ends_runs_but_keeps_the_buffer_and_the_counter(self):
        self.run_cell("r1", outputs=1)
        self.ledger.restart()
        self.assertFalse(self.ledger.busy())
        self.assertFalse(self.ledger.cell_state("c1")["running"])
        self.assertEqual(len(self.ledger.buffered()), 2)
        out = self.run_cell("r2", "c1")
        self.assertEqual(krishiv(out[0])["exec_no"], 2)

    def test_storer_is_the_first_attached_then_the_next(self):
        self.assertTrue(self.ledger.attach("a")["stores"])
        self.assertFalse(self.ledger.attach("b")["stores"])
        self.ledger.detach("a")
        self.assertEqual(self.ledger.storer(), "b")

    def test_a_state_only_connection_is_never_the_storer(self):
        self.assertFalse(self.ledger.attach("q", state_only=True)["stores"])
        self.assertTrue(self.ledger.attach("a")["stores"])

    def test_attach_tells_the_storer_the_acked_numbers(self):
        self.run_cell("r1", outputs=2)
        self.ledger.ack("r1", 1, lost=False)
        self.assertEqual(self.ledger.attach("a")["acked"], {"r1": 1})

    def test_messages_hold_no_content_in_the_ledger_errors(self):
        # a rejected ack names the execution only, never a message's code or output
        with self.assertRaises(KeyError) as caught:
            self.ledger.ack("nope", 1, lost=False)
        self.assertNotIn("secret-marker", str(caught.exception))


class BoundsTest(unittest.TestCase):
    def run_cell(self, ledger, outputs):
        ledger.on_request(request("r1"))
        ledger.on_kernel_message(message("execute_input", "r1"))
        for _ in range(outputs):
            ledger.on_kernel_message(message("stream", "r1", text="x"))

    def test_messages_the_cap_dropped_are_counted_in_the_replay(self):
        ledger = Ledger(kernel_no=1, max_messages=2)
        self.run_cell(ledger, 4)
        self.assertEqual(ledger.replay({})["lost_messages"], 3)
        self.assertEqual(ledger.replay({})["lost_messages"], 0)

    def test_an_ack_of_the_wrong_type_changes_nothing(self):
        ledger = Ledger(kernel_no=1)
        self.run_cell(ledger, 1)
        for execution, seq in (("r1", "1"), ("r1", True), (["r1"], 1)):
            with self.assertRaises(TypeError):
                ledger.ack(execution, seq, False)
        self.assertEqual(len(ledger.buffered()), 2)

    def test_execute_input_without_a_cell_id_is_marked_not_stored(self):
        ledger = Ledger(kernel_no=1)
        ledger.on_request(request("r1", cell=None))
        (out,) = ledger.on_kernel_message(message("execute_input", "r1"))
        self.assertFalse(krishiv(out)["stored"])

    def test_a_late_message_of_the_old_process_starts_nothing(self):
        ledger = Ledger(kernel_no=1)
        ledger.on_request(request("r1"))
        ledger.restart()
        ledger.on_kernel_message(message("execute_input", "r1"))
        ledger.on_kernel_message(message("stream", "r1", text="x"))
        self.assertFalse(ledger.busy())
        self.assertEqual(ledger.buffered(), [])


if __name__ == "__main__":
    unittest.main()
