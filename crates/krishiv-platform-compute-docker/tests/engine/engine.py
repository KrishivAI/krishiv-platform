# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""Stands in for `krishiv server` in the docker backend's tests.

It takes the backend's command line, reads the TLS key from the mounted identity directory (so a member that cannot
read it fails), listens on the Spark Connect port, and answers every connection to the admin port with its host
name, which the backend sets to the member id. With `--conf test.replaceGroups=true` it replaces its resource-group
file as the engine does, then takes the write permission off the directory. SIGTERM ends it, unless `--conf test.ignoreTerm=true` is given
(so the backend's SIGKILL path runs); SIGHUP (trust rotation) rereads the key and writes it to /tmp/sighup, so a
test sees that the signal passed the container's init and that the file was the new one.
"""

import os
import signal
import socket
import sys

args = sys.argv[1:]
if not args or args[0] != "server":
    sys.exit(2)
admin = int(args[args.index("--port") + 1])
connect = int(args[args.index("--connect-port") + 1])
key = next(a.split("=", 1)[1] for a in args if a.startswith("krishiv.server.tls.keyFile="))
with open(key, encoding="utf-8") as f:
    f.read()

if "test.replaceGroups=true" in args:
    groups = next(a.split("=", 1)[1] for a in args if a.startswith("krishiv.workload.resourceGroups.file="))
    with open(groups + ".new", "w", encoding="utf-8") as f:
        f.write('{"replaced": true}')
    os.replace(groups + ".new", groups)
    os.chmod(os.path.dirname(groups), 0o500)


def reread(*_: object) -> None:
    with open(key, encoding="utf-8") as f, open("/tmp/sighup.new", "w", encoding="utf-8") as out:
        out.write(f.read())
    os.replace("/tmp/sighup.new", "/tmp/sighup")


if "test.ignoreTerm=true" in args:
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
else:
    signal.signal(signal.SIGTERM, lambda *_: os._exit(0))
signal.signal(signal.SIGHUP, reread)


def listen(port: int) -> socket.socket:
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("0.0.0.0", port))
    s.listen()
    return s


spark_connect = listen(connect)
server = listen(admin)
name = socket.gethostname().encode()
while True:
    conn, _ = server.accept()
    conn.sendall(name)
    conn.close()
