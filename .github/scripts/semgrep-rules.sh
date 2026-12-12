#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# The semgrep rules of the `semgrep` CI job, from semgrep/semgrep-rules at a pinned commit instead of the registry
# packs fetched fresh each run (Fable fa3f2e4, pre-public item: a pack that changes under us changes the gate). The
# rules are fetched, never vendored (Semgrep Rules License v1.0). `.github/semgrep/rules.sha256` lists the rule files
# of p/rust, p/typescript and p/javascript at that commit with their SHA-256; a file that differs fails the job.
# Each file `a/b/c.yaml` is put at `a/b/c/c.yaml`, so semgrep names its rules `a.b.c.<id>`, the registry's ids, and
# a `nosemgrep: <registry id>` comment keeps working.
#   semgrep-rules.sh             fetch and check; print the folder to run semgrep from (`--config` each top folder)
#   semgrep-rules.sh --write C   rewrite rules.sha256 for commit C from the registry packs' rule ids (a pin move)
set -euo pipefail

root=$(git rev-parse --show-toplevel)
sums="$root/.github/semgrep/rules.sha256"
repo=https://github.com/semgrep/semgrep-rules
packs=(rust typescript javascript)
if [ -n "${RUNNER_TEMP:-}" ]; then
  work="$RUNNER_TEMP/krishiv-semgrep"
  rm -rf "$work"
  mkdir -p "$work"
else
  work=$(mktemp -d "${TMPDIR:-/tmp}/krishiv-semgrep.XXXXXX")
fi

fetch() {
  git init -q "$work/src"
  git -C "$work/src" fetch -q --depth 1 "$repo" "$1"
  git -C "$work/src" checkout -q --detach FETCH_HEAD
  [ "$(git -C "$work/src" rev-parse HEAD)" = "$1" ] || { echo "::error::semgrep-rules: fetched commit is not $1" >&2; exit 1; }
}

if [ "${1:-}" = --write ]; then
  commit="${2:?usage: semgrep-rules.sh --write <commit>}"
  fetch "$commit"
  # The registry serves each pack as YAML, one top-level `- id: ` line a rule. Every pack must give ids, or the
  # write stops and the old list stays: a failed or changed download would otherwise write a list without that
  # pack's rules and exit 0.
  : >"$work/ids"
  for pack in "${packs[@]}"; do
    curl -sfL --retry 3 "https://semgrep.dev/c/p/$pack" -o "$work/pack-$pack.yaml" ||
      { echo "semgrep-rules: cannot fetch p/$pack" >&2; exit 1; }
    sed -n 's/^- id: //p' "$work/pack-$pack.yaml" >"$work/ids-$pack"
    [ -s "$work/ids-$pack" ] || { echo "semgrep-rules: p/$pack gave no rule ids; ${sums#"$root"/} left as it is" >&2; exit 1; }
    cat "$work/ids-$pack" >>"$work/ids"
  done
  {
    echo "# semgrep/semgrep-rules commit $commit: the rule files of p/${packs[0]}, p/${packs[1]}, p/${packs[2]}."
    echo "# Regenerate with .github/scripts/semgrep-rules.sh --write <commit>; never edit by hand."
    sort -u "$work/ids" | while IFS= read -r id; do
      base=${id%.*}
      file=
      for ext in yaml yml; do [ -f "$work/src/${base//.//}.$ext" ] && file="${base//.//}.$ext"; done
      [ -n "$file" ] || { echo "semgrep-rules: no file for rule $id at $commit" >&2; exit 1; }
      echo "$file"
    done | sort -u | (cd "$work/src" && xargs sha256sum)
  } >"$work/sums.new"
  mv "$work/sums.new" "$sums"
  echo "semgrep-rules: wrote $(grep -vc '^#' "$sums") files for $commit to ${sums#"$root"/}" >&2
  exit 0
fi

commit=$(sed -n 's/^# semgrep\/semgrep-rules commit \([0-9a-f]\{40\}\):.*/\1/p' "$sums")
[ -n "$commit" ] || { echo "::error::semgrep-rules: no commit line in ${sums#"$root"/}" >&2; exit 1; }
fetch "$commit"
grep -v '^#' "$sums" >"$work/sums"
(cd "$work/src" && sha256sum --quiet --strict -c "$work/sums") ||
  { echo "::error::semgrep-rules: a rule file differs from ${sums#"$root"/}" >&2; exit 1; }
mkdir -p "$work/rules"
while read -r _ file; do
  stem=$(basename "$file")
  stem=${stem%.*}
  mkdir -p "$work/rules/${file%.*}"
  cp "$work/src/$file" "$work/rules/${file%.*}/$stem.yaml"
done <"$work/sums"
echo "$work/rules"
