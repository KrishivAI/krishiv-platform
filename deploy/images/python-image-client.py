# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""A notebook page's part of python-image-test.sh: runs inside the kernel image's container, on the bridge's Python.

It opens the bridge's `/channels`, runs cells, interrupts one, restarts the kernel and at last ends the kernel process
from a cell. It prints one `ok` line for each check, and stops with a message at the first that fails.
"""

import json
import os
import sys
import time
import uuid

from websockets.exceptions import ConnectionClosed
from websockets.sync.client import connect

#: Seconds for one answer; a kernel that starts on a busy machine is the slowest.
PATIENCE = 90
KERNEL_GONE = 4410


def check(what, good, seen=None):
    if not good:
        sys.exit(f"FAIL {what}: {seen!r}")
    print(f"ok   {what}", flush=True)


def opened():
    """The connection, once the bridge listens: it does when the kernel has answered."""
    end = time.monotonic() + PATIENCE
    while True:
        try:
            return connect(f"ws://127.0.0.1:{os.environ['PORT']}/channels", max_size=None)
        except OSError:
            if time.monotonic() > end:
                sys.exit("FAIL the bridge does not listen")
            time.sleep(0.2)


class Page:
    def __init__(self, ws):
        self._ws = ws

    def read(self):
        return json.loads(self._ws.recv(timeout=PATIENCE))

    def ask(self, kind, channel="shell", **content):
        header = {"msg_type": kind, "msg_id": uuid.uuid4().hex, "session": "test", "username": "", "version": "5.3"}
        self._ws.send(
            json.dumps({"channel": channel, "header": header, "parent_header": {}, "metadata": {}, "content": content})
        )
        return header["msg_id"]

    def execute(self, code):
        return self.ask(
            "execute_request", code=code, silent=False, store_history=True, allow_stdin=False, stop_on_error=True
        )

    def result(self, request, reply="execute_reply", on_text=None):
        """The text the request printed, and its reply's content. A cell is over with its reply and the idle state."""
        text, answer, idle = "", None, reply != "execute_reply"
        while answer is None or not idle:
            message = self.read()
            if message.get("parent_header", {}).get("msg_id") != request:
                continue
            kind, content = message["header"]["msg_type"], message["content"]
            if kind == "stream":
                text += content["text"]
                if on_text is not None:
                    on_text()
                    on_text = None
            elif kind == reply:
                answer = content
            elif kind == "status":
                idle = idle or content["execution_state"] == "idle"
        return text, answer

    def run(self, code):
        return self.result(self.execute(code))


def main():
    with opened() as ws:
        page = Page(ws)
        first = page.read()
        check("the bridge greets a connection", first["header"]["msg_type"] == "krishiv_attached", first)

        text, answer = page.run("x = 41\nprint(x + 1)")
        check("a cell runs", (text, answer["status"]) == ("42\n", "ok"), (text, answer))
        text, _ = page.run("import sys; print(sys.executable, sys.prefix)")
        check("cells run in their own environment", text == "/opt/krishiv/kernel/bin/python /opt/krishiv/kernel\n", text)
        text, _ = page.run(
            "import importlib.util as u\n"
            "print([m for m in ('websockets', 'krishiv_kernel_bridge', 'debugpy', 'pip') if u.find_spec(m)])"
        )
        check("nothing of the bridge, no debugger and no pip in it", text == "[]\n", text)
        text, _ = page.run("import os; print(os.getuid(), open(os.path.expanduser('~/f'), 'w').write('abc'))")
        check("user 10001 with a home to write to", text == "10001 3\n", text)
        text, _ = page.run("!echo one two | awk '{print $2}'")
        check("a shell line", text.replace("\r", "") == "two\n", text)

        # Interrupted once it has printed, so it is surely running.
        request = page.execute("import time\nprint('go', flush=True)\ntime.sleep(600)")
        stop = []
        _, answer = page.result(request, on_text=lambda: stop.append(page.ask("interrupt_request", channel="control")))
        check("an interrupt ends a cell", bool(stop) and answer.get("ename") == "KeyboardInterrupt", answer)
        text, _ = page.run("print(x)")
        check("its variables are still there", text == "41\n", text)

        _, answer = page.result(page.ask("shutdown_request", channel="control", restart=True), reply="shutdown_reply")
        check("a restart is answered", answer["status"] == "ok", answer)
        text, answer = page.run("print('x' in globals())")
        check("the new kernel runs a cell and has no old variable", text == "False\n", (text, answer))

        page.execute("import os; os._exit(1)")
        try:
            while True:
                page.read()
        except ConnectionClosed as closed:
            code = closed.rcvd.code if closed.rcvd else None
        check("a kernel that dies closes the connection with 4410", code == KERNEL_GONE, code)


if __name__ == "__main__":
    main()
