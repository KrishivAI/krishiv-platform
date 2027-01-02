#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Runs our kernel image (python-image.sh, loaded into Docker) as a notebook session's sandbox runs it: user 10001, no
# capabilities, a read-only root, a home and a /tmp to write to, no network. What must pass:
#   - no set-user-id file, no pip, apt or perl, and no module that loads a GPL library;
#   - Python's compiled files fit this Python, every other standard module loads, and TLS has its root certificates;
#   - the bridge starts the kernel; a cell runs, an interrupt ends a cell, a restart gives a new kernel, and a kernel
#     that dies closes the connection and ends the bridge with an error (python-image-client.py).
# The sandbox agent, which starts the bridge in a real session, is tested by krishiv-platform-sandbox-docker.
# Every container is `--rm`, so nothing stays behind.
# Usage: [RUNTIME=runsc] python-image-test.sh IMAGE
set -euo pipefail

image="${1:?usage: python-image-test.sh IMAGE}"
here=$(cd "$(dirname "$0")" && pwd)
name="krishiv-pyimg-$$"
trap 'docker stop -t 2 "$name" > /dev/null 2>&1 || true' EXIT
fail() { echo "FAIL $*" >&2; exit 1; }
same() { [ "$2" = "$3" ] || fail "$1: expected '$2', got '$3'"; echo "ok   $1"; }
options=(--rm --network none --read-only --user 10001:10001 --cap-drop ALL --security-opt no-new-privileges
  --tmpfs /home:uid=10001,gid=10001,mode=0700 --tmpfs /tmp -e HOME=/home)
[ -z "${RUNTIME:-}" ] || options+=(--runtime "$RUNTIME")

found=$(docker run --rm --network none --user 0 --entrypoint bash "$image" -c '
  find / -xdev \( -type f -perm /6000 -o -path "*/bin/*" \( -name "pip*" -o -name "apt*" -o -name "perl*" \) \
    -o -name "readline.*.so" -o -name "_gdbm.*.so" -o -name "libreadline*" -o -path "*/site-packages/pip" \)')
same "no set-user-id file, pip, apt, perl, readline or gdbm" "" "$found"

docker run -i "${options[@]}" --entrypoint /opt/krishiv/kernel/bin/python "$image" -I - <<'PY' || fail "the standard library"
import importlib, importlib.util, pathlib, ssl, sys, sysconfig, zoneinfo
lib = pathlib.Path(sysconfig.get_path("stdlib"))
compiled = pathlib.Path(importlib.util.cache_from_source(lib / "json/decoder.py")).read_bytes()
assert compiled[:4] == importlib.util.MAGIC_NUMBER, "compiled for another Python"
assert compiled[4] == 1, "the compiled file is not used without its source"
modules = {path.name.split(".")[0] for path in (lib / "lib-dynload").iterdir()}
assert len(modules) > 40, modules
for name in sorted(modules | {"sqlite3", "lzma", "bz2", "ctypes", "uuid", "curses", "decimal", "multiprocessing"}):
    importlib.import_module(name)
assert ssl.create_default_context().cert_store_stats()["x509_ca"] > 50, ssl.get_default_verify_paths()
zoneinfo.ZoneInfo("Asia/Kolkata")
print("ok   Python", sys.version.split()[0], "with", len(modules), "compiled modules, certificates and time zones")
PY

docker run -d --name "$name" "${options[@]}" -e PORT=17424 -e KRISHIV_KERNEL_NO=1 \
  -e KRISHIV_KERNEL_PYTHON=/opt/krishiv/kernel/bin/python --entrypoint /opt/krishiv/bridge/bin/python "$image" \
  -I -m krishiv_kernel_bridge > /dev/null
# The container is gone once it ends, so its exit code and its log are taken from now on.
logs=$(mktemp "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/python-image-test.XXXXXX")
docker logs -f "$name" > "$logs" 2>&1 &
docker wait "$name" > "$logs.code" &
waiting=$!
trap 'docker stop -t 2 "$name" > /dev/null 2>&1 || true; rm -f "$logs" "$logs.code"' EXIT
docker exec -i "$name" /opt/krishiv/bridge/bin/python -I - < "$here/python-image-client.py" \
  || { cat "$logs" >&2; fail "the bridge"; }
wait "$waiting"
same "the bridge ends with an error when its kernel died" 1 "$(cat "$logs.code")"
echo "python image: all checks passed"
