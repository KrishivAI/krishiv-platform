# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Secrets masked in everything that leaves the kernel."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from krishiv_kernel_bridge.masking import Masker  # noqa: E402

SECRET = "s3cr3t-value-123"


def stream(text, name="stdout", parent="r1"):
    return {"header": {"msg_type": "stream"}, "parent_header": {"msg_id": parent}, "content": {"name": name, "text": text}}


class MaskerTest(unittest.TestCase):
    def setUp(self):
        self.m = Masker()
        self.m.register(SECRET)

    def test_a_value_under_eight_characters_is_not_registered(self):
        m = Masker()
        self.assertFalse(m.register("short"))
        self.assertEqual(m.text("short"), "short")

    def test_text_is_masked(self):
        self.assertEqual(self.m.text(f"a {SECRET} b"), "a [REDACTED] b")

    def test_a_secret_split_over_two_writes_is_caught(self):
        first = self.m.message(stream(SECRET[:6]))
        second = self.m.message(stream(SECRET[6:] + "\n"))
        joined = "".join(x["content"]["text"] for x in first + second)
        self.assertEqual(joined, "[REDACTED]\n")

    def test_held_tail_is_released_when_the_execution_ends(self):
        out = self.m.message(stream("abc"))
        out += self.m.flush("r1")
        self.assertEqual("".join(x["content"]["text"] for x in out), "abc")

    def test_stdout_and_stderr_are_held_apart(self):
        out = self.m.message(stream(SECRET[:6], "stdout")) + self.m.message(stream(SECRET[6:], "stderr"))
        joined = "".join(x["content"]["text"] for x in out + self.m.flush("r1"))
        self.assertIn(SECRET[:6], joined)

    def test_execute_result_and_display_text_parts_are_masked(self):
        for kind in ("execute_result", "display_data"):
            msg = {"header": {"msg_type": kind}, "parent_header": {}, "content": {"data": {"text/plain": SECRET, "text/html": f"<b>{SECRET}</b>"}}}
            out = self.m.message(msg)[0]
            self.assertEqual(out["content"]["data"], {"text/plain": "[REDACTED]", "text/html": "<b>[REDACTED]</b>"})

    def test_error_traceback_is_masked(self):
        msg = {"header": {"msg_type": "error"}, "parent_header": {}, "content": {"evalue": SECRET, "traceback": [f"x {SECRET}"]}}
        out = self.m.message(msg)[0]
        self.assertEqual(out["content"], {"evalue": "[REDACTED]", "traceback": ["x [REDACTED]"]})

    def test_replies_on_shell_and_control_are_masked_throughout(self):
        for kind in ("inspect_reply", "complete_reply", "history_reply", "debug_reply", "execute_reply"):
            msg = {"header": {"msg_type": kind}, "parent_header": {}, "content": {"user_expressions": {"a": {"data": {"text/plain": SECRET}}}, "matches": [SECRET]}}
            out = self.m.message(msg)[0]
            self.assertNotIn(SECRET, repr(out))

    def test_the_input_message_is_not_changed(self):
        msg = stream(f"x{SECRET}\n")
        self.m.message(msg)
        self.assertIn(SECRET, msg["content"]["text"])


if __name__ == "__main__":
    unittest.main()
