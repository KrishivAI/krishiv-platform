# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Routes frames between the relay, pages and the kernel; the transports (WebSocket, ZeroMQ) are the caller's.

A frame from a connection goes to `on_frame`; a message of the kernel goes to `on_kernel`. The ledger marks what the
kernel sends, and every attached connection gets the marked message. A message of the bridge's own (`krishiv_*`) is
answered here and never reaches the kernel.
"""

import uuid

from .control import Control, Refused
from .ledger import Ledger
from .masking import Masker

REFUSED = 4400
KERNEL_GONE = 4410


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
        #: The kernel process's `Supervisor`; set by the entry point, which makes it with this bridge.
        self.supervisor = None

    @property
    def session(self):
        return self.control.session

    def attach(self, name, connection, role, state_only=False):
        """Attaches a connection (`role` is `relay` or `page`) and tells it whether it stores."""
        self._connections[name] = (connection, role)
        status = self.ledger.attach(name, state_only=state_only)
        connection.send(_message("krishiv_attached", status))
        return status

    def detach(self, name):
        """Drops a connection; a connection that becomes the storing one by this is told."""
        self._connections.pop(name, None)
        before = self.ledger.storer()
        self.ledger.detach(name)
        storer = self.ledger.storer()
        if storer != before and storer in self._connections:
            self._connections[storer][0].send(_message("krishiv_attached", self.ledger.status(storer)))

    def attached(self):
        """Whether any connection is attached."""
        return bool(self._connections)

    def gone(self):
        """The kernel process is gone: closes every connection with 4410."""
        for connection, _ in list(self._connections.values()):
            connection.close(KERNEL_GONE)

    def on_frame(self, name, msg):
        """A frame a connection sent."""
        entry = self._connections.get(name)
        if entry is None:
            return
        connection, role = entry
        if msg["header"]["msg_type"] == "krishiv_ack" and self.ledger.storer() != name:
            connection.close(REFUSED)
            return
        if Control.owns(msg):
            try:
                answer = self.control.handle(msg, from_page=role == "page")
            except Refused:
                connection.close(REFUSED)
                return
            if answer is not None:
                connection.send(answer)
            return
        if msg["header"]["msg_type"] in ("interrupt_request", "shutdown_request"):
            connection.send(self._process(msg))
            self._report()
            return
        if msg["header"]["msg_type"] == "execute_request":
            self.ledger.on_request(msg)
        self._to_kernel(msg)
        self._report()

    def _process(self, msg):
        """Interrupt and restart act on the kernel process and never reach the kernel.

        A shutdown without restart is answered with an error: a kernel is stopped through the platform's API.
        """
        status = "ok"
        if msg["header"]["msg_type"] == "interrupt_request":
            self.supervisor.interrupt()
        elif msg.get("content", {}).get("restart"):
            self.supervisor.restart()
        else:
            status = "error"
        reply = msg["header"]["msg_type"].replace("_request", "_reply")
        return _message(reply, {"status": status}, parent=msg["header"], channel="control")

    def on_kernel(self, msg):
        """A message of the kernel: marked by the ledger, then sent to every connection."""
        kind = msg["header"]["msg_type"]
        outgoing = []
        if kind == "status" and msg.get("content", {}).get("execution_state") == "idle":
            # Only `idle` says that no more output follows: the held stream tail is sent before it.
            outgoing += self.masker.flush(msg.get("parent_header", {}).get("msg_id"))
        outgoing += self.masker.message(msg)
        for item in outgoing:
            for out in self.ledger.on_kernel_message(item):
                for connection, _ in list(self._connections.values()):
                    connection.send(out)
        self._report()

    def restarted(self):
        """The kernel process was ended for a restart: the old executions end.

        Held stream tails stay held: output of the old process may still be queued, and it must join its tail to
        be masked. A tail no `idle` follows is never sent.
        """
        self.ledger.restart()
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


def _message(kind, content, parent=None, channel="shell"):
    """A message the bridge itself makes."""
    return {
        "header": {"msg_type": kind, "msg_id": uuid.uuid4().hex},
        "parent_header": parent or {},
        "metadata": {},
        "content": content,
        "channel": channel,
    }
