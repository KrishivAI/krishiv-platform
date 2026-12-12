#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# TA5.2: two builds of one commit give an identical output, the fallback page and csp-script-hashes.json (what
# platformd reads) included. The two builds run in git worktrees at two different paths, so output that depends
# on the checkout's path fails too. It builds the committed HEAD: commit first when running it locally.
set -euo pipefail
console="$(cd "$(dirname "$0")/.." && pwd)"
repo="$(git -C "$console" rev-parse --show-toplevel)"
rel="${console#"$repo"/}"
if [[ -n "$(git -C "$repo" status --porcelain -- ui)" ]]; then
  echo "warning: ui/ has uncommitted changes; this compares builds of HEAD" >&2
fi
# Beside the repository, on its disk: pnpm keeps one store per disk, and --offline needs the warm one.
tmp="$(mktemp -d "$(dirname "$repo")/.ui-repro.XXXXXX")"
cleanup() {
  for side in first second-copy; do git -C "$repo" worktree remove --force "$tmp/$side" >/dev/null 2>&1 || true; done
  rm -rf "$tmp"
}
trap cleanup EXIT
for side in first second-copy; do
  git -C "$repo" worktree add --detach "$tmp/$side" HEAD >/dev/null 2>&1
  if ! (cd "$tmp/$side/ui" && pnpm install --frozen-lockfile --offline && cd "$tmp/$side/$rel" && pnpm build) >"$tmp/$side.log" 2>&1; then
    echo "the $side build failed:" >&2
    tail -30 "$tmp/$side.log" >&2
    exit 1
  fi
done
a="$tmp/first/$rel/build"
b="$tmp/second-copy/$rel/build"
for f in fallback.html csp-script-hashes.json; do
  cmp -s "$a/$f" "$b/$f" || { echo "$f differs between two builds" >&2; diff "$a/$f" "$b/$f" >&2 || true; exit 1; }
done
if ! diff -r "$a" "$b" >/dev/null; then
  echo "the build trees differ:" >&2
  diff -rq "$a" "$b" >&2 || true
  exit 1
fi
echo "reproducible: two builds at two paths give an identical tree"
