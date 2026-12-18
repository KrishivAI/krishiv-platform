#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Checks a sample bundle (build.sh's output) before it ships: SHA256SUMS and NOTICE are regular files at its top;
# every SHA256SUMS line is `<sha256>  <relative name>` (no absolute name, no `.` or `..` part, no name twice) and its
# file matches; every regular file other than those two top-level files is listed; nothing in it is a symlink, a
# device, a socket or a pipe. Folders are not compared: platformd-image.sh copies only the listed files and the two
# top-level ones, so an unlisted folder never ships. Used by platformd-image.sh and the release dry run
# (.github/scripts/sample-bundle.sh).
#
#   deploy/samples/check.sh DIR
#
# Exit codes: 0 a bundle, 1 not one (the reason on stderr), 64 usage.
set -euo pipefail

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
  echo 'usage: deploy/samples/check.sh DIR' >&2
  exit 64
fi
dir=$1
fail() { echo "sample bundle $dir: $*" >&2; exit 1; }

[ -d "$dir" ] && [ ! -L "$dir" ] || fail "not a folder"
cd "$dir"
for f in SHA256SUMS NOTICE; do
  [ -f "$f" ] && [ ! -L "$f" ] || fail "no $f (a regular file at the top)"
done
odd=$(find . ! -type d ! -type f | head -n 3)
[ -z "$odd" ] || fail "holds a symlink or a special file: $(echo "$odd" | tr '\n' ' ')"
[ -s SHA256SUMS ] || fail "SHA256SUMS is empty"
if grep -qvE '^[0-9a-f]{64}  [A-Za-z0-9_.-]+(/[A-Za-z0-9_.-]+)*$' SHA256SUMS; then
  fail "a SHA256SUMS line is not <sha256>  <relative name>"
fi
if grep -qE '(^|/)\.\.?(/|$)' <<<"$(cut -c67- SHA256SUMS)"; then
  fail "a SHA256SUMS name has a . or .. part"
fi
listed=$(cut -c67- SHA256SUMS | sort)
[ "$listed" = "$(echo "$listed" | sort -u)" ] || fail "SHA256SUMS names a file twice"
sha256sum --check --quiet --strict SHA256SUMS >/dev/null 2>&1 || fail "a file does not match SHA256SUMS"
present=$(find . -type f ! -path ./SHA256SUMS ! -path ./NOTICE | sed 's|^\./||' | sort)
[ "$listed" = "$present" ] || fail "holds files SHA256SUMS does not list"
