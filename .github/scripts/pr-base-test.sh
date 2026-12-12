#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Cases for pr-base.sh in a scratch repository: the base of a merge like refs/pull/<n>/merge is its first parent,
# not an older base commit, and a HEAD that is not that merge is refused. CI runs it in the policy job.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
script="$root/.github/scripts/pr-base.sh"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
fails=0

export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
git init -q -b main "$dir/repo"
cd "$dir/repo"
git config user.name nobody
git config user.email nobody@example.com
commit() { echo "$1" >"$1" && git add "$1" && git commit -q -m "$1" && git rev-parse HEAD; }

old_base=$(commit base-1)
git checkout -q -b pr
head=$(commit pr-1)
git checkout -q main
new_base=$(commit base-2) # the base gained a commit after the PR's event payload was made
git merge -q --no-ff --no-edit pr
merge=$(git rev-parse HEAD)

# check LABEL WANT HEAD_ARG: WANT is the printed base, or `fail`.
check() {
  local label=$1 want=$2 got
  if got=$("$script" "$3" 2>/dev/null); then :; else got=fail; fi
  if [ "$got" != "$want" ]; then
    echo "FAIL $label: want $want, got $got"
    fails=$((fails + 1))
  fi
}

check "merge onto the newer base" "$new_base" "$head"
[ "$new_base" != "$old_base" ] || { echo "FAIL setup: the bases are one commit"; fails=$((fails + 1)); }
check "second parent is not the PR head" fail "$old_base"
git checkout -q --detach "$new_base"
check "HEAD is not a merge" fail "$head"
git checkout -q --detach "$merge"
check "no argument" fail ""

# The diff from the merge's first parent lists only the PR's file; from the stale base it also lists base-2.
files=$(git diff --name-only "$("$script" "$head")...HEAD")
[ "$files" = pr-1 ] || { echo "FAIL diff from the first parent: $files"; fails=$((fails + 1)); }

if [ "$fails" -ne 0 ]; then
  echo "pr-base-test: $fails case(s) failed"
  exit 1
fi
echo "pr-base-test: all cases pass"
