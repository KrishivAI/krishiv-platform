# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The bridge's report to `krishiv-sandboxd`: whether a cell runs, so that a long one is not stopped as idle."""

import os
import stat


def reporter(stdin=0):
    """Takes the pipe at `stdin` for the reports and returns `report(busy)`, or `None` when there is no pipe.

    `/dev/null` takes the pipe's place, and no child inherits the pipe: what the bridge starts later, the kernel
    included, does not get it. The report holds off neither a stop nor the sandbox's time limit.
    """
    if not stat.S_ISFIFO(os.fstat(stdin).st_mode):
        return None
    pipe = os.dup(stdin)
    null = os.open(os.devnull, os.O_RDONLY)
    os.dup2(null, stdin)
    os.close(null)

    def report(busy):
        try:
            os.write(pipe, b"1" if busy else b"0")
        except OSError:
            # The agent is gone, and the sandbox ends with it.
            pass

    return report
