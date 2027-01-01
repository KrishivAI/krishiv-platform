#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Proves that a backup restores on an emptied machine, for the release's `live` job (security-scans.yml), after
# compute-check.sh ran on the same install:
#
#   TOKEN=<personal token> PASSWORD_FILE=<file> restore-check.sh DIR PROJECT INSTALL_SH [WAIT_SECONDS]
#
# DIR is the folder install.sh (INSTALL_SH) installed into, PROJECT its compose project; TOKEN and PASSWORD_FILE are
# what scan-token.sh made. It sets backups up, makes one, then empties the database and everything of the platform's
# own volume but the tables' storage: what is left is the object store with the backup, that storage, and the kit.
# install.sh --reuse makes a new install of it, which a dry run and then the restore put back. Then: the first
# person's password is right again, the token from before is refused, the restored table reads on the default compute
# (compute-check.sh), and the hold ends. A server has no route that makes a volume yet, so no volume's file is read
# here; crates/platformd/tests/restore_files.rs compares those.
#
# Prints a new admin's token and nothing else on stdout, the steps on stderr. It DELETES the install's database: for
# a scan's own, throwaway install only, and it stops before it changes anything when the database of the install in DIR
# does not have the person that scan-token.sh makes.
set -eu

say() { printf 'restore-check: %s\n' "$1" >&2; }
fail() {
  say "$1"
  exit 1
}
[ $# -ge 3 ] && [ $# -le 4 ] || fail 'usage: restore-check.sh DIR PROJECT INSTALL_SH [WAIT_SECONDS]'
dir=$1
project=$2
installer=$3
wait=${4:-300}
token=${TOKEN:?TOKEN is a personal token of the install}
password_file=${PASSWORD_FILE:?PASSWORD_FILE holds the password of the first person}
base=${KRISHIV_SCAN_BASE:-http://127.0.0.1:8470}
here=$(cd "$(dirname "$0")" && pwd)
command -v jq >/dev/null 2>&1 || fail 'jq is required'
[ -x "$dir/krishiv" ] && [ -f "$dir/.install.json" ] || fail "no install in $dir"
[ -r "$installer" ] || fail "cannot read $installer"
# The person's address, as scan-token.sh sets it.
email=release-scan@krishiv.invalid

tmp=$(mktemp -d "${TMPDIR:-/tmp}/krishiv-restore-check.XXXXXX") || fail 'cannot make a temporary folder'
trap 'rm -rf -- "$tmp"' EXIT
umask 077
printf 'Authorization: Bearer %s\n' "$token" >"$tmp/auth.head"
dc() { docker compose --project-directory "$dir" -p "$project" -f "$dir/compose.yml" "$@"; }

# call METHOD PATH [BODY_FILE]: with the token from before the restore; the status in $status, the answer in $tmp/out.
call() {
  if [ $# -ge 3 ]; then
    status=$(curl -sS --connect-timeout 10 --max-time 45 -o "$tmp/out" -w '%{http_code}' -X "$1" \
      -H 'Content-Type: application/json' --data-binary "@$3" "$base$2") || fail "$1 $2 did not answer"
  else
    status=$(curl -sS --connect-timeout 10 --max-time 45 -o "$tmp/out" -w '%{http_code}' -X "$1" \
      -H "@$tmp/auth.head" "$base$2") || fail "$1 $2 did not answer"
  fi
}
want() { [ "$status" = "$1" ] || fail "$2 answered $status: $(head -c 400 "$tmp/out")"; }

# TOKEN only shows that whatever answers at $base knows it. What is emptied below is DIR's, so ask DIR's own database.
scan=$(dc exec -T postgres psql -q -At -v ON_ERROR_STOP=1 -U krishiv -d krishiv \
  -c "SELECT 1 FROM principals WHERE email = '$email' LIMIT 1" </dev/null) || fail "the database of $dir did not answer"
[ "$scan" = 1 ] || fail "the install in $dir is not one that scan-token.sh set up; nothing was changed"

"$dir/krishiv" backup init "$tmp/kit" </dev/null >&2 || fail 'backup init failed'
call POST /api/v1/org/system/backups
want 202 'POST backups'
backup=$(jq -er '.id' "$tmp/out") || fail 'POST backups named no backup'
end=$(($(date +%s) + wait))
while :; do
  call GET /api/v1/org/system/backups
  want 200 'GET backups'
  state=$(id="$backup" jq -r '[.items[] | select(.id == env.id)][0] | if . then .state + " " + (.reason // "") else "missing" end' "$tmp/out")
  case $state in
    complete*) break ;;
    failed*) fail "the backup $state" ;;
  esac
  [ "$(date +%s)" -lt "$end" ] || fail "the backup is not complete after $wait s: $state"
  sleep 2
done
say "backup $backup is complete"

# The machine is emptied: containers, the database, and the authority and every other file of platformd's volume but
# `lake`, which stands for the person's own copy of the tables' storage. In the Postgres image, which has a shell.
dc --profile backup down --remove-orphans >/dev/null 2>&1 || fail 'the install could not be stopped'
# shellcheck disable=SC2016 # the container's shell expands $PGDATA
dc run --rm --no-deps -T --user 0:0 --entrypoint sh -v "${project}_krishiv-platformd:/platformd" postgres -euc '
  [ -d /platformd/lake ] && [ -d /platformd/authority ] && [ -s "$PGDATA/PG_VERSION" ] || exit 1
  find /platformd -mindepth 1 -maxdepth 1 ! -name lake -exec rm -rf {} +
  find "$PGDATA" -mindepth 1 -delete' </dev/null >&2 || fail 'the volumes could not be emptied'
rm -f "$dir/secrets/backup_worker_key" "$dir/secrets/database_backup_url"
# Without the mark, install.sh makes the roles and the installation again, as on a first install.
sed 's/,"init":"done"//' "$dir/.install.json" >"$tmp/marker"
! grep -q '"init"' "$tmp/marker" || fail 'the install marker has another form than expected'
cat "$tmp/marker" >"$dir/.install.json"
sh "$installer" --dir "$dir" --form compose --reuse </dev/null >&2 || fail 'install.sh --reuse failed'
call GET /api/v1/org/workspaces
want 401 'GET workspaces on the emptied install'
say 'the install is new: its database knows nobody'

"$dir/krishiv" restore "$backup" --kit "$tmp/kit" --dry-run </dev/null >&2 || fail 'the dry run failed'
printf '%s\n' "${dir##*/}" | "$dir/krishiv" restore "$backup" --kit "$tmp/kit" >&2 || fail 'the restore failed'

# The person is back with their password; their second step still stands between them and a session.
email="$email" jq -n --rawfile password "$password_file" \
  '{email: env.email, password: ($password | rtrimstr("\n"))}' >"$tmp/password.json"
call POST /api/v1/auth/password "$tmp/password.json"
want 200 'POST auth/password'
state=$(jq -r '.state' "$tmp/out")
[ "$state" = second_step ] || fail "the restored person's password led to $state, not to the second step"
call GET /api/v1/org/workspaces
want 401 'GET workspaces with the token from before the restore'
say 'the person is back, and the token from before is refused'

new=$("$here/scan-token.sh" --recover "$dir" "$project") || fail 'no token of a recovered admin'
TOKEN=$new "$here/compute-check.sh" --restored "$wait" >&2 || fail 'the restored table does not read'
"$dir/krishiv" restore release >&2 || fail 'the hold could not be ended'
say 'restored, read and released'
printf '%s\n' "$new"
