#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Runs the conformance suite against the catalog's Iceberg routes: starts the catalog's `conformance_server`
# example on a fresh test database (KRISHIV_PLATFORM_TEST_DATABASE_URL, as the database tests use), points the
# suite at it and stops it afterwards. Extra arguments go to pytest. See README.md.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
: "${KRISHIV_PLATFORM_TEST_DATABASE_URL:?set it to a Postgres the database tests may use (see CONTRIBUTING.md)}"

cargo build -q --manifest-path "$root/Cargo.toml" -p krishiv-platform-catalog --example conformance_server
target="$(cargo metadata -q --format-version 1 --no-deps --manifest-path "$root/Cargo.toml" |
    python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"

log="$(mktemp)"
CONFORMANCE_ADDR=127.0.0.1:0 "$target/debug/examples/conformance_server" >"$log" 2>&1 &
server=$!
trap 'kill "$server" 2>/dev/null || true; wait "$server" 2>/dev/null || true; rm -f "$log"' EXIT

addr=""
for _ in $(seq 1 300); do
    addr="$(sed -n 's/^listening //p' "$log")"
    [[ -n "$addr" ]] && break
    if ! kill -0 "$server" 2>/dev/null; then
        cat "$log" >&2
        exit 1
    fi
    sleep 0.1
done
if [[ -z "$addr" ]]; then
    echo "conformance_server did not start" >&2
    cat "$log" >&2
    exit 1
fi

cd "$here"
# The example's tables live under s3://root/, a name only: without an endpoint PyIceberg would send its data files
# to AWS's own bucket `root`. A closed local port keeps every run off the internet unless S3_ENDPOINT names a store.
# The PyIceberg write test skips then (CONFORMANCE_NO_STORE), instead of failing on the closed port.
if [[ -z "${S3_ENDPOINT:-}" ]]; then
    export CONFORMANCE_NO_STORE=1
fi
export S3_ENDPOINT="${S3_ENDPOINT:-http://127.0.0.1:9}"
# The operations our catalog serves must pass, not skip (expected/krishiv.txt). Unset takes that file; set it
# empty (`CONFORMANCE_EXPECTED= ./run.sh -k ...`) to switch the gate off for a subset run.
export CONFORMANCE_EXPECTED="${CONFORMANCE_EXPECTED-$here/expected/krishiv.txt}"
export CATALOG_URI="http://$addr/iceberg" CATALOG_WAREHOUSE="${CATALOG_WAREHOUSE:-Acme/Acme}"
uv run pytest "$@"

# The data plane's reader of a customer's Iceberg REST catalog, with our own catalog as the customer's. Nightly asks
# for it: it builds the data plane.
if [[ -n "${CONFORMANCE_READER:-}" ]]; then
    cargo nextest run --manifest-path "$root/Cargo.toml" -p krishiv-dataplane --locked --no-tests=fail \
        --run-ignored only -E 'test(a_real_server_is_tested_listed_and_read)'
fi
