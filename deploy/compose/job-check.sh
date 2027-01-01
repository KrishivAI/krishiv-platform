#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Proves the job API's run, poll and cancel contract as an orchestrator's client uses it
# (docs/developers/orchestrators.md), against the job `job-check` that scan-token.sh makes with JOB_TOKEN_FILE:
#
#   TOKEN=<service token> WORKSPACE=<workspace id> job-check.sh [WAIT_SECONDS]
#
# The token has scope `run` and is limited to that workspace (it cannot list workspaces, so the id is given). Starts a run, sends the same request again with the same
# Idempotency-Key and wants the same run, polls until the run is over and wants the state in EXPECT (default
# `succeeded`; `failed` for an install whose engine cannot run SQL tasks, older than 0.4.0), cancels the run that is
# over and wants it unchanged, then starts a second run and cancels it at once. One line per step; exit 1 with one
# line on stderr at the first that fails. The token goes to curl from a file, never argv.
set -eu

fail() {
  printf 'job-check: %s\n' "$1" >&2
  exit 1
}
token=${TOKEN:?TOKEN is a service token of the install}
ws=${WORKSPACE:?WORKSPACE is the id of the workspace the token is limited to}
expect=${EXPECT:-succeeded}
wait=${1:-300}
base=${KRISHIV_SCAN_BASE:-http://127.0.0.1:8470}
command -v jq >/dev/null 2>&1 || fail 'jq is required'
tmp=$(mktemp -d "${TMPDIR:-/tmp}/krishiv-job-check.XXXXXX") || fail 'cannot make a temporary folder'
trap 'rm -rf -- "$tmp"' EXIT
umask 077
printf 'Authorization: Bearer %s\n' "$token" >"$tmp/auth.head"

# call WANT METHOD PATH [KEY]: the answer in $tmp/out. With KEY, sends it as Idempotency-Key with an empty run body.
call() {
  want=$1
  method=$2
  path=$3
  if [ $# -ge 4 ]; then
    status=$(curl -sS --connect-timeout 10 --max-time 45 -o "$tmp/out" -w '%{http_code}' -X "$method" \
      -H "@$tmp/auth.head" -H "Idempotency-Key: $4" -H 'Content-Type: application/json' --data-binary '{}' \
      "$base$path") || fail "$method $path did not answer"
  else
    status=$(curl -sS --connect-timeout 10 --max-time 45 -o "$tmp/out" -w '%{http_code}' -X "$method" \
      -H "@$tmp/auth.head" "$base$path") || fail "$method $path did not answer"
  fi
  [ "$status" = "$want" ] || fail "$method $path answered $status: $(head -c 400 "$tmp/out")"
}
# follow RUN: polls until `ended_at` is set, as a client must (a later release can add states); the state in $state.
follow() {
  end=$(($(date +%s) + wait))
  while :; do
    call 200 GET "/api/v1/w/$ws/runs/$1"
    state=$(jq -r '.state' "$tmp/out")
    [ -z "$(jq -r '.ended_at // empty' "$tmp/out")" ] || break
    [ "$(date +%s)" -lt "$end" ] || fail "run $1 is still $state after $wait s: $(jq -r '.wait_reason // empty' "$tmp/out")"
    sleep 2
  done
}

key=job-check-$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')
call 202 POST "/api/v1/w/$ws/jobs/job-check:run" "$key-1"
run=$(jq -er '.id' "$tmp/out") || fail 'the run has no id'
call 202 POST "/api/v1/w/$ws/jobs/job-check:run" "$key-1"
[ "$(jq -r '.id' "$tmp/out")" = "$run" ] || fail 'the same Idempotency-Key started a second run'
echo "job-check: started run $run, once"

follow "$run"
[ "$state" = "$expect" ] || fail "run $run ended $state, not $expect: $(head -c 600 "$tmp/out")"
echo "job-check: the run ended $state"
# A run expected to fail must fail for that reason and no other.
if [ "$expect" = failed ]; then
  call 200 GET "/api/v1/w/$ws/runs/$run/tasks"
  jq -e 'any(.items[]; .error_class == "KRISHIV_COMPUTE_ENGINE_NOT_READ_ONLY")' "$tmp/out" >/dev/null \
    || fail "run $run failed, but not because the engine cannot run SQL tasks: $(head -c 600 "$tmp/out")"
  echo 'job-check: it failed because the engine cannot run SQL tasks'
fi

call 200 POST "/api/v1/w/$ws/runs/$run:cancel"
call 200 GET "/api/v1/w/$ws/runs/$run"
[ "$(jq -r '.state' "$tmp/out")" = "$state" ] || fail "cancel changed a run that was over: $(jq -r '.state' "$tmp/out")"
echo 'job-check: cancelling a run that is over changes nothing'

call 202 POST "/api/v1/w/$ws/jobs/job-check:run" "$key-2"
second=$(jq -er '.id' "$tmp/out") || fail 'the second run has no id'
[ "$second" != "$run" ] || fail 'a new Idempotency-Key gave the first run'
call 200 POST "/api/v1/w/$ws/runs/$second:cancel"
follow "$second"
# The run may have ended before the cancel arrived.
case $state in cancelled | "$expect") ;; *) fail "the cancelled run $second ended $state" ;; esac
echo "job-check: a second run, cancelled at once, ended $state"
