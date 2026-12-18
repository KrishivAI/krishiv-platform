#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for private-terms.sh in a scratch repository with a made-up term: a branch that merges a main holding the term
# in main's own commit passes over main..branch (main's commits are searched on their own), a term added in a branch
# commit fails, a merge commit that adds the term beyond git's own merge (an evil merge) fails, a conflict resolution
# that adds it fails, a merge of three parents that adds it fails, a git without `remerge` stops the script (no
# `ok`), and a term in a commit message fails. CI runs it in the policy job.
set -euo pipefail
# The runner user's own git configuration (signing, hooks) stays out of the scratch repositories.
export GIT_CONFIG_GLOBAL=/dev/null
root=$(git rev-parse --show-toplevel)
script="$root/.github/scripts/private-terms.sh"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
fails=0
term=zqxprivatetermzqx
# result WANT LABEL: runs the script over main..b in the scratch repository and checks it passes (exit 0), fails on a
# finding (exit 1) or stops on an error (any other code). PATH is the caller's, so a case can put a fake git first.
result() {
  local code=0
  KRISHIV_PRIVATE_TERMS="$term" "$script" main..b >"$dir/out" 2>&1 || code=$?
  if { [ "$1" = pass ] && [ "$code" = 0 ]; } || { [ "$1" = fail ] && [ "$code" = 1 ]; } ||
    { [ "$1" = error ] && [ "$code" != 0 ] && [ "$code" != 1 ]; }; then
    echo "ok: $2"
  else
    echo "FAIL: $2 (exit $code)" >&2
    cat "$dir/out" >&2
    fails=$((fails + 1))
  fi
}
g() { git -c user.name=t -c user.email=t@example.invalid "$@"; }
# fresh: a new repository with main at a base commit and branch b on a commit of its own.
fresh() {
  rm -rf "$dir/r"
  git init -q "$dir/r"
  cd "$dir/r"
  printf 'one\ntwo\nthree\n' >shared.txt
  g add shared.txt
  g commit -q -m base
  git branch -q -M main
  git checkout -q -b b
  echo branch >b.txt
  g add b.txt
  g commit -q -m "branch work"
}
# on_main TEXT FILE: a commit on main that writes TEXT into FILE.
on_main() {
  git checkout -q main
  echo "$1" >"$2"
  g add "$2"
  g commit -q -m "main work"
  git checkout -q b
}

fresh
on_main "main names $term" main.txt
g merge -q --no-ff -m "merge main" main
result pass "a merge of main whose own commit holds the term"

fresh
on_main "main names $term" main.txt
g merge -q --no-ff -m "merge main" main
echo "branch names $term" >b2.txt
g add b2.txt
g commit -q -m "branch adds"
result fail "the term in a branch commit after a merge of main"

fresh
on_main "clean" main.txt
g merge -q --no-ff --no-commit main >/dev/null 2>&1
echo "evil $term" >evil.txt
g add evil.txt
g commit -q -m "merge main"
result fail "a merge commit that adds the term beyond git's merge"

fresh
git checkout -q main
printf 'one\nmain side\nthree\n' >shared.txt
g commit -q -am "main edits"
git checkout -q b
printf 'one\nbranch side\nthree\n' >shared.txt
g commit -q -am "branch edits"
g merge -q main >/dev/null 2>&1 || true
printf 'one\nresolved %s\nthree\n' "$term" >shared.txt
g add shared.txt
g commit -q --no-edit
result fail "a conflict resolution that adds the term"

fresh
for side in x y; do
  git checkout -q -b "$side" main
  echo "$side" >"$side.txt"
  g add "$side.txt"
  g commit -q -m "$side work"
done
git checkout -q b
g merge -q --no-ff --no-commit x y >/dev/null 2>&1
echo "octopus $term" >evil.txt
g add evil.txt
g commit -q -m "merge x and y"
result fail "a merge of three parents that adds the term"

# A git that refuses `--diff-merges=remerge`, as one before 2.36 does: the script must stop, not answer ok.
mkdir "$dir/oldgit"
real_git=$(command -v git)
cat >"$dir/oldgit/git" <<EOS
#!/usr/bin/env bash
for a in "\$@"; do
  if [ "\$a" = --diff-merges=remerge ]; then
    echo "fatal: unknown value for --diff-merges: remerge" >&2
    exit 128
  fi
done
exec "$real_git" "\$@"
EOS
chmod +x "$dir/oldgit/git"
fresh
echo "branch names $term" >b2.txt
g add b2.txt
g commit -q -m "branch adds"
PATH="$dir/oldgit:$PATH" result error "a git without remerge stops the search"

fresh
g commit -q --allow-empty -m "message names $term"
result fail "the term in a commit message"

# The hosted runner's home may be named where it starts a path; every other home folder is a finding. The paths are
# written through variables so this file's own commit names none for the script to find.
H=/home U=/Users N=home
home_case() {
  local want=$1 label=$2 line=$3
  fresh
  printf '%s\n' "$line" >h.txt
  g add h.txt
  g commit -q -m "home case"
  result "$want" "$label"
}
home_case pass "the hosted runner's temp folder" "Read(/$H/runner/work/_temp/**)"
home_case pass "a quoted runner path" "\"$H/runner/x\""
home_case fail "a user's home" "$H/alice/x"
home_case fail "a macOS home" "$U/alice/x"
home_case fail "a longer user name than runner" "$H/runnerx/y"
home_case fail "the runner's home and a user's home on one line" "a $H/runner/ b $H/bob/c"
home_case fail "a user's home right after the runner's" "$H/runner/$H/alice/"
home_case fail "the runner's home inside a macOS home" "${U}$H/runner/x"
home_case fail "a user's home inside the runner's" "$H/runner/$N/alice/x"
home_case fail "a path that goes up from the runner's home" "$H/runner/../alice/x"
home_case fail "a path that goes up further down" "$H/runner/work/../../alice/x"

[ "$fails" -eq 0 ] || exit 1
echo "private-terms: all cases pass"
