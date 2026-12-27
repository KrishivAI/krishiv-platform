#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for pr-policy-result.sh with a stub `gh` that answers from files (and a `sleep` that does not wait). CI runs it
# in the policy job.
set -euo pipefail
script=$(git rev-parse --show-toplevel)/.github/scripts/pr-policy-result.sh
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
fails=0
mkdir "$dir/bin"

# gh api [--paginate] PATH --jq FILTER: each page file of PATH through the filter. checks/<name>/<sha>.<read>.<page>
# is one read; the last read there is repeats. Without --paginate only the first page comes back, as from GitHub.
cat >"$dir/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
shift
all=no
if [ "$1" = --paginate ]; then all=yes; shift; fi
path=$1 filter=$3
case "$path" in
  */check-runs\?*)
    sha=${path#*/commits/} sha=${sha%%/*} name=${path#*check_name=} name=${name%%&*}
    at="$DATA/checks/$name/$sha"
    n=$(($(cat "$at.reads" 2>/dev/null || echo 0) + 1))
    mkdir -p "$DATA/checks/$name" && echo "$n" >"$at.reads"
    while [ "$n" -gt 1 ] && [ ! -e "$at.$n.1" ]; do n=$((n - 1)); done
    if [ ! -e "$at.$n.1" ]; then echo '{"check_runs":[]}' | jq -r "$filter"; exit; fi
    if grep -qx error "$at.$n.1"; then exit 1; fi
    if [ "$all" = yes ]; then cat "$at.$n".*; else cat "$at.$n.1"; fi | jq -r "$filter"
    ;;
  */compare/main...*) jq -r "$filter" "$DATA/compare" ;;
  */pulls/*) jq -r "$filter" "$DATA/pull-${path##*/}" ;;
  *) echo "unexpected request $path" >&2; exit 1 ;;
esac
STUB
printf '#!/bin/sh\nexit 0\n' >"$dir/bin/sleep"
chmod +x "$dir/bin/gh" "$dir/bin/sleep"
export PATH="$dir/bin:$PATH" DATA="$dir/data" REPO=o/r

sha() { printf '%040d' "$1"; }
fresh() { rm -rf "$DATA" && mkdir -p "$DATA/checks/pr-policy" "$DATA/checks/security-review"; }
# run ID STATE [APP]: one check run; a STATE that is no conclusion is a status.
run() {
  jq -nc --argjson id "$1" --arg s "$2" --arg app "${3:-github-actions}" '
    ($s | IN("queued", "in_progress")) as $live
    | {id: $id, app: {slug: $app}, status: (if $live then $s else "completed" end), conclusion: (if $live then null else $s end)}'
}
# checks NAME PR READ PAGE RUN...
checks() {
  local file
  file="$DATA/checks/$1/$(sha "$2").$3.$4"
  shift 4
  printf '%s\n' "$@" | jq -sc '{check_runs: .}' >"$file"
}
pull() { jq -nc --arg sha "$(sha "$1")" --arg l "${2:-other}" '{head: {sha: $sha}, labels: [{name: $l}]}' >"$DATA/pull-$1"; }
group() { printf '%s\n' "$@" | jq -R '{commit: {message: (. + "\n\nbody (#999)")}}' | jq -sc '{commits: .}' >"$DATA/compare"; }

# expect LABEL pass|fail EVENT [TEXT]: the exit status, and TEXT in the output.
expect() {
  local got=pass out
  out=$(HEAD_SHA=$(sha 1) GROUP_SHA=$(sha 9) BASE_REF=refs/heads/main \
    GROUP_REF="${REF:-refs/heads/gh-readonly-queue/main/pr-1-$(sha 0)}" "$script" "$3" 2>&1) || got=fail
  if [ "$got" != "$2" ] || [[ "$out" != *"${4:-}"* ]]; then
    echo "FAIL $1: want $2 with '${4:-}', got $got:"
    tail -n 3 <<<"$out"
    fails=$((fails + 1))
  fi
}

# One pull request.
fresh; checks pr-policy 1 1 1 "$(run 5 success)"
expect "green" pass pull_request
fresh; checks pr-policy 1 1 1 "$(run 5 success)" "$(run 6 failure)"
expect "a newer red run counts" fail pull_request "re-run the failed jobs"
fresh; checks pr-policy 1 1 1 "$(run 6 success)" "$(run 5 failure)"
expect "an older red run does not" pass pull_request
fresh; checks pr-policy 1 1 1 "$(run 5 success)"; checks pr-policy 1 1 2 "$(run 200 failure)"
expect "the newest run is on the second page" fail pull_request "did not pass (failure)"
fresh; checks pr-policy 1 1 1 "$(run 5 failure)" "$(run 6 success another-app)"
expect "another app's check run does not count" fail pull_request
fresh; checks pr-policy 1 1 1 "$(run 5 skipped)"
expect "skipped is not passed" fail pull_request
fresh; checks pr-policy 1 1 1 "$(run 5 cancelled)"; checks pr-policy 1 2 1 "$(run 5 cancelled)" "$(run 6 in_progress)"
checks pr-policy 1 3 1 "$(run 5 cancelled)" "$(run 6 success)"
expect "waits for the run that replaces a cancelled one" pass pull_request
fresh; checks pr-policy 1 1 1 "$(run 5 cancelled)"
expect "a cancelled run nobody replaces" fail pull_request "no finished pr-policy run (cancelled)"
fresh
expect "no run at all" fail pull_request "no finished pr-policy run (none)"
fresh; echo error >"$DATA/checks/pr-policy/$(sha 1).1.1"; checks pr-policy 1 2 1 "$(run 5 success)"
expect "a failed request is read again" pass pull_request "pr-policy is unknown"

# The merge queue.
two() { fresh; group "one (#1)" "two (#7) (#2)"; pull 1; pull 2; checks pr-policy 1 1 1 "$(run 5 success)"; checks pr-policy 2 1 1 "$(run 6 success)"; }
two
expect "every pull request is green" pass merge_group
two; checks pr-policy 2 1 1 "$(run 6 success)" "$(run 7 failure)"
expect "a title edited after the gate was green" fail merge_group "#2: pr-policy did not pass"
two; pull 2 release
expect "release without a review run" fail merge_group "no finished security-review run"
two; pull 2 release; checks security-review 2 1 1 "$(run 8 skipped)"
expect "release added after the gate was green" fail merge_group "convert the pull request to draft"
two; pull 2 release; checks security-review 2 1 1 "$(run 8 skipped)" "$(run 9 success)"
expect "release with a passed review" pass merge_group
two; group "one (#1)" "two"
expect "a commit without a number" fail merge_group "names no pull request: two"
two; group "two (#2)"
expect "the group's own pull request is missing" fail merge_group "do not include #1"
two; echo '{"commits":[]}' >"$DATA/compare"
expect "no commits" fail merge_group
two; rm "$DATA/compare"
expect "the group cannot be read" fail merge_group
two; rm "$DATA/pull-2"
expect "a pull request cannot be read" fail merge_group
two; REF=refs/heads/other
expect "not a queue branch" fail merge_group "names no pull request"
unset REF
expect "no event" fail ""

if [ "$fails" -ne 0 ]; then
  echo "$fails case(s) failed"
  exit 1
fi
echo "pr-policy-result cases passed"
