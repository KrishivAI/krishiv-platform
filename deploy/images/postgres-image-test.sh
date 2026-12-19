#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Runs our postgres image (postgres-image.sh, loaded into Docker) the ways an install runs it, beside the official image
# it is made from. What must pass:
#   - started as root with a password file only root may read (the compose form), the server runs as user 999 with no
#     capabilities, and the password is asked for;
#   - started as user 999 with a read-only root and no capabilities (the Kubernetes form), a new database comes up;
#   - a volume the official image wrote starts as it is: same rows, same text order, same collation version;
#   - every extension the official image can create, this one can;
#   - no set-user-id file, no gosu, no perl and no private key.
# Every container is `--rm` with unnamed volumes, so nothing stays behind.
# Usage: postgres-image-test.sh IMAGE
set -euo pipefail

image="${1:?usage: postgres-image-test.sh IMAGE}"
base=$(sed -n 's/^base //p' "$(dirname "$0")/postgres-packages.txt")
run="krishiv-pgimg-$$"
started=()
stop_all() { for c in "${started[@]}"; do docker stop -t 5 "$c" > /dev/null 2>&1 || true; done; }
trap stop_all EXIT
fail() { echo "FAIL $*" >&2; exit 1; }
start() { # NAME docker-run options and command
  local name="$run-$1"; shift
  docker run -d --rm --name "$name" "$@" > /dev/null
  started+=("$name")
}
ready() { # NAME: over TCP, which the entrypoint's set-up server does not listen on
  for _ in $(seq 1 90); do
    if docker exec "$run-$1" pg_isready -q -h 127.0.0.1 -U postgres 2>/dev/null; then return; fi
    sleep 1
  done
  docker logs "$run-$1" >&2 || true
  fail "$1: the server did not start"
}
sql() { docker exec -i "$run-$1" psql -XqAt -v ON_ERROR_STOP=1 -U postgres -c "$2"; }
same() { [ "$2" = "$3" ] || fail "$1: expected '$2', got '$3'"; echo "ok   $1"; }

# Files.
found=$(docker run --rm --entrypoint bash "$image" -c '
  find / -xdev \( -type f -perm /6000 -o -name gosu -o -name "perl*" -path "*/bin/*" -o -name "*.key" -o -name "ssl-cert*" \) 2>/dev/null')
same "no set-user-id file, gosu, perl or key" "" "$found"

# The compose form: the secret is mounted 0600 and owned by root, inside a container that starts as root.
start root --entrypoint bash -e POSTGRES_PASSWORD_FILE=/tmp/pw "$image" \
  -c 'umask 077; echo secret > /tmp/pw; exec docker-entrypoint.sh postgres'
ready root
same "started as root: user and capabilities" "999 999 0000000000000000 0000000000000000" "$(docker exec "$run-root" bash -c '
  while read -r k v _; do case "$k" in Uid:|Gid:|CapEff:|CapPrm:) printf "%s " "$v" ;; esac; done < /proc/1/status' | sed 's/ $//')"
same "started as root: the server's home" HOME=/var/lib/postgresql "$(docker exec -u 999 "$run-root" bash -c \
  'while read -rd "" v; do case "$v" in HOME=*) echo "$v" ;; esac; done < /proc/1/environ')"
# Not over 127.0.0.1, which pg_hba.conf trusts.
login() { # PASSWORD
  docker exec -e PGPASSWORD="$1" "$run-root" bash -c \
    'read -r ip _ < <(getent hosts "$HOSTNAME"); psql -XqAt -h "$ip" -U postgres -c "SELECT 1"' 2>&1 || true
}
same "the password file's password" 1 "$(login secret)"
[[ "$(login wrong)" == *"password authentication failed"* ]] || fail "a wrong password was not refused"
echo "ok   a wrong password is refused"
same "no JIT" f "$(sql root 'SELECT pg_jit_available()')"

# The Kubernetes form.
start k8s --user 999:999 --read-only --cap-drop ALL --security-opt no-new-privileges \
  --tmpfs /tmp --tmpfs /run/postgresql:uid=999,gid=999 -e POSTGRES_PASSWORD=x "$image"
ready k8s
same "started as 999, read-only, no capabilities" 999 "$(docker exec "$run-k8s" id -u)"

# A volume of the official image.
start holder -v /var/lib/postgresql/data --entrypoint sleep "$base" infinity
start old --volumes-from "$run-holder" -e POSTGRES_PASSWORD=x "$base"
ready old
sql old "CREATE TABLE t (id int PRIMARY KEY, name text NOT NULL);
  INSERT INTO t SELECT i, chr(65 + i % 58) || md5(i::text) || chr(224 + i % 24) FROM generate_series(1, 50000) i;
  CREATE INDEX t_name ON t (name); CHECKPOINT;"
probe="SET enable_seqscan = off; SELECT count(*), md5(string_agg(name, ',' ORDER BY name)) FROM t;
  SELECT datcollversion, pg_database_collation_actual_version(oid) FROM pg_database WHERE datname = 'postgres';"
before=$(sql old "$probe")
extensions() {
  local e
  for e in $(sql "$1" 'SELECT name FROM pg_available_extensions ORDER BY name'); do
    if sql "$1" "BEGIN; CREATE EXTENSION IF NOT EXISTS \"$e\" CASCADE; ROLLBACK;" > /dev/null 2>&1; then echo "$e"; fi
  done
}
had=$(extensions old)
[ "$(wc -l <<<"$had")" -ge 30 ] || fail "the official image created only: $had"
docker stop "$run-old" > /dev/null
start new --volumes-from "$run-holder" "$image"
ready new
same "a volume of the official image: rows, order, collation version" "$before" "$(sql new "$probe")"
sql new "CREATE EXTENSION amcheck; SELECT bt_index_check('t_name', true);" > /dev/null
echo "ok   its text index passes amcheck"
same "extensions ($(wc -l <<<"$had"))" "$had" "$(extensions new)"
# Not this one line: `ready` asks while the server starts, and the server logs its answer as FATAL.
if docker logs "$run-new" 2>&1 | grep -vE 'FATAL:  the database system is starting up$' \
  | grep -iE 'collation|fatal|panic'; then fail "the server's log"; fi
echo "postgres image: all checks passed"
