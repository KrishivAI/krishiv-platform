#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Proves that a fresh install runs a query on its own default compute (journey J6), for the release's `live` job
# (security-scans.yml): the install is what install.sh made from the rendered bundle, with no setting by hand.
#
#   TOKEN=<personal token> compute-check.sh [--restored] [WAIT_SECONDS]
#
# With the token scan-token.sh printed: finds the setup's workspace, waits for its `default` compute to run, installs
# the sample data, then runs `SELECT count(*) FROM samples.tpch.nation` on that compute and wants 25, and `SELECT *
# FROM samples.tpch.customer LIMIT 10` and wants 10 rows. One line per step; exit 1 with one line on stderr at the
# first that fails. `--restored`: the install was put back from a backup (restore-check.sh), so its compute is stopped
# and is started here, and the sample data must be there already. The token goes to curl from a file, never argv.
set -eu

fail() {
  printf 'compute-check: %s\n' "$1" >&2
  exit 1
}
token=${TOKEN:?TOKEN is a personal token of the install}
restored=
if [ "${1:-}" = --restored ]; then
  restored=yes
  shift
fi
wait=${1:-180}
base=${KRISHIV_SCAN_BASE:-http://127.0.0.1:8470}
command -v jq >/dev/null 2>&1 || fail 'jq is required'
tmp=$(mktemp -d "${TMPDIR:-/tmp}/krishiv-compute-check.XXXXXX") || fail 'cannot make a temporary folder'
trap 'rm -rf -- "$tmp"' EXIT
umask 077
printf 'Authorization: Bearer %s\n' "$token" >"$tmp/auth.head"

# call METHOD PATH [BODY]: the status in $status, the answer in $tmp/out. An answer has 45 s, more than the 30 s the
# statement below may wait for its result, so a server that never ends one cannot hold the check past its limits.
call() {
  if [ $# -ge 3 ]; then
    status=$(curl -sS --connect-timeout 10 --max-time 45 -o "$tmp/out" -w '%{http_code}' -X "$1" \
      -H "@$tmp/auth.head" -H 'Content-Type: application/json' --data-binary "$3" "$base$2") \
      || fail "$1 $2 did not answer"
  else
    status=$(curl -sS --connect-timeout 10 --max-time 45 -o "$tmp/out" -w '%{http_code}' -X "$1" \
      -H "@$tmp/auth.head" "$base$2") \
      || fail "$1 $2 did not answer"
  fi
}
want() { [ "$status" = "$1" ] || fail "$2 answered $status: $(head -c 400 "$tmp/out")"; }

call GET /api/v1/org/workspaces
want 200 'GET workspaces'
ws=$(jq -er '.items[0].id' "$tmp/out") || fail "no workspace after setup: $(head -c 400 "$tmp/out")"

if [ -n "$restored" ]; then
  call GET "/api/v1/w/$ws/computes"
  want 200 'GET computes'
  compute=$(jq -er '[.items[] | select(.name == "default")][0].id' "$tmp/out") || fail 'the default compute was not restored'
  call POST "/api/v1/w/$ws/computes/$compute:start"
  want 202 'POST computes:start'
fi
end=$(($(date +%s) + wait))
while :; do
  call GET "/api/v1/w/$ws/computes"
  want 200 'GET computes'
  state=$(jq -r '[.items[] | select(.name == "default")][0] | if . then .state + (.last_failure // {} | " " + (.reason // "") + " " + (.message // "")) else "missing" end' "$tmp/out")
  case $state in running*) break ;; esac
  [ "$(date +%s)" -lt "$end" ] || fail "the default compute is not running after $wait s: $state"
  sleep 2
done
echo 'compute-check: the default compute runs'

if [ -z "$restored" ]; then
  call POST "/api/v1/w/$ws/samples:install"
  want 202 'POST samples:install'
  op=$(jq -er '.id' "$tmp/out") || fail 'samples:install named no operation'
  end=$(($(date +%s) + wait))
  while :; do
    call GET "/api/v1/w/$ws/operations/$op"
    want 200 'GET operation'
    state=$(jq -r '.state' "$tmp/out")
    case $state in
      succeeded) break ;;
      failed | cancelled) fail "the samples install $state: $(jq -c '.error' "$tmp/out")" ;;
    esac
    [ "$(date +%s)" -lt "$end" ] || fail "the samples install is still $state after $wait s"
    sleep 2
  done
  echo 'compute-check: the sample data is installed'
fi

# run_sql TEXT: runs the statement on the default compute and leaves its first result page in $tmp/out.
run_sql() {
  call POST "/api/v1/w/$ws/statements" "$(jq -cn --arg t "$1" '{text: $t, compute: "default", wait_timeout: 30}')"
  want 200 'POST statements'
  id=$(jq -er '.id' "$tmp/out") || fail 'the statement has no id'
  end=$(($(date +%s) + wait))
  while :; do
    state=$(jq -r '.state' "$tmp/out")
    case $state in pending | running) ;; *) break ;; esac
    [ "$(date +%s)" -lt "$end" ] || fail "$1 is still $state after $wait s"
    sleep 2
    call GET "/api/v1/w/$ws/statements/$id"
    want 200 'GET statement'
  done
  [ "$state" = succeeded ] || fail "$1 $state: $(jq -c '.error' "$tmp/out")"
  call GET "/api/v1/w/$ws/statements/$id/result"
  want 200 'GET result'
}
run_sql 'SELECT count(*) FROM samples.tpch.nation'
rows=$(jq -c '.rows' "$tmp/out")
[ "$(printf '%s' "$rows" | tr -cd '0-9\n')" = 25 ] || fail "count(*) FROM samples.tpch.nation answered $rows, not 25"
echo 'compute-check: SELECT count(*) FROM samples.tpch.nation = 25 on the default compute'
# The first query many people type: every column of a table.
run_sql 'SELECT * FROM samples.tpch.customer LIMIT 10'
n=$(jq -r '.rows | length' "$tmp/out")
[ "$n" = 10 ] || fail "SELECT * FROM samples.tpch.customer LIMIT 10 answered $n rows, not 10"
echo 'compute-check: SELECT * FROM samples.tpch.customer LIMIT 10 = 10 rows on the default compute'
