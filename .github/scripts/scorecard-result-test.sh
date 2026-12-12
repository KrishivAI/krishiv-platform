#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Tests scorecard-result.sh: a result with checks passes; missing, empty, malformed and check-less results fail.
set -euo pipefail
s="$(cd "$(dirname "$0")" && pwd)/scorecard-result.sh"
t="$(mktemp -d)"; trap 'rm -rf "$t"' EXIT
echo '{"score":7,"checks":[{"name":"A","score":9},{"name":"B","score":-1},{"name":"C","score":null}]}' > "$t/ok.json"
[ "$("$s" "$t/ok.json")" = 2 ] || { echo "FAIL: json count"; exit 1; }
echo '{"runs":[{"tool":{"driver":{"rules":[{"id":"x"}]}}}]}' > "$t/ok.sarif"
[ "$("$s" "$t/ok.sarif")" = 1 ] || { echo "FAIL: sarif count"; exit 1; }
: > "$t/empty.json"; echo '{"checks":[]}' > "$t/none.json"; echo 'not json' > "$t/bad.json"
echo '{"runs":[{"tool":{"driver":{"rules":[]}}}]}' > "$t/none.sarif"
for f in "$t/missing.json" "$t/empty.json" "$t/none.json" "$t/bad.json" "$t/none.sarif" "$t/x.txt"; do
  touch "$t/x.txt"
  if "$s" "$f" > /dev/null 2>&1; then echo "FAIL: $f was accepted"; exit 1; fi
done
echo "scorecard-result: ok"
