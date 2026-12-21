# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Interrupt and restart of the kernel process; how a process is started is the caller's (`spawn`)."""

import signal


class Supervisor:
    """Owns the one kernel process of a bridge."""

    def __init__(self, bridge, spawn):
        self._bridge = bridge
        self._spawn = spawn
        self._process = None

    def start(self):
        """Starts the kernel process with the session the bridge holds now."""
        self._process = self._spawn(self._bridge.session)

    def exited(self):
        """Whether the process ended without the bridge ending it."""
        return self._process is not None and self._process.poll() is not None

    def interrupt(self):
        """`SIGINT` to the kernel process; nothing when none runs."""
        if self._process is not None:
            self._process.send_signal(signal.SIGINT)

    def stop(self):
        """Ends the process, for the bridge's own end."""
        if self._process is not None:
            self._process.kill()
            self._process = None

    def restart(self):
        """Ends the process, drops what the ledger ran, and starts a new one on the (possibly changed) session."""
        if self._process is not None:
            self._process.kill()
        self._bridge.ledger.restart()
        self.start()
