#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Merges main into the current branch without stopping on generated files: a conflict in one takes main's side, then
# every generated file is written again from the merged code, and the merge is committed with a sign-off. A conflict
# in a hand-written file stops the script: resolve it, `git add` it and run the script again.
# Usage: sync-main.sh [BASE]   (default: origin/main)
set -euo pipefail

say() { printf 'sync-main: %s\n' "$*" >&2; }
die() { say "$*"; exit 1; }

root=$(git rev-parse --show-toplevel)
cd "$root"
base=${1:-origin/main}

merging() { git rev-parse -q --verify MERGE_HEAD >/dev/null; }

if ! merging; then
  git diff --quiet && git diff --cached --quiet || die "commit your changes first"
  remote=${base%%/*}
  if git remote | grep -q -x -F -- "$remote"; then git fetch -q "$remote" "${base#*/}"; fi
  if git merge-base --is-ancestor "$base" HEAD; then say "$base is already merged"; exit 0; fi
  git merge -q --no-ff --no-commit "$base" >/dev/null 2>&1 || merging || die "git merge $base failed"
fi

# The committed files a command writes. `.sqlx/` is handled apart: one file per query, so both sides' files are kept.
generated() {
  case $1 in
    Cargo.lock | openapi.json | openapi.internal.json | .sqlx/*) return 0 ;;
    ui/apps/console/src/lib/api/schema.gen.ts | ui/apps/console/src/lib/i18n/gen/*) return 0 ;;
  esac
  [ -f generated.toml ] && grep -q -x -F -- "path = \"$1\"" generated.toml
}

ui=0
while IFS= read -r -d '' f; do
  generated "$f" || continue
  case $f in ui/*) ui=1 ;; esac
  # Main's version; for a query file only this branch has, the branch's.
  if git cat-file -e "MERGE_HEAD:$f" 2>/dev/null; then
    git show "MERGE_HEAD:$f" >"$f"
    git add -- "$f"
  elif [[ $f == .sqlx/* ]] && git cat-file -e "HEAD:$f" 2>/dev/null; then
    git show "HEAD:$f" >"$f"
    git add -- "$f"
  else
    git rm -q -f --ignore-unmatch -- "$f" >/dev/null
  fi
done < <(git diff -z --name-only --diff-filter=U)

left=$(git diff --name-only --diff-filter=U)
if [ -n "$left" ]; then
  say "resolve these, 'git add' them and run this script again:"
  printf '  %s\n' $left >&2
  exit 1
fi

# Written again even without a conflict: two changes can merge as text and still not be what the code generates.
say "Cargo.lock"
cargo metadata --format-version 1 >/dev/null
say "openapi.json, openapi.internal.json"
tests='test(=openapi_json_is_current) | test(=the_internal_document_is_current)'
KRISHIV_PLATFORM_BLESS=1 cargo nextest run -p platformd --test openapi -E "$tests"
cargo nextest run -p platformd --test openapi -E "$tests"
if [ -f generated.toml ]; then
  # Each `generate` is a `cargo xtask` command (generated.toml's header), run without a shell.
  while IFS= read -r command; do
    say "$command"
    read -r -a argv <<<"$command"
    [ "${argv[0]} ${argv[1]}" = "cargo xtask" ] || die "generated.toml: not a cargo xtask command: $command"
    "${argv[@]}" </dev/null
  done < <(sed -n 's/^generate = "\(.*\)"$/\1/p' generated.toml)
fi
if [ "$ui" = 1 ]; then
  command -v pnpm >/dev/null || die "the console's generated files conflicted and pnpm is not here: run 'pnpm gen:api' and 'pnpm gen:messages' in ui/apps/console, 'git add' the results and run this script again"
  (cd ui/apps/console && pnpm gen:api && pnpm gen:messages)
fi

git add -u
git commit -q -s --no-edit
say "merged $base and committed. CI's 'sqlx prepare --check' checks .sqlx/ against a database."
