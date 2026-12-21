# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Routes frames between the relay, pages and the kernel; the transports (WebSocket, ZeroMQ) are the caller's.

A frame from a connection goes to `on_frame`; a message of the kernel goes to `on_kernel`. The ledger marks what the
kernel sends, and every attached connection gets the marked message. A message of the bridge's own (`krishiv_*`) is
answered here and never reaches the kernel.
"""

from .control import Control, Refused
from .ledger import Ledger
from .masking import Masker

REFUSED = 4400


class Bridge:
    """One kernel's bridge."""

    def __init__(self, kernel_no, to_kernel, session, report_busy=None):
        self.ledger = Ledger(kernel_no)
        self.control = Control(self.ledger, session)
        self.masker = Masker()
        self._to_kernel = to_kernel
        self._connections = {}
        self._report_busy = report_busy
        self._reported = False

    @property
    def session(self):
        return self.control.session

    def attach(self, name, connection, role, state_only=False):
        """Attaches a connection (`role` is `relay` or `page`); what the ledger says of it."""
        self._connections[name] = (connection, role)
        return self.ledger.attach(name, state_only=state_only)

    def detach(self, name):
        self._connections.pop(name, None)
        self.ledger.detach(name)

    def on_frame(self, name, msg):
        """A frame a connection sent."""
        entry = self._connections.get(name)
        if entry is None:
            return
        connection, role = entry
        if Control.owns(msg):
            try:
                answer = self.control.handle(msg, from_page=role == "page")
            except Refused:
                connection.close(REFUSED)
                return
            if answer is not None:
                connection.send(answer)
            return
        if msg["header"]["msg_type"] == "execute_request":
            self.ledger.on_request(msg)
        self._to_kernel(msg)
        self._report()

    def on_kernel(self, msg):
        """A message of the kernel: marked by the ledger, then sent to every connection."""
        kind = msg["header"]["msg_type"]
        outgoing = []
        if kind in ("execute_reply", "status"):
            # The execution is over: a held stream tail is sent before the message that ends it.
            outgoing += self.masker.flush(msg.get("parent_header", {}).get("msg_id"))
        outgoing += self.masker.message(msg)
        for item in outgoing:
            for out in self.ledger.on_kernel_message(item):
                for connection, _ in list(self._connections.values()):
                    connection.send(out)
        self._report()

    def register_secret(self, value):
        """A value fetched through `krishiv.secrets`: masked from now on in everything the kernel sends."""
        return self.masker.register(value)

    def _report(self):
        """Tells `krishiv-sandboxd` the busy state when it changed (the state only, no content)."""
        busy = self.ledger.busy()
        if self._report_busy is not None and busy != self._reported:
            self._reported = busy
            self._report_busy(busy)
