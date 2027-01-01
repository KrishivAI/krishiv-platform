# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The busy report over a real pipe."""

import os
import subprocess
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from krishiv_kernel_bridge.busy import reporter  # noqa: E402


class ReporterTest(unittest.TestCase):
    def setUp(self):
        self.read, self.stdin = os.pipe()
        self.addCleanup(os.close, self.stdin)

    def test_each_state_is_one_byte(self):
        self.addCleanup(os.close, self.read)
        report = reporter(self.stdin)
        report(True)
        report(False)
        self.assertEqual(os.read(self.read, 10), b"10")

    def test_a_child_does_not_get_the_pipe(self):
        self.addCleanup(os.close, self.read)
        report = reporter(self.stdin)
        child = "import os, sys; sys.exit(os.read(int(sys.argv[1]), 1) != b'')"
        command = [sys.executable, "-I", "-c", child, str(self.stdin)]
        subprocess.run(command, check=True, pass_fds=[self.stdin])
        listing = """
import os
for name in os.listdir("/proc/self/fd"):
    try:
        print(os.readlink(f"/proc/self/fd/{name}"))
    except OSError:
        pass
"""
        held = f"pipe:[{os.fstat(self.read).st_ino}]"
        shown = subprocess.run(
            [sys.executable, "-I", "-c", listing],
            check=True,
            capture_output=True,
            text=True,
            close_fds=False,
        ).stdout
        self.assertNotIn(held, shown)
        report(True)
        self.assertEqual(os.read(self.read, 10), b"1")

    def test_an_agent_that_is_gone_breaks_nothing(self):
        report = reporter(self.stdin)
        os.close(self.read)
        report(True)

    def test_without_a_pipe_nothing_is_reported(self):
        self.addCleanup(os.close, self.read)
        null = os.open(os.devnull, os.O_RDONLY)
        self.addCleanup(os.close, null)
        self.assertIsNone(reporter(null))


if __name__ == "__main__":
    unittest.main()
