#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Starts a throwaway PostgreSQL with TLS on a free loopback port, with the database `crm` that the tests of foreign
# catalogs on a real engine read. Needs Docker and openssl.
#   foreign-postgres.sh <command>...   runs the command with the server's place in its environment, then stops the server
#   foreign-postgres.sh                in a CI job: leaves the server to the job's later steps, through GITHUB_ENV
# The engine reads the server's authority from KRISHIV_PLATFORM_TEST_FOREIGN_CA, a file.
set -euo pipefail
# The image that the other tests' server is made from (.github/actions/test-services).
image="postgres:16@sha256:dd87c419ad69e8562b03fd781b009f1c3c8bc23e01aa3b95621b7397385691f8"
if [ $# -eq 0 ] && [ -z "${GITHUB_ENV:-}" ]; then
  echo "usage: $0 <command>..." >&2
  exit 2
fi

dir=$(mktemp -d)
name="krishiv-platform-foreign-pg-$$"
stop() {
  docker stop "$name" >/dev/null 2>&1 || true
  rm -r "$dir"
}
trap stop EXIT

openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=krishiv test authority" \
  -addext "basicConstraints=critical,CA:TRUE" -keyout "$dir/ca.key" -out "$dir/ca.crt" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" -keyout "$dir/server.key" -out "$dir/server.csr" 2>/dev/null
openssl x509 -req -in "$dir/server.csr" -CA "$dir/ca.crt" -CAkey "$dir/ca.key" -CAcreateserial -days 2 \
  -extfile <(printf 'subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\n') -out "$dir/server.crt" 2>/dev/null

cat >"$dir/init.sh" <<'INIT'
set -e
cp /tls/server.crt /tls/server.key "$PGDATA"/
chmod 600 "$PGDATA/server.key"
printf "ssl = on\n" >>"$PGDATA/postgresql.conf"
psql -v ON_ERROR_STOP=1 -U postgres <<'SQL'
CREATE ROLE krishiv_ro LOGIN PASSWORD 'marker-password';
CREATE DATABASE crm;
\c crm
CREATE TABLE public.orders (id int, customer text, total numeric(10, 2));
INSERT INTO public.orders VALUES (1, 'Asha', 10.50), (2, NULL, NULL);
CREATE TABLE public.numbers AS SELECT i FROM generate_series(1, 200000) i;
-- The database ends the session of who reads it, after most of the rows.
CREATE VIEW public.dies AS SELECT i, CASE WHEN i = 150000 THEN pg_terminate_backend(pg_backend_pid()) END AS gone
  FROM public.numbers;
CREATE TABLE public.private (i int);
GRANT SELECT ON public.orders, public.dies TO krishiv_ro;
ANALYZE;
SQL
INIT
chmod 755 "$dir"
chmod 644 "$dir"/*

docker run --rm -d --name "$name" -e POSTGRES_PASSWORD=postgres -p 127.0.0.1::5432 \
  -v "$dir:/tls:ro" -v "$dir/init.sh:/docker-entrypoint-initdb.d/init.sh:ro" "$image" >/dev/null
port=$(docker port "$name" 5432/tcp | sed 's/.*://')
# The server that fills the database listens on its socket only, so an answer over TCP is the real one's.
for _ in $(seq 60); do
  docker exec "$name" pg_isready -q -h 127.0.0.1 -U postgres && break
  sleep 1
done
docker exec "$name" pg_isready -h 127.0.0.1 -U postgres

if [ $# -eq 0 ]; then
  {
    echo "KRISHIV_PLATFORM_TEST_FOREIGN_PORT=$port"
    echo "KRISHIV_PLATFORM_TEST_FOREIGN_CA=$dir/ca.crt"
  } >>"$GITHUB_ENV"
  trap - EXIT
  exit 0
fi
KRISHIV_PLATFORM_TEST_FOREIGN_PORT="$port" KRISHIV_PLATFORM_TEST_FOREIGN_CA="$dir/ca.crt" "$@"
