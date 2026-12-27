#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# A token of the first admin of a fresh compose install, for the release's API scan (security-scans.yml `live`):
#
#   scan-token.sh [--recover] DIR [PROJECT]
#
# DIR is the folder install.sh installed into (its compose.yml), PROJECT the compose project (default krishiv).
# The install must be the one install.sh just made: initialised without a link, nobody set up yet. This script
# makes the setup link (`platformd init --print-link`), redeems it for a first person with a random password
# (`POST /api/v1/auth/setup`, an organization admin), enrols a passkey (scan-passkey.py: the restricted session
# becomes a full one) and with that console session makes one personal token (`POST /api/v1/me/tokens`, scope
# `write`). It prints the token's secret and nothing else on stdout; the link,
# the password and the session never leave this process (curl reads them from stdin or files under mktemp), but for
# the files below.
# With PASSWORD_FILE set, the password is also written there (this user only), for restore-check.sh to sign in with.
# With SESSION_FILE set, the console session is written there (this user only) as JSON, for first-query-check.sh.
# With JOB_TOKEN_FILE set, it also makes what a CI client of the job API needs (docs/developers/orchestrators.md):
# the service principal `job-check`, a member of the setup's workspace with the role `admin`; one SQL job
# `job-check` (`SELECT 1` on the default compute); and a service token with scope `run`, limited to that workspace,
# whose secret is written to that file (this user only), and the workspace's id to that name plus `.workspace`.
# job-check.sh runs the job with them. If that part fails, the token is still printed and those files are not left.
# `--recover` is for an install that has people and nobody who can sign in, as after a restore: the link is a recover
# link, and the person one more admin of the organization that is there.
# Exit 1 with one line on stderr when a step fails. For a scan's own install only: never point it at a real one.
set -eu

fail() {
  printf 'scan-token: %s\n' "$1" >&2
  exit 1
}
recover=
if [ "${1:-}" = --recover ]; then
  recover=yes
  shift
fi
[ $# -ge 1 ] && [ $# -le 2 ] || fail 'usage: scan-token.sh [--recover] DIR [PROJECT]'
dir=$1
project=${2:-krishiv}
base=${KRISHIV_SCAN_BASE:-http://127.0.0.1:8470}
[ -f "$dir/compose.yml" ] || fail "no compose.yml in $dir"
command -v jq >/dev/null 2>&1 || fail 'jq is required'
command -v python3 >/dev/null 2>&1 || fail 'python3 is required'
here=$(cd "$(dirname "$0")" && pwd)
# The `krishiv_session` cookie a response set (the last one, should there be two).
session_cookie() { tr -d '\r' <"$1" | sed -n 's/^[Ss]et-[Cc]ookie: \(krishiv_session=[^;]*\).*/\1/p' | tail -n 1; }

tmp=$(mktemp -d "${TMPDIR:-/tmp}/krishiv-scan-token.XXXXXX") || fail 'cannot make a temporary folder'
trap 'rm -rf -- "$tmp"' EXIT
umask 077

# The setup link: `<console>/setup/<code>` on stdout, nothing else (init.rs `--print-link`).
link=$(docker compose --project-directory "$dir" -p "$project" -f "$dir/compose.yml" \
  exec -T platformd platformd init ${recover:+--recover} --print-link </dev/null 2>"$tmp/init.err") \
  || fail "platformd init --print-link failed: $(tail -n 1 "$tmp/init.err")"
code=${link##*/setup/}
origin=${link%%/setup/*}
case $code in '' | *[!A-Za-z0-9_-]*) fail 'init --print-link printed no setup link' ;; esac
case $origin in http://* | https://*) ;; *) fail 'init --print-link printed no setup link' ;; esac

password=$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')
# Through the environment, not argv: `ps` shows every user a process's arguments.
if [ -n "$recover" ]; then
  code="$code" password="$password" jq -n \
    '{code: env.code, password: env.password, name: "Release recovery",
      email: "release-recovery@krishiv.invalid"}' >"$tmp/setup.json"
else
  code="$code" password="$password" jq -n \
    '{code: env.code, password: env.password, name: "Release scan", email: "release-scan@krishiv.invalid",
      organization: "Release scan"}' >"$tmp/setup.json"
fi
[ -z "${PASSWORD_FILE:-}" ] || printf '%s\n' "$password" >"$PASSWORD_FILE"
status=$(curl -sS -o "$tmp/setup.out" -D "$tmp/setup.head" -w '%{http_code}' \
  -H 'Content-Type: application/json' --data-binary "@$tmp/setup.json" "$base/api/v1/auth/setup") \
  || fail 'POST /api/v1/auth/setup did not answer'
[ "$status" = 200 ] || fail "POST /api/v1/auth/setup answered $status: $(jq -r '.error.code? // empty' "$tmp/setup.out" 2>/dev/null)"
# The session cookie is `Secure`: curl would not send it back over http, so it goes by hand.
cookie=$(session_cookie "$tmp/setup.head")
[ -n "$cookie" ] || fail "POST /api/v1/auth/setup set no session (state $(jq -r '.state? // empty' "$tmp/setup.out" 2>/dev/null))"

# Console calls with the session: the session cookie (by hand), the console's Origin and the CSRF header.
console() {
  out=$1
  path=$2
  body=$3
  method=${4:-POST}
  printf 'Cookie: %s\n' "$cookie" >"$tmp/cookie.head"
  curl -sS -X "$method" -o "$tmp/$out" -D "$tmp/$out.head" -w '%{http_code}' -H "@$tmp/cookie.head" -H "Origin: $origin" \
    -H 'X-Krishiv-Csrf: 1' -H 'Content-Type: application/json' --data-binary "$body" "$base$path"
}
answered() { printf '%s answered %s: %s' "$1" "$2" "$(jq -r '.error.code? // empty' "$tmp/$3" 2>/dev/null)"; }

# The session is restricted until a second step is enrolled (section 6a): a passkey, made by scan-passkey.py.
status=$(console begin.json /api/v1/me/credentials/passkey:begin '{}') || fail 'passkey:begin did not answer'
[ "$status" = 200 ] || fail "$(answered passkey:begin "$status" begin.json)"
python3 -I "$here/scan-passkey.py" "$origin" <"$tmp/begin.json" >"$tmp/finish.body" \
  || fail 'scan-passkey.py could not answer the registration'
status=$(console finish.json /api/v1/me/credentials/passkey:finish "@$tmp/finish.body") || fail 'passkey:finish did not answer'
[ "$status" = 201 ] || fail "$(answered passkey:finish "$status" finish.json)"
cookie=$(session_cookie "$tmp/finish.json.head")
[ -n "$cookie" ] || fail 'passkey:finish set no full session'

status=$(console token.json /api/v1/me/tokens '{"name":"release-scan","scope":"write"}') \
  || fail 'POST /api/v1/me/tokens did not answer'
[ "$status" = 201 ] || fail "$(answered 'POST /api/v1/me/tokens' "$status" token.json)"
secret=$(jq -er '.secret' "$tmp/token.json") || fail 'POST /api/v1/me/tokens gave no secret'
if [ -n "${SESSION_FILE:-}" ]; then
  # Through the environment, as the password above.
  value="${cookie#krishiv_session=}" origin="$origin" jq -n '{origin: env.origin, cookie: env.value}' >"$SESSION_FILE" \
    || fail 'cannot write SESSION_FILE'
fi

# made WANT WHAT FILE PATH BODY [METHOD]: a console call that must answer WANT.
made() {
  expected=$1
  what=$2
  shift 2
  status=$(console "$@") || fail "$what did not answer"
  [ "$status" = "$expected" ] || fail "$(answered "$what" "$status" "$1")"
}
# job_setup: a subshell, so a `fail` in it ends the job's setup only and the admin token is still printed.
job_setup() (
  printf 'Authorization: Bearer %s\n' "$secret" >"$tmp/bearer.head"
  status=$(curl -sS -o "$tmp/ws.json" -w '%{http_code}' -H "@$tmp/bearer.head" "$base/api/v1/org/workspaces") \
    || fail 'GET workspaces did not answer'
  [ "$status" = 200 ] || fail "$(answered 'GET workspaces' "$status" ws.json)"
  ws=$(jq -er '.items[0].id' "$tmp/ws.json") || fail 'no workspace after setup'
  made 201 'POST service-principals' sp.json /api/v1/org/service-principals '{"name":"job-check"}'
  sp=$(jq -er '.id' "$tmp/sp.json") || fail 'POST service-principals gave no id'
  made 201 'POST members' member.json "/api/v1/w/$ws/members" "$(sp="$sp" jq -n '{principal: env.sp}')"
  made 200 'PUT role-bindings' roles.json "/api/v1/w/$ws/role-bindings/$sp" '{"roles":["admin"]}' PUT
  made 201 'POST jobs' job.json "/api/v1/w/$ws/jobs" \
    '{"name":"job-check","definition":{"compute":"shared:default","tasks":[{"key":"one","kind":"sql","statements":["SELECT 1"]}]}}'
  made 201 'POST service-principals tokens' sp-token.json "/api/v1/org/service-principals/$sp/tokens" \
    "$(ws="$ws" jq -n '{name: "job-check", scope: "run", workspaces: [env.ws]}')"
  jq -er '.secret' "$tmp/sp-token.json" >"$JOB_TOKEN_FILE" || fail 'the service token has no secret'
  printf '%s\n' "$ws" >"$JOB_TOKEN_FILE.workspace"
)
if [ -n "${JOB_TOKEN_FILE:-}" ]; then
  job_setup || {
    rm -f -- "$JOB_TOKEN_FILE" "$JOB_TOKEN_FILE.workspace"
    printf 'scan-token: the job-check setup failed; job-check.sh has no token\n' >&2
  }
fi
printf '%s\n' "$secret"
