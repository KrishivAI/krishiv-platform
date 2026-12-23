# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The bridge's own messages, never forwarded to the kernel.

From the relay: `krishiv_ack` (the storing connection's, `{execution, seq, lost}`) and `krishiv_cell_state`
(`{cells: [id, ...]}`). From a page, through the relay, only `krishiv_replay_request` (`{known: {execution: seq}}`) and
`krishiv_session_changed` (`{id, endpoint}`): a page that sent an ack could make the bridge drop output nobody stored.
A refusal names no part of the message's content.

The relay forwards a page's frames on its own connections, so the bridge cannot tell them from the relay's: the
relay must not forward a page's `krishiv_ack` or `krishiv_cell_state`. The bridge takes an ack only from the
storing connection.
"""

from .ledger import Ledger

PAGE_MAY_SEND = frozenset({"krishiv_replay_request", "krishiv_session_changed"})
ANSWERS = frozenset({"krishiv_replay_request", "krishiv_cell_state", "krishiv_ack", "krishiv_session_changed"})


class Refused(Exception):
    """A message of ours that is not allowed or not well formed; the connection is closed with 4400."""


class Control:
    """Answers the bridge's own messages from a ledger and holds the Connect session the kernel is given."""

    def __init__(self, ledger: Ledger, session):
        self.ledger = ledger
        self.session = session

    @staticmethod
    def owns(msg):
        return msg["header"]["msg_type"].startswith("krishiv_")

    def handle(self, msg, from_page=False):
        """The answer to send back, or `None`."""
        kind = msg["header"]["msg_type"]
        content = msg.get("content", {})
        if kind not in ANSWERS or (from_page and kind not in PAGE_MAY_SEND):
            raise Refused("a message the bridge does not take from this connection")
        try:
            if kind == "krishiv_replay_request":
                known = content["known"]
                if not isinstance(known, dict):
                    raise TypeError
                return _reply("krishiv_replay_reply", self.ledger.replay(known))
            if kind == "krishiv_cell_state":
                cells = content["cells"]
                return _reply(
                    "krishiv_cell_state_reply",
                    {"cells": {cell: self.ledger.cell_state(cell) for cell in cells}},
                )
            if kind == "krishiv_ack":
                self.ledger.ack(content["execution"], content["seq"], bool(content["lost"]))
                return None
            self.session = {"id": content["id"], "endpoint": content["endpoint"]}
            return None
        except (KeyError, TypeError):
            raise Refused("a message of ours that is not well formed") from None


def _reply(kind, content):
    return {"header": {"msg_type": kind, "msg_id": f"{kind}-reply"}, "metadata": {}, "content": content}
