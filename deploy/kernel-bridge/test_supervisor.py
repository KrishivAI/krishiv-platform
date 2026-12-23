# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Interrupt and restart of the kernel process, with a fake process."""

import signal
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from krishiv_kernel_bridge.bridge import Bridge  # noqa: E402
from krishiv_kernel_bridge.supervisor import Supervisor  # noqa: E402


class FakeProcess:
    def __init__(self, session):
        self.session = session
        self.signals = []
        self.killed = False

    def send_signal(self, sig):
        self.signals.append(sig)

    def kill(self):
        self.killed = True

    def poll(self):
        return -9 if self.killed else None


class SupervisorTest(unittest.TestCase):
    def setUp(self):
        self.started = []

        def spawn(session):
            proc = FakeProcess(session)
            self.started.append(proc)
            return proc

        self.bridge = Bridge(1, lambda m: None, {"id": "s", "endpoint": "e"})
        self.sup = Supervisor(self.bridge, spawn)

    def test_start_spawns_with_the_current_session(self):
        self.sup.start()
        self.assertEqual(self.started[0].session, {"id": "s", "endpoint": "e"})

    def test_interrupt_is_sigint_to_the_kernel_process(self):
        self.sup.start()
        self.sup.interrupt()
        self.assertEqual(self.started[0].signals, [signal.SIGINT])

    def test_interrupt_before_start_is_a_noop(self):
        self.sup.interrupt()

    def test_restart_kills_clears_the_ledger_and_spawns_with_the_changed_session(self):
        self.sup.start()
        self.bridge.control.session = {"id": "s2", "endpoint": "e2"}
        self.sup.restart()
        self.assertTrue(self.started[0].killed)
        self.assertEqual(self.started[1].session, {"id": "s2", "endpoint": "e2"})
        self.assertFalse(self.bridge.ledger.busy())

    def test_a_process_that_ended_on_its_own_is_seen(self):
        self.assertFalse(self.sup.exited())
        self.sup.start()
        self.assertFalse(self.sup.exited())
        self.started[0].killed = True
        self.assertTrue(self.sup.exited())

    def test_a_secret_split_around_a_restart_stays_masked(self):
        self.bridge.register_secret("supersecret")
        sent = []
        self.bridge.attach("relay", type("C", (), {"send": lambda _, m: sent.append(m)})(), "relay")

        def stream(text):
            self.bridge.on_kernel(
                {
                    "header": {"msg_type": "stream"},
                    "parent_header": {"msg_id": "r1"},
                    "content": {"name": "stdout", "text": text},
                }
            )

        self.sup.start()
        stream("key=super")
        self.sup.restart()
        stream("secret\n")  # queued by the old process before it was ended
        text = "".join(m["content"]["text"] for m in sent if m["header"]["msg_type"] == "stream")
        self.assertEqual(text, "key=[REDACTED]\n")

    def test_a_restart_or_stop_is_not_an_exit(self):
        self.sup.start()
        self.sup.restart()
        self.assertFalse(self.sup.exited())
        self.sup.stop()
        self.assertFalse(self.sup.exited())


if __name__ == "__main__":
    unittest.main()
