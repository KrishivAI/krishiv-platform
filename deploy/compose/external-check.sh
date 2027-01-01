#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Proves that a fresh install tests connections to databases outside of it and lists what such a database has, for the
# release's `live` job (security-scans.yml): the install is what install.sh made from the rendered bundle, with no
# setting by hand.
#
#   TOKEN=<personal token> external-check.sh DIR [PROJECT]
#
# DIR is the folder install.sh installed into, PROJECT the compose project (default krishiv); the token is the one
# scan-token.sh printed. Looks at the container of the service `external` (its user, its one network, its two mounts),
# starts a PostgreSQL with TLS and an authority of its own on that network, saves its password as a secret and makes a
# connection to it. A test of that connection must pass every check but `cdc_setup`. The database is registered as a
# catalog, which must show its schema, its table and the table's column. A test with the address of the platform's own
# database in place of the host must end at `reach` with `egress_refused`. One line per step; exit 1 with one line on
# stderr at the first that fails. The token and the password go to curl from files, never argv. The database is removed
# at the end; the connection, its catalog, its secret and their schema stay, so this is for a scan's install.
set -eu

fail() {
  printf 'external-check: %s\n' "$1" >&2
  exit 1
}
[ $# -ge 1 ] && [ $# -le 2 ] || fail 'usage: external-check.sh DIR [PROJECT]'
dir=$1
project=${2:-krishiv}
token=${TOKEN:?TOKEN is a personal token of the install}
base=${KRISHIV_SCAN_BASE:-http://127.0.0.1:8470}
[ -f "$dir/compose.yml" ] || fail "no compose.yml in $dir"
command -v jq >/dev/null 2>&1 || fail 'jq is required'
command -v openssl >/dev/null 2>&1 || fail 'openssl is required'
tmp=$(mktemp -d "${TMPDIR:-/tmp}/krishiv-external-check.XXXXXX") || fail 'cannot make a temporary folder'
db=
cleanup() {
  # Started with --rm, so a stop removes it and its volume.
  [ -z "$db" ] || docker stop -t 5 "$db" >/dev/null 2>&1 || true
  rm -rf -- "$tmp"
}
trap cleanup EXIT
umask 077
printf 'Authorization: Bearer %s\n' "$token" >"$tmp/auth.head"
dc() { docker compose --project-directory "$dir" -p "$project" -f "$dir/compose.yml" "$@"; }

# call WANT METHOD PATH [BODY_FILE]: the answer in $tmp/out.
call() {
  want=$1
  method=$2
  path=$3
  if [ $# -ge 4 ]; then
    status=$(curl -sS --connect-timeout 10 --max-time 45 -o "$tmp/out" -w '%{http_code}' -X "$method" \
      -H "@$tmp/auth.head" -H 'Content-Type: application/json' --data-binary "@$4" "$base$path") \
      || fail "$method $path did not answer"
  else
    status=$(curl -sS --connect-timeout 10 --max-time 45 -o "$tmp/out" -w '%{http_code}' -X "$method" \
      -H "@$tmp/auth.head" "$base$path") || fail "$method $path did not answer"
  fi
  [ "$status" = "$want" ] || fail "$method $path answered $status: $(head -c 400 "$tmp/out")"
}

# The container, as Docker runs it.
external=$(dc ps -q external) || fail 'docker compose ps did not answer'
[ -n "$external" ] || fail 'the service external does not run'
docker inspect "$external" | jq '.[0]' >"$tmp/external.json"
is() { jq -e "$1" "$tmp/external.json" >/dev/null || fail "$2: $(jq -c "$3" "$tmp/external.json")"; }
is '.State.Running and .RestartCount == 0' 'the service external did not stay up' '[.State.Status, .RestartCount]'
is '.Config.User == "65531:65532"' 'the service external runs as another user' '.Config.User'
is '.NetworkSettings.Networks | keys | length == 1' 'the service external is on more than one network' \
  '.NetworkSettings.Networks | keys'
is '[.Mounts[].Destination] | sort == ["/etc/krishiv/external.toml", "/run/krishiv/programs"]' \
  'the service external sees other files' '[.Mounts[].Destination]'
is 'all(.Mounts[]; .RW | not)' 'the service external may write to a mount' '[.Mounts[] | [.Destination, .RW]]'
is '.HostConfig.PortBindings // {} | length == 0' 'the service external publishes a port' '.HostConfig.PortBindings'
network=$(jq -r '.NetworkSettings.Networks | keys[0]' "$tmp/external.json")
store=$(dc ps -q postgres) || fail 'docker compose ps did not answer'
docker inspect "$store" | jq '.[0]' >"$tmp/store.json"
jq -e --arg n "$network" '.NetworkSettings.Networks | has($n) | not' "$tmp/store.json" >/dev/null \
  || fail 'the platform database is on the network of the service external'
echo 'external-check: the service external is apart from the others'

# The outside database: the release's own image, with a certificate of an authority that only this check knows.
name=external-check-db-$$
mkdir "$tmp/init"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj '/CN=external-check authority' \
  -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign' \
  -keyout "$tmp/ca.key" -out "$tmp/ca.crt" 2>/dev/null || fail 'openssl made no authority'
openssl req -newkey rsa:2048 -nodes -subj "/CN=$name" -keyout "$tmp/init/server.key" -out "$tmp/server.csr" \
  2>/dev/null || fail 'openssl made no key'
printf 'subjectAltName=DNS:%s\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n' "$name" >"$tmp/server.ext"
openssl x509 -req -in "$tmp/server.csr" -CA "$tmp/ca.crt" -CAkey "$tmp/ca.key" -CAcreateserial -days 2 \
  -extfile "$tmp/server.ext" -out "$tmp/init/server.crt" 2>/dev/null || fail 'openssl made no certificate'
# The image's entrypoint runs this as the server's user, once, before it listens.
cat >"$tmp/init/10-tls.sh" <<'EOF'
set -eu
here=/docker-entrypoint-initdb.d
(umask 077 && cat "$here/server.key" >"$PGDATA/server.key" && cat "$here/server.crt" >"$PGDATA/server.crt")
echo 'ssl = on' >>"$PGDATA/postgresql.conf"
psql -v ON_ERROR_STOP=1 -v password="$READER_PASSWORD" -U "$POSTGRES_USER" -d orders <<'SQL'
CREATE ROLE krishiv_reader LOGIN PASSWORD :'password';
CREATE TABLE orders (id bigint PRIMARY KEY);
GRANT SELECT ON orders TO krishiv_reader;
SQL
EOF
# Another user reads them, in the container; the folder above keeps this machine's others out.
chmod 755 "$tmp/init"
chmod 644 "$tmp/init/"*
password=$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')
{
  printf 'POSTGRES_PASSWORD=%s\n' "$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')"
  printf 'POSTGRES_DB=orders\nREADER_PASSWORD=%s\n' "$password"
} >"$tmp/db.env"
db=$(docker run -d --rm --name "$name" --network "$network" --env-file "$tmp/db.env" \
  -v "$tmp/init:/docker-entrypoint-initdb.d:ro" "$(jq -r '.Config.Image' "$tmp/store.json")") \
  || fail 'the outside database did not start'
end=$(($(date +%s) + 90))
# Over TCP: while it is set up, the server listens on its socket only.
until docker exec "$db" pg_isready -q -h 127.0.0.1 -d orders 2>/dev/null; do
  [ "$(date +%s)" -lt "$end" ] || fail "the outside database is not ready: $(docker logs --tail 3 "$db" 2>&1 | tr '\n' ' ')"
  sleep 1
done
echo 'external-check: an outside database runs'

call 200 GET /api/v1/org/workspaces
ws=$(jq -er '.items[0].id' "$tmp/out") || fail 'no workspace after setup'
# The workspace's own catalog has its name.
main=$(jq -er '.items[0].name' "$tmp/out") || fail 'the workspace has no name'
call 200 GET "/api/v1/w/$ws/catalogs"
catalog=$(jq -er --arg n "$main" '[.items[] | select(.name == $n)][0].id' "$tmp/out") \
  || fail "no catalog $main: $(head -c 400 "$tmp/out")"
echo '{"name":"external_check"}' >"$tmp/schema.json"
call 201 POST "/api/v1/w/$ws/catalogs/$catalog/schemas" "$tmp/schema.json"
schema=$(jq -er '.id' "$tmp/out") || fail 'the schema has no id'
# Through the environment, not argv: `ps` shows every user a process's arguments.
schema="$schema" password="$password" jq -n \
  '{schema_id: env.schema, name: "orders_password", value: env.password}' >"$tmp/secret.json"
call 201 POST "/api/v1/w/$ws/secrets" "$tmp/secret.json"
jq -n --arg host "$name" --arg secret "$main.external_check.orders_password" --rawfile ca "$tmp/ca.crt" \
  '{name: "external_check", kind: "postgres", secret_refs: {password: $secret},
    options: {host: $host, database: "orders", user: "krishiv_reader", tls_ca: $ca}}' >"$tmp/connection.json"
call 201 POST "/api/v1/w/$ws/connections" "$tmp/connection.json"
connection=$(jq -er '.id' "$tmp/out") || fail 'the connection has no id'
echo 'external-check: a connection to it is made'

# run_test BODY_FILE: asks for a test and follows its operation to the end; the state in $state.
run_test() {
  call 202 POST "/api/v1/w/$ws/connections/$connection:test" "$1"
  op=$(jq -er '.id' "$tmp/out") || fail 'the test has no operation'
  end=$(($(date +%s) + 60))
  while :; do
    call 200 GET "/api/v1/w/$ws/operations/$op"
    state=$(jq -r '.state' "$tmp/out")
    case $state in succeeded | failed | cancelled) break ;; esac
    [ "$(date +%s)" -lt "$end" ] || fail "the test is still $state after 60 s"
    sleep 1
  done
}
found() { jq -c '[.error.class, (.progress.checks // [] | map([.name, .result, .reason]))]' "$tmp/out"; }

echo '{}' >"$tmp/as-saved.json"
run_test "$tmp/as-saved.json"
[ "$state" = succeeded ] || fail "the test of the saved connection $state: $(found)"
jq -e '[.progress.checks[] | select(.name != "cdc_setup")] | length == 5 and all(.[]; .result == "passed")' \
  "$tmp/out" >/dev/null || fail "the test succeeded without all of its checks: $(found)"
echo 'external-check: a test of it passes'

jq -n --arg connection "$connection" \
  '{name: "external_check_orders", kind: "foreign", connection: $connection,
    options: {database: "orders", settings: {"read.statement_timeout_seconds": "60"}}}' >"$tmp/foreign.json"
call 201 POST "/api/v1/w/$ws/catalogs" "$tmp/foreign.json"
foreign=$(jq -er '.id' "$tmp/out") || fail 'the registered database has no id'
# The first of these waits for the service to read the database; the others take what it read.
call 200 GET "/api/v1/w/$ws/catalogs/$foreign/schemas"
jq -e 'any(.items[]; .name == "public")' "$tmp/out" >/dev/null \
  || fail "the registered database does not show its schema: $(head -c 400 "$tmp/out")"
call 200 GET "/api/v1/w/$ws/catalogs/$foreign/schemas/public/tables"
jq -e '[.items[].name] == ["orders"]' "$tmp/out" >/dev/null \
  || fail "the registered database does not show its table: $(head -c 400 "$tmp/out")"
call 200 GET "/api/v1/w/$ws/catalogs/$foreign/schemas/public/tables/orders"
jq -e '.has_primary_key and ([.columns[] | [.name, .nullable]] == [["id", false]])' "$tmp/out" >/dev/null \
  || fail "the registered database does not show its column: $(head -c 400 "$tmp/out")"
echo 'external-check: its schema, table and column are listed'

address=$(jq -er '[.NetworkSettings.Networks[].IPAddress | select(. != "")][0]' "$tmp/store.json") \
  || fail 'the platform database has no address'
jq -n --arg host "$address" '{options: {host: $host}}' >"$tmp/store-host.json"
run_test "$tmp/store-host.json"
[ "$state" = failed ] || fail "a test of the platform database $state: $(found)"
jq -e '.progress.checks[0] | .name == "reach" and .reason == "egress_refused"' "$tmp/out" >/dev/null \
  || fail "a test of the platform database was not refused: $(found)"
echo "external-check: a test of the platform's own database is refused"
