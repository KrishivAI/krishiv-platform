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
  "xtask compat") cat routes/* | wc -l >compat.json
    if [ -n "${NEW_FILE:-}" ]; then echo new >"$NEW_FILE"; mkdir -p .pnpm-store; echo store >.pnpm-store/f; fi
    if [ -n "${NEW_REPO:-}" ]; then git init -q "$NEW_REPO"; echo new >"$NEW_REPO/f"; fi
    if [ -n "${NEW_LOCKED:-}" ]; then mkdir "$NEW_LOCKED"; echo new >"$NEW_LOCKED/f"; chmod a-w "$NEW_LOCKED"; fi
    exit "${COMPAT_EXIT:-0}" ;;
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

# An unattended run leaves nothing behind when it cannot finish.
unattended() {
  local want=$1 got=0 head
  head=$(git rev-parse HEAD)
  "$script" --unattended main >"$dir/out" 2>/dev/null || got=$?
  [ "$got" = "$want" ] && [ "$(git rev-parse HEAD)" = "$head" ] && [ -z "$(git status --porcelain)" ] &&
    ! git rev-parse -q --verify MERGE_HEAD
}
repo unattended
check "unattended, generated conflicts only: merged" "$script" --unattended main
check "a merge commit, signed off" signed_merge
repo unattended-hand
git checkout -q main
echo theirs >hand.txt
git commit -q -a -m theirs
git checkout -q topic
echo ours >hand.txt
git commit -q -a -m ours
check "unattended, a hand-written conflict: exit 2, undone" unattended 2
check "the conflicting files are named" test "$(cat "$dir/out")" = hand.txt
repo unattended-fail
git rm -q routes/base
git commit -q -m "routes left stale"
sed 's/xtask compat")/xtask compat") exit 2;;\n  never)/' "$dir/bin/cargo" >"$dir/cargo-fails"
mkdir "$dir/bin-fails"
mv "$dir/cargo-fails" "$dir/bin-fails/cargo"
chmod +x "$dir/bin-fails/cargo"
PATH="$dir/bin-fails:$PATH" check "unattended, a generator fails with 2: exit 1, undone" unattended 1
git merge -q --no-ff --no-commit main >/dev/null 2>&1 || true
check "unattended, a merge in progress is refused and kept" test "$("$script" --unattended main >/dev/null 2>&1; echo $?)" = 1
check "that merge is still there" git rev-parse -q --verify MERGE_HEAD
repo unattended-new
echo mine >mine.txt
NEW_FILE='new é[1].json' check "a generator creates a file: merged" "$script" --unattended main
check "the created file is committed" git --literal-pathspecs ls-files --error-unmatch 'new é[1].json'
check "a file that was there and pnpm's store are not" test "$(git status --porcelain | tr '\n' ,)" = \
  "?? .pnpm-store/,?? mine.txt,"
repo unattended-new-fails
echo .pnpm-store >.git/info/exclude
NEW_FILE=new.json COMPAT_EXIT=3 check "a generator creates a file and fails: exit 1, undone" unattended 1
repo unattended-new-repo
NEW_REPO=nest COMPAT_EXIT=3 check "a generator creates a repository and fails: exit 1, undone" unattended 1
repo unattended-locked
check "a created file that cannot be removed: exit 1" test \
  "$(NEW_LOCKED=ro COMPAT_EXIT=3 "$script" --unattended main >/dev/null 2>&1; echo $?)" = 1
check "the merge is undone all the same" test -z "$(git rev-parse -q --verify MERGE_HEAD)$(git status --porcelain -uno)"
chmod -R u+w .
repo unattended-dirty
echo changed >hand.txt
check "unattended, changed files are refused" test "$("$script" --unattended main >/dev/null 2>&1; echo $?)" = 1
check "the change is kept" test "$(cat hand.txt)" = changed
repo unattended-names
git checkout -q main
echo theirs >'händ 1.txt'
git add -A
git commit -q -m theirs
git checkout -q topic
echo ours >'händ 1.txt'
git add -A
git commit -q -m ours
check "unattended, a conflict in a file with an odd name" unattended 2
check "its name is printed as it is" test "$(cat "$dir/out")" = 'händ 1.txt'

# lock NAME BASE OURS THEIRS: a lock file with these versions of one package (none: ""), on the topic branch. Both
# branches change the file elsewhere too, so main's replaces the topic's.
lock() {
  local branch versions v
  repo "$1"
  for branch in base:"$2" topic:"$3" main:"$4"; do
    versions=${branch#*:}
    branch=${branch%%:*}
    if [ "$branch" = base ]; then git checkout -q -B main main~1; else git checkout -q "$branch"; fi
    if [ "$branch" = topic ]; then git reset -q --hard main; fi
    { git show HEAD:Cargo.lock | grep '^dep '
      for v in $versions; do printf '[[package]]\nname = "foo"\nversion = "%s"\nsource = "%s"\n' "${v%%@*}" "${v#*@}"; done
    } >"$dir/lock"
    mv "$dir/lock" Cargo.lock
    git add -A
    git commit -q --allow-empty -m "lock $branch"
    if [ "$branch" = base ]; then continue; fi
    side "lock-$branch"
  done
  git checkout -q topic
}
lock lock-lost 1.0.1 1.0.10 1.0.1
check "unattended, an update made only in the lock file: exit 2, undone" unattended 2
check "the lock file is named" test "$(cat "$dir/out")" = Cargo.lock
"$script" main 2>"$dir/err" || true
check "by hand: a merge commit, signed off" signed_merge
check "by hand: the command that brings the update back" grep -q -x '  cargo update -p foo@1.0.1 --precise 1.0.10' "$dir/err"
lock lock-older 1.0.1 1.2.0 1.1.0
check "main's update is older than the branch's: exit 2, undone" unattended 2
lock lock-pinned 1.2.0 1.1.0 1.2.0
check "the branch went back to an older version: exit 2, undone" unattended 2
lock lock-two "0.9.0 1.0.0" "0.9.1 1.0.0" "0.9.0 1.1.0"
check "one of two versions: exit 2, undone" unattended 2
lock lock-git "1.0.0@git+https://example.com/foo#aaa" "1.0.0@git+https://example.com/foo#bbb" "1.0.0@git+https://example.com/foo#aaa"
"$script" main 2>"$dir/err" || true
check "a git package goes back to its commit" grep -q -x '  cargo update -p foo@1.0.0 --precise bbb' "$dir/err"
lock lock-newer 1.0.0 1.0.1 1.0.2
check "main has a later compatible version: merged" "$script" --unattended main
lock lock-same 1.0.0 1.0.1 1.0.1
check "main made the same update: merged" "$script" --unattended main
lock lock-gone 1.0.0 1.0.1 ""
check "main dropped the package: merged" "$script" --unattended main
lock lock-main-only 1.0.0 1.0.0 1.0.1
check "only main updated it: merged" "$script" --unattended main

# json NAME BASE OURS THEIRS: a stub with these three versions, on the topic branch.
stub=ui/apps/console/api/openapi.stub.json
json() {
  git init -q -b main "$dir/$1"
  cd "$dir/$1"
  mkdir -p routes deps ui/apps/console/api ui/apps/console/src/lib/api
  echo base >routes/base
  echo base >deps/base
  : >Cargo.lock
  printf '%s\n' "$2" >$stub
  git add -A
  git commit -q -m base
  git checkout -q -b topic
  printf '%s\n' "$3" >$stub
  git commit -q -a -m ours
  git checkout -q main
  printf '%s\n' "$4" >$stub
  git commit -q -a -m theirs
  git checkout -q topic
}
json json-add $'{\n  "a": ["x", "y"],\n  "z": 1\n}' $'{\n  "a": ["x", "y"],\n  "b": {"n": 1},\n  "z": 1\n}' \
  $'{\n  "a": ["x", "y"],\n  "c": 3,\n  "z": 2\n}'
check "both sides add a key at the same place: merged" "$script" main
check "both keys, the values as they were written" test "$(cat $stub)" = \
  $'{\n  "a": ["x", "y"],\n  "c": 3,\n  "b": {"n": 1},\n  "z": 2\n}'
check "the schema is generated from it" cmp $stub ui/apps/console/src/lib/api/schema.gen.ts
json json-nested $'{\n  "p": {\n    "a": 1,\n    "b": 2\n  }\n}' $'{\n  "p": {\n    "b": 2,\n    "c": 3\n  }\n}' \
  $'{\n  "p": {\n    "a": 1,\n    "b": 2,\n    "d": 4\n  }\n}'
check "a removed key and two added ones, one level down: merged" "$script" main
check "the removed key stays removed" test "$(cat $stub)" = $'{\n  "p": {\n    "b": 2,\n    "d": 4,\n    "c": 3\n  }\n}'
json json-both $'{\n  "a": 1\n}' $'{\n  "a": 2\n}' $'{\n  "a": 3\n}'
check "both sides change one value: exit 2, undone" unattended 2
json json-removed $'{\n  "a": 1,\n  "b": 1\n}' $'{\n  "b": 1\n}' $'{\n  "a": 2,\n  "b": 1\n}'
check "one side removes what the other changes: exit 2, undone" unattended 2
json json-true $'{\n  "a": 1\n}' $'{\n  "a": true\n}' $'{\n  "a": 1,\n  "b": 1\n}'
check "1 and true are different values: merged" "$script" main
check "the changed value is kept" test "$(cat $stub)" = $'{\n  "a": true,\n  "b": 1\n}'

[ "$fails" -eq 0 ] || exit 1
echo "sync-main-test: all cases pass"
