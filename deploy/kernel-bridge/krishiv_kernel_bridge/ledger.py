# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The bridge's ledger: which executions start, how their messages are numbered, and which wait to be stored.

The ledger touches no socket and no clock, so each rule has a test of its own. It holds
a kernel's messages only in the buffer, which is bounded, and it names no content in an error.

An execution starts at the kernel's `execute_input` for a request, never at `status: busy`; a kernel that sends none
starts it at the first output or an `execute_reply` of status `ok` or `error`, and the ledger then makes a
`krishiv_execution_start` of its own. A request with `silent: true`, or without a valid cell id, never starts: all it
prints is forwarded with `stored: false`.
"""

import copy
import json
import re
from collections import deque

CELL_ID = re.compile(r"[A-Za-z0-9_-]{1,64}")
OUTPUTS = frozenset({"stream", "display_data", "execute_result", "error", "update_display_data"})


class _Execution:
    __slots__ = ("cell_id", "exec_no", "seq", "acked", "lost", "running")

    def __init__(self, cell_id, exec_no):
        self.cell_id = cell_id
        self.exec_no = exec_no
        self.seq = 0
        self.acked = None
        self.lost = False
        self.running = True


class Ledger:
    """One kernel's executions, numbers and unstored messages."""

    def __init__(self, kernel_no, max_bytes=64 * 1024 * 1024, max_messages=10_000):
        self.kernel_no = kernel_no
        self._max_bytes = max_bytes
        self._max_messages = max_messages
        self._requests = {}
        self._executions = {}
        self._latest = {}
        self._exec_no = 0
        self._buffer = deque()
        self._bytes = 0
        self._connections = []
        self._storer = None
        #: Unstored messages the cap dropped since the last replay answer.
        self.dropped = 0

    def on_request(self, request):
        """Notes an `execute_request` on its way to the kernel."""
        cell = request.get("metadata", {}).get("cellId")
        valid = isinstance(cell, str) and CELL_ID.fullmatch(cell) is not None
        silent = bool(request.get("content", {}).get("silent"))
        self._requests[request["header"]["msg_id"]] = {
            "cell": cell if valid and not silent else None,
            "started": False,
        }

    def on_kernel_message(self, msg):
        """The messages to forward to the pages for one the kernel sent: the message, marked, after any start of its own."""
        kind = msg["header"]["msg_type"]
        request = self._requests.get(msg.get("parent_header", {}).get("msg_id"))
        if request is None:
            return [msg]
        parent = msg["parent_header"]["msg_id"]
        out = []
        if kind == "execute_input":
            if request["cell"] is not None and not request["started"]:
                out.append(self._start(parent, request, msg))
                return out
            if request["cell"] is None:
                out.append(self._mark(msg, parent, None, None, False))
                return out
        elif kind in OUTPUTS:
            if request["cell"] is not None and not request["started"]:
                out.append(self._start(parent, request, None))
            out.append(self._output(parent, request, msg))
            return out
        elif kind == "execute_reply":
            ok = msg.get("content", {}).get("status") in ("ok", "error")
            if ok and request["cell"] is not None and not request["started"]:
                out.append(self._start(parent, request, None))
            self._end(parent)
        elif kind == "status" and msg.get("content", {}).get("execution_state") == "idle":
            self._end(parent)
        out.append(msg)
        return out

    def _mark(self, msg, parent, execution, seq, stored):
        marked = copy.copy(msg)
        marked["metadata"] = dict(msg.get("metadata", {}))
        marked["metadata"]["krishiv"] = {
            "execution": parent,
            "kernel_no": self.kernel_no,
            "exec_no": execution.exec_no if execution else None,
            "cell_id": execution.cell_id if execution else None,
            "seq": seq,
            "stored": stored,
        }
        return marked

    def _start(self, parent, request, msg):
        self._exec_no += 1
        execution = _Execution(request["cell"], self._exec_no)
        self._executions[parent] = execution
        self._latest[request["cell"]] = parent
        request["started"] = True
        if msg is None:
            msg = {
                "header": {"msg_type": "krishiv_execution_start", "msg_id": f"start-{parent}"},
                "parent_header": {"msg_id": parent},
                "metadata": {},
                "content": {},
            }
        marked = self._mark(msg, parent, execution, 0, True)
        self._store(marked)
        return marked

    def _output(self, parent, request, msg):
        execution = self._executions.get(parent)
        if (
            execution is None
            or execution.lost
            or self._latest.get(execution.cell_id) != parent
        ):
            return self._mark(msg, parent, execution, None, False)
        execution.seq += 1
        marked = self._mark(msg, parent, execution, execution.seq, True)
        self._store(marked)
        return marked

    def _end(self, parent):
        execution = self._executions.get(parent)
        if execution is not None:
            execution.running = False

    def _store(self, marked):
        self._buffer.append(marked)
        self._bytes += _size(marked)
        while len(self._buffer) > 1 and (
            len(self._buffer) > self._max_messages or self._bytes > self._max_bytes
        ):
            self._bytes -= _size(self._buffer.popleft())
            self.dropped += 1

    def buffered(self):
        """The messages not yet acked as stored, oldest first."""
        return list(self._buffer)

    def ack(self, execution, seq, lost):
        """The storing connection's ack: stored up to `seq`; `lost` when the execution lost its object."""
        if not isinstance(execution, str) or type(seq) is not int:
            raise TypeError("an ack is an execution id and a number")
        held = self._executions.get(execution)
        if held is None:
            raise KeyError("an ack names an execution this kernel never started")
        held.acked = seq if held.acked is None else max(held.acked, seq)
        if lost:
            held.lost = True
        kept = deque()
        self._bytes = 0
        for msg in self._buffer:
            mark = msg["metadata"]["krishiv"]
            if mark["execution"] == execution and (lost or mark["seq"] <= seq):
                continue
            kept.append(msg)
            self._bytes += _size(msg)
        self._buffer = kept

    def cell_state(self, cell_id):
        """A cell's latest started execution, or `None`; whether it runs and whether messages of it wait."""
        parent = self._latest.get(cell_id)
        if parent is None:
            return None
        execution = self._executions[parent]
        unacked = any(m["metadata"]["krishiv"]["execution"] == parent for m in self._buffer)
        return {
            "cell_id": cell_id,
            "execution": parent,
            "exec_no": execution.exec_no,
            "running": execution.running,
            "unacked": unacked,
        }

    def busy(self):
        """Whether an execution runs: what the bridge reports to the sandbox."""
        return any(e.running for e in self._executions.values())

    def restart(self):
        """The kernel process was restarted: every execution of the old one has ended; the buffer and counter stay.

        A request noted before this never starts afterwards: a late message of the old process is not stored as
        a new execution.
        """
        for execution in self._executions.values():
            execution.running = False
        for request in self._requests.values():
            if not request["started"]:
                request["cell"] = None

    def replay(self, known):
        """What a page that read objects up to `known` (`{execution: seq}`) lacks, and the cell table."""
        messages = [
            m
            for m in self._buffer
            if m["metadata"]["krishiv"]["seq"] > known.get(m["metadata"]["krishiv"]["execution"], -1)
        ]
        cells = [
            {
                "cell_id": cell,
                "execution": parent,
                "acked_seq": self._executions[parent].acked,
            }
            for cell, parent in self._latest.items()
        ]
        dropped, self.dropped = self.dropped, 0
        return {"messages": messages, "cells": cells, "lost_messages": dropped}

    def attach(self, connection, state_only=False):
        """A connection attached; whether it stores and, if so, the acked number of each execution."""
        if not state_only:
            self._connections.append(connection)
            if self._storer is None:
                self._storer = connection
        return self.status(connection)

    def status(self, connection):
        """Whether an attached connection stores and, if so, the acked number of each execution."""
        stores = self._storer == connection
        acked = (
            {p: e.acked for p, e in self._executions.items() if e.acked is not None}
            if stores
            else {}
        )
        return {"stores": stores, "acked": acked}

    def detach(self, connection):
        """A connection dropped; the next attached one stores."""
        if connection in self._connections:
            self._connections.remove(connection)
        if self._storer == connection:
            self._storer = self._connections[0] if self._connections else None

    def storer(self):
        """The storing connection, or `None`."""
        return self._storer


def _size(msg):
    return len(json.dumps(msg, separators=(",", ":")))
