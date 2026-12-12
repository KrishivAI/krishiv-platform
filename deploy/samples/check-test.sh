#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
#
# Cases for check.sh on small fake bundles (the check reads names and digests, not Parquet): a good bundle passes; a
# changed, missing, unlisted, doubly listed or oddly named file, a symlink (listed or not), a NOTICE or SHA256SUMS
# in a table folder, and a bundle without NOTICE are refused. CI runs it in the policy job.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
check="$root/deploy/samples/check.sh"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
fails=0

# bundle NAME: a good two-table bundle at $dir/NAME.
bundle() {
  local b="$dir/$1" t
  mkdir -p "$b"
  for t in region nation; do mkdir -p "$b/$t" && echo "$t" >"$b/$t/part-0.parquet"; done
  echo 'Sample data; not a TPC Benchmark result.' >"$b/NOTICE"
  (cd "$b" && sha256sum region/part-0.parquet nation/part-0.parquet) >"$b/SHA256SUMS"
  echo "$b"
}
# expect LABEL WANT DIR: WANT is pass or fail.
expect() {
  local got=pass
  "$check" "$3" >/dev/null 2>&1 || got=fail
  if [ "$got" = "$2" ]; then echo "ok: $1"; else echo "FAIL: $1 (wanted $2, got $got)" >&2; fails=$((fails + 1)); fi
}

expect "a good bundle" pass "$(bundle good)"
b=$(bundle empty-dir) && mkdir "$b/junk" && expect "an empty folder (not copied)" pass "$b"
b=$(bundle changed) && echo x >>"$b/nation/part-0.parquet" && expect "a changed file" fail "$b"
b=$(bundle missing) && rm "$b/nation/part-0.parquet" && expect "a listed file missing" fail "$b"
b=$(bundle unlisted) && echo x >"$b/region/extra.parquet" && expect "an unlisted file" fail "$b"
b=$(bundle symlink) && ln -s /etc/passwd "$b/region/link" && expect "an unlisted symlink" fail "$b"
b=$(bundle listed-link) && rm "$b/region/part-0.parquet" && ln -s ../nation/part-0.parquet "$b/region/part-0.parquet" &&
  expect "a listed file that is a symlink" fail "$b"
b=$(bundle nested-notice) && echo x >"$b/region/NOTICE" && expect "a NOTICE in a table folder" fail "$b"
b=$(bundle nested-sums) && echo x >"$b/region/SHA256SUMS" && expect "a SHA256SUMS in a table folder" fail "$b"
b=$(bundle no-notice) && rm "$b/NOTICE" && expect "no NOTICE" fail "$b"
b=$(bundle link-notice) && rm "$b/NOTICE" && ln -s /etc/hostname "$b/NOTICE" && expect "NOTICE a symlink" fail "$b"
b=$(bundle empty-sums) && : >"$b/SHA256SUMS" && expect "an empty SHA256SUMS" fail "$b"
b=$(bundle twice) && line=$(sed -n 1p "$b/SHA256SUMS") && echo "$line" >>"$b/SHA256SUMS" &&
  expect "a name listed twice" fail "$b"
b=$(bundle dotdot) && echo "$(sha256sum <"$b/region/part-0.parquet" | cut -c1-64)  region/../region/part-0.parquet" \
  >>"$b/SHA256SUMS" && expect "a name with a .. part" fail "$b"
b=$(bundle absolute) && echo "$(sha256sum </etc/hostname | cut -c1-64)  /etc/hostname" >>"$b/SHA256SUMS" &&
  expect "an absolute name" fail "$b"
expect "a missing folder" fail "$dir/none"
if "$check" >/dev/null 2>&1; then echo "FAIL: no argument accepted" >&2; fails=$((fails + 1)); else echo "ok: no argument"; fi

if [ "$fails" -ne 0 ]; then
  echo "$fails case(s) failed" >&2
  exit 1
fi
echo "all sample bundle check cases pass"
