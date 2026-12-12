#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Fails when an ELF binary needs a glibc symbol version above the release floor (RELEASING.md "glibc floor"), so a
# build base change cannot quietly stop platformd from running on an older distribution. readelf reads any ELF
# machine, so the aarch64 cross build is checked on x86_64 too. Usage: glibc-floor.sh <binary> <floor, e.g. 2.36>
set -euo pipefail
bin="$1"
floor="$2"
# readelf's own failure stops the script; only grep's "no match" is let through, so the message below is printed.
info="$(readelf --version-info --wide "$bin")" || { echo "::error::readelf could not read $bin"; exit 1; }
need="$( (grep -o 'GLIBC_[0-9][0-9.]*' <<<"$info" || true) | sed 's/^GLIBC_//' | sort -uV | tail -n 1)"
[ -n "$need" ] || { echo "::error::$bin names no GLIBC_ version (not a dynamically linked glibc binary?)"; exit 1; }
top="$(printf '%s\n%s\n' "$need" "$floor" | sort -V | tail -n 1)"
if [ "$top" != "$floor" ]; then
  echo "::error::$bin needs glibc $need, above the release floor $floor (RELEASING.md)"
  exit 1
fi
echo "$bin: needs glibc $need (floor $floor)"
