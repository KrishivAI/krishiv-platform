#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for sync-main.sh, on scratch repositories with a stand-in for cargo. Run from anywhere in the repository; CI
# runs it in the policy job. Exit 1 when a case gives the wrong answer.
set -euo pipefail
script="$(git rev-parse --show-toplevel)/.github/scripts/sync-main.sh"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
fails=0

# The stand-in: the "generated" documents are the route files put together; the lock file gets a missing line back.
mkdir "$dir/bin"
cat >"$dir/bin/cargo" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  metadata*) for f in deps/*; do grep -q -x -F "$(cat "$f")" Cargo.lock || cat "$f" >>Cargo.lock; done ;;
  nextest*) if [ "${KRISHIV_PLATFORM_BLESS:-}" = 1 ]; then cat routes/* >openapi.json; cat routes/* >openapi.internal.json
    else cat routes/* | cmp -s - openapi.json; fi ;;
  "xtask compat") cat routes/* | wc -l >compat.json ;;
esac
STUB
# The generators of the console and the TypeScript SDK, run from their folders: a schema is a copy of its input.
cat >"$dir/bin/pnpm" <<'STUB'
#!/usr/bin/env bash
case "$1" in
  gen:api) cp api/openapi.stub.json src/lib/api/schema.gen.ts ;;
  gen) cp ../../openapi.json src/schema.gen.ts ;;
esac
STUB
chmod +x "$dir/bin/cargo" "$dir/bin/pnpm"
export PATH="$dir/bin:$PATH"

check() {
  local label=$1
  shift
  if "$@" >/dev/null 2>&1; then echo "ok   $label"; else echo "FAIL $label"; fails=$((fails + 1)); fi
}
refused() { ! "$script" main; }
signed_merge() { git rev-parse -q --verify 'HEAD^2' && grep -q Signed-off-by <<<"$(git log -1 --format=%B)"; }
# side NAME: what one branch adds (a route, a dependency, a query), with the generated files written again.
side() {
  echo "route $1" >"routes/$1"
  echo "dep $1" >"deps/$1"
  echo "query $1" >".sqlx/query-$1.json"
  cargo metadata
  KRISHIV_PLATFORM_BLESS=1 cargo nextest
  cargo xtask compat
  (cd sdks/typescript && pnpm gen)
  git add -A
  git commit -q -m "$1"
}
repo() {
  git init -q -b main "$dir/$1"
  cd "$dir/$1"
  mkdir -p routes deps .sqlx sdks/typescript/src
  printf '[[file]]\npath = "compat.json"\ngenerate = "cargo xtask compat"\n' >generated.toml
  echo hand >hand.txt
  : >Cargo.lock
  side base
  git checkout -q -b topic
  side topic
  git checkout -q main
  side other
  git checkout -q topic
}

repo generated
check "generated conflicts: merged and committed" "$script" main
check "the document holds both sides" test "$(sort openapi.json | tr '\n' ,)" = "route base,route other,route topic,"
check "the SDK schema is generated from the merged document" cmp openapi.json sdks/typescript/src/schema.gen.ts
check "the lock file holds both sides" test "$(grep -c '^dep ' Cargo.lock)" = 3
check "compat.json written again" test "$(cat compat.json)" = 3
check "both query files kept" test -f .sqlx/query-topic.json -a -f .sqlx/query-other.json
check "a merge commit, signed off" signed_merge
check "nothing left over" test -z "$(git status --porcelain)"
check "again: nothing to do" "$script" main

repo hand
git checkout -q main
echo theirs >hand.txt
git commit -q -a -m theirs
git checkout -q topic
echo ours >hand.txt
git commit -q -a -m ours
check "a hand-written conflict stops it" refused
check "the generated files do not stay unmerged" test "$(git diff --name-only --diff-filter=U)" = hand.txt
echo both >hand.txt
git add hand.txt
check "run again after resolving: committed" "$script" main
check "the resolution is kept" test "$(cat hand.txt)" = both

repo dirty
echo change >>hand.txt
check "uncommitted changes are refused" refused

# console NAME: a branch's stub, and the schema generated from it.
console() {
  mkdir -p ui/apps/console/api ui/apps/console/src/lib/api
  echo "stub $1" >ui/apps/console/api/openapi.stub.json
  cp ui/apps/console/api/openapi.stub.json ui/apps/console/src/lib/api/schema.gen.ts
  git add -A
  git commit -q -m "console $1"
}
repo console
git checkout -q main
console other
git checkout -q topic
console topic
check "a stub conflict stops it" refused
echo "stub both" >ui/apps/console/api/openapi.stub.json
git add ui/apps/console/api/openapi.stub.json
check "run again after resolving the stub: committed" "$script" main
check "the schema is generated from the resolution" test "$(cat ui/apps/console/src/lib/api/schema.gen.ts)" = "stub both"

repo other
git checkout -q -b third main
echo third >third.txt
git add third.txt
git commit -q -m third
git checkout -q topic
git merge -q --no-ff --no-commit third >/dev/null 2>&1 || true
check "another merge in progress is refused" refused

[ "$fails" -eq 0 ] || exit 1
echo "sync-main-test: all cases pass"
