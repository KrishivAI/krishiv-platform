# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Replaces registered secret values with `[REDACTED]` in everything that leaves the kernel.

A value shorter than `MIN_LENGTH` is not registered (it would mask ordinary text). A changed form of a value
(reversed, encoded) is not caught.
"""

import copy

MIN_LENGTH = 8
REDACTED = "[REDACTED]"
_REPLIES = {"execute_reply", "inspect_reply", "complete_reply", "history_reply", "debug_reply"}


class Masker:
    """The registered values of one kernel, and the held tails of its streams."""

    def __init__(self):
        self._values = []
        self._held = {}

    def register(self, value):
        """Registers a value; false when it is too short to register."""
        if not isinstance(value, str) or len(value) < MIN_LENGTH:
            return False
        if value not in self._values:
            self._values.append(value)
            self._values.sort(key=len, reverse=True)
        return True

    def text(self, text):
        for value in self._values:
            text = text.replace(value, REDACTED)
        return text

    def _walk(self, node):
        if isinstance(node, str):
            return self.text(node)
        if isinstance(node, list):
            return [self._walk(x) for x in node]
        if isinstance(node, dict):
            return {k: self._walk(v) for k, v in node.items()}
        return node

    def message(self, msg):
        """The messages to send for one the kernel produced (a stream may send nothing yet, or more than one)."""
        kind = msg["header"]["msg_type"]
        if kind == "stream":
            return self._stream(msg)
        if kind in ("execute_result", "display_data", "update_display_data", "error") or kind in _REPLIES:
            out = copy.deepcopy(msg)
            out["content"] = self._walk(out.get("content", {}))
            return [out]
        return [msg]

    def _stream(self, msg):
        parent = msg.get("parent_header", {}).get("msg_id")
        name = msg["content"]["name"]
        key = (parent, name)
        joined = self._held.get(key, "") + msg["content"]["text"]
        masked = self.text(joined)
        keep = max((len(v) for v in self._values), default=0) - 1
        tail = ""
        # Hold back a tail that could be the start of a value; whole values were already replaced.
        if keep > 0:
            for size in range(min(keep, len(masked)), 0, -1):
                if any(v.startswith(masked[-size:]) for v in self._values):
                    tail = masked[-size:]
                    break
        self._held[key] = tail
        emit = masked[: len(masked) - len(tail)]
        if not emit:
            return []
        out = copy.deepcopy(msg)
        out["content"]["text"] = emit
        return [out]

    def flush(self, parent):
        """Sends what was held for an execution that ended."""
        out = []
        for (p, name), tail in list(self._held.items()):
            if p == parent:
                del self._held[(p, name)]
                if tail:
                    out.append({"header": {"msg_type": "stream"}, "parent_header": {"msg_id": parent}, "metadata": {}, "content": {"name": name, "text": tail}})
        return out
