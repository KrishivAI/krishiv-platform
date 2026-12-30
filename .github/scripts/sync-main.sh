#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Merges main into the current branch without stopping on generated files: a conflict in one takes main's side, then
# every generated file is written again from the merged code, and the merge is committed with a sign-off. A conflict
# in a hand-written file stops the script: resolve it, `git add` it and run the script again.
# Usage: sync-main.sh [--unattended] [BASE]   (default: origin/main)
# --unattended is for a job that updates many branches: a merge that cannot be finished is undone, so the branch and
# its files are as before. Exit 2: files to merge by hand (their names on stdout): conflicts in hand-written files, or
# Cargo.lock when the merge would drop an update that the branch made only there. Exit 1: anything else.
# Such a job runs its own trusted copy of this script. The generators are still the branch's code: no secrets there.
# SYNC_MAIN_PNPM: the command to run instead of `pnpm`, for a machine without Node.
set -euo pipefail

say() { printf 'sync-main: %s\n' "$*" >&2; }
die() { say "$*"; exit 1; }

root=$(git rev-parse --show-toplevel)
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
cd "$root"
unattended=0
if [ "${1:-}" = --unattended ]; then
  unattended=1
  shift
fi
base=${1:-origin/main}
pnpm=${SYNC_MAIN_PNPM:-pnpm}
# The attributes and drivers of this script's own checkout, so that a branch from before them merges the same way.
settings=(-c "core.attributesFile=$here/../../.gitattributes"
  -c "merge.krishiv-generated.driver=cp %B %A"
  -c "merge.krishiv-json.driver=python3 '$here/merge-json.py' %O %A %B")

merging() { git rev-parse -q --verify MERGE_HEAD >/dev/null; }
conflicts=0
# Untracked files from before the generators ran; `created` prints those there are since. pnpm's store is no result.
before=$(git rev-parse --absolute-git-dir)/sync-main-untracked
rm -f "$before" "$before.new"
untracked() { git ls-files -z -o --exclude-standard -- . ':(exclude,glob)**/.pnpm-store/**' | LC_ALL=C sort -z; }
created() { if [ -f "$before" ]; then untracked | LC_ALL=C comm -z -13 "$before" -; fi; }
# Exit 2 means files to merge by hand only, whatever code a failed generator ends with.
undo() {
  local code=$?
  if ! merging; then return; fi
  # Before the reset: the branch's own .gitignore may not know files that the merged one ignores.
  # `-r`: git lists a repository that a generator created as one directory. What cannot be removed is named and stays.
  created | xargs -0 -r rm -rf -- || say "some files that a generator created are still there"
  git reset -q --hard HEAD
  if [ "$conflicts" = 1 ]; then exit 2; fi
  exit $((code == 0 ? 0 : 1))
}

if [ "$unattended" = 1 ] && merging; then die "a merge is in progress: finish or abort it first"; fi
if ! merging; then
  if ! git diff --quiet || ! git diff --cached --quiet; then die "commit your changes first"; fi
  remote=${base%%/*}
  if grep -q -x -F -- "$remote" <<<"$(git remote)"; then git fetch -q "$remote" "${base#*/}"; fi
  if git merge-base --is-ancestor "$base" HEAD; then say "$base is already merged"; exit 0; fi
  # The files were clean, so going back to HEAD loses nothing.
  if [ "$unattended" = 1 ]; then trap undo EXIT; fi
  git "${settings[@]}" merge -q --no-ff --no-commit "$base" >/dev/null 2>&1 || merging || die "git merge $base failed"
elif ! git merge-base --is-ancestor MERGE_HEAD "$base"; then
  die "a merge of another branch than $base is in progress: finish or abort it first"
fi

# The committed files a command writes. `.sqlx/` is handled apart: one file per query, so both sides' files are kept.
generated() {
  local driver
  driver=$(git "${settings[@]}" check-attr merge -- "$1")
  if [ "${driver##*: }" = krishiv-generated ]; then return 0; fi
  [ -f generated.toml ] && grep -q -x -F -- "path = \"$1\"" generated.toml
}

# The console and the TypeScript SDK are generated again when both sides changed their generators' inputs or outputs.
# Decided from the merge, not from what is still unmerged, so that a run after a stop decides the same.
fork=$(git merge-base HEAD MERGE_HEAD)
both_changed() {
  [ -n "$(git diff --name-only "$fork" HEAD -- "$@")" ] &&
    [ -n "$(git diff --name-only "$fork" MERGE_HEAD -- "$@")" ]
}
console=ui/apps/console
ui=0
if both_changed "$console/api" "$console/messages" "$console/src/lib/api/schema.gen.ts" "$console/src/lib/i18n/gen"; then
  ui=1
fi
sdk=0
if both_changed openapi.json sdks/typescript/src/schema.gen.ts; then sdk=1; fi

while IFS= read -r -d '' f; do
  generated "$f" || continue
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

left=$(git -c core.quotePath=false diff --name-only --diff-filter=U)
if [ -n "$left" ] && [ "$unattended" = 1 ]; then
  say "hand-written files conflict; the merge is undone"
  printf '%s\n' "$left"
  conflicts=1
  exit 2
fi
if [ -n "$left" ]; then
  say "resolve these, 'git add' them and run this script again:"
  printf '%s\n' "$left" | sed 's/^/  /' >&2
  exit 1
fi

# Moved into place when complete: `undo` would take files missing from a partial list for new ones.
untracked >"$before.new"
mv "$before.new" "$before"
# Written again even without a conflict: two changes can merge as text and still not be what the code generates.
say "Cargo.lock"
cargo metadata --format-version 1 >/dev/null
# cargo adds what main's lock file lacks, but does not repeat an update that the branch made only in the lock file.
lost=
if [ -f Cargo.lock ]; then
  lost=$(python3 "$here/lock-lost.py" <(git show "$fork:Cargo.lock" 2>/dev/null) \
    <(git show HEAD:Cargo.lock 2>/dev/null) Cargo.lock)
fi
name_lost() {
  say "main's Cargo.lock replaced these updates of this branch; to make them again, run and commit:"
  printf '%s\n' "$lost" | sed 's/^/  /' >&2
}
if [ -n "$lost" ] && [ "$unattended" = 1 ]; then
  name_lost
  say "the merge is undone"
  printf '%s\n' Cargo.lock
  conflicts=1
  exit 2
fi
# Last, so that it is not lost in the output, and also when a later step stops the script.
if [ -n "$lost" ]; then trap name_lost EXIT; fi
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
# $pnpm unquoted: SYNC_MAIN_PNPM may hold arguments.
# shellcheck disable=SC2086
if [ "$ui" = 1 ]; then
  command -v "${pnpm%% *}" >/dev/null || die "the console changed on both sides and pnpm is not here: run 'pnpm install --frozen-lockfile', 'pnpm gen:api' and 'pnpm gen:messages' in ui/apps/console, then 'git add' the results, 'git add -u' for the rest and finish with 'git commit -s --no-edit'"
  (cd ui/apps/console && $pnpm install --frozen-lockfile && $pnpm gen:api && $pnpm gen:messages)
fi
# After openapi.json, which it is made from.
# shellcheck disable=SC2086
if [ "$sdk" = 1 ]; then
  command -v "${pnpm%% *}" >/dev/null || die "openapi.json changed on both sides and pnpm is not here: run 'pnpm install --frozen-lockfile && pnpm gen' in sdks/typescript, then 'git add' the result, 'git add -u' for the rest and finish with 'git commit -s --no-edit'"
  (cd sdks/typescript && $pnpm install --frozen-lockfile && $pnpm gen)
fi

git add -u
created | xargs -0 -r git --literal-pathspecs add --
rm -f "$before"
git commit -q -s --no-edit
say "merged $base and committed. CI's 'sqlx prepare --check' checks .sqlx/ against a database."
