#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Tests artifact-digests.sh: a match passes; a changed, a missing, an extra file and an empty list refuse.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
s="$here/artifact-digests.sh"
t="$(mktemp -d)"; trap 'rm -rf "$t"' EXIT
mkdir "$t/d"; printf a > "$t/d/a.tar.gz"; printf b > "$t/d/b file.json"
exp="$("$s" emit "$t/d")"
"$s" verify "$t/d" "$exp" > /dev/null || { echo "FAIL: a match was refused"; exit 1; }
refuses() { if "$s" verify "$t/d" "$exp" > /dev/null 2>&1; then echo "FAIL: $1 was accepted"; exit 1; fi; }
printf x >> "$t/d/a.tar.gz"; refuses "a changed file"; printf a > "$t/d/a.tar.gz"
mv "$t/d/b file.json" "$t/b"; refuses "a missing file"; mv "$t/b" "$t/d/b file.json"
printf c > "$t/d/c"; refuses "an extra file"; rm "$t/d/c"
mkdir "$t/d/sub"; refuses "a folder"; rmdir "$t/d/sub"
ln -s a.tar.gz "$t/d/link"; refuses "a link"; rm "$t/d/link"
if "$s" verify "$t/d" "" > /dev/null 2>&1; then echo "FAIL: an empty list was accepted"; exit 1; fi
"$s" verify "$t/d" "$exp" > /dev/null
echo "artifact-digests: ok"
