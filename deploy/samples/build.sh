#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
#
# Builds the image's sample bundle (AO1-5): TPC-H at scale 0.1 made by tpchgen-cli (Apache-2.0; `cargo install
# tpchgen-cli`) as Parquet, laid out as platformd's DirBundle reads it:
#
#   OUT/<table>/part-0.parquet   one folder per table of crates/krishiv-platform-catalog/src/samples/tpch.rs
#   OUT/SHA256SUMS               the files' digests (tpchgen-cli is deterministic: a rebuild gives the same ones)
#   OUT/NOTICE                   the label every table carries; not a TPC Benchmark result
#
#   sh deploy/samples/build.sh OUT
#
# OUT must be missing or empty. Exit codes: 0 built, 1 a step failed, 2 tpchgen-cli missing, 64 usage.
set -eu

TABLES='region nation supplier customer part partsupp orders lineitem'
SCALE='0.1'

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
  echo 'usage: sh deploy/samples/build.sh OUT' >&2
  exit 64
fi
out=$1
if ! command -v tpchgen-cli >/dev/null 2>&1; then
  echo 'missing: tpchgen-cli (cargo install tpchgen-cli)' >&2
  exit 2
fi
if [ -e "$out" ] && [ -n "$(ls -A "$out")" ]; then
  echo "refused: $out is not empty" >&2
  exit 1
fi
mkdir -p "$out"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM

echo "tpchgen-cli $(tpchgen-cli --version 2>/dev/null | head -n 1), scale $SCALE"
tpchgen-cli parquet -s "$SCALE" --output-dir "$work"
for table in $TABLES; do
  if [ ! -f "$work/$table.parquet" ]; then
    echo "failed: tpchgen-cli wrote no $table.parquet" >&2
    exit 1
  fi
  mkdir "$out/$table"
  mv "$work/$table.parquet" "$out/$table/part-0.parquet"
done
printf '%s\n' 'Sample data generated with tpchgen-cli from the TPC-H schema; not a TPC Benchmark result.' >"$out/NOTICE"
(cd "$out" && for table in $TABLES; do sha256sum "$table/part-0.parquet"; done) >"$out/SHA256SUMS"
echo "built: $out"
