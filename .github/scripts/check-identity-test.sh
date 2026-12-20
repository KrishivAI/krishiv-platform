#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for check-identity.sh, in a scratch repository with the real .github/commit-identities. Run from anywhere in
# the repository; CI runs it in the policy job. Exit 1 when a case gives the wrong answer.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
script="$root/.github/scripts/check-identity.sh"
export KRISHIV_COMMIT_IDENTITIES="$root/.github/commit-identities"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
fails=0
g='gopal tathe <44522021+techgopal@users.noreply.github.com>'
t='techysneha14 <343708768+shehatathe@users.noreply.github.com>'
mixed='techysneha14 <44522021+techgopal@users.noreply.github.com>'
web='GitHub <noreply@github.com>'

# A repository that reads no outside config, so only each case's variables decide the identity.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
git init -q "$dir/repo"
cd "$dir/repo"
git config user.name nobody
git config user.email nobody@example.com

name() { printf '%s\n' "${1%% <*}"; }
email() { local e=${1##*<}; printf '%s\n' "${e%>*}"; }

# with AUTHOR COMMITTER CMD...: runs CMD with the author and committer set by the environment.
with() {
  local a=$1 c=$2
  shift 2
  GIT_AUTHOR_NAME=$(name "$a") GIT_AUTHOR_EMAIL=$(email "$a") \
    GIT_COMMITTER_NAME=$(name "$c") GIT_COMMITTER_EMAIL=$(email "$c") "$@"
}

# result WANT LABEL CMD...: compares CMD's exit (0 pass, else fail) with WANT.
result() {
  local want=$1 label=$2 got
  shift 2
  if "$@" >/dev/null 2>&1; then got=pass; else got=fail; fi
  if [ "$got" != "$want" ]; then
    echo "FAIL ($label): want $want, got $got" >&2
    fails=1
  fi
}

# hook WANT LABEL AUTHOR COMMITTER MESSAGE: the commit-msg mode.
hook() {
  printf '%s\n' "$5" >"$dir/msg"
  result "$1" "hook: $2" with "$3" "$4" "$script" --message-file "$dir/msg"
}

hook pass "gopal pair" "$g" "$g" "fix: x

Signed-off-by: $g"
hook pass "techysneha14 pair" "$t" "$t" "fix: x

Signed-off-by: $t"
hook pass "no sign-off (DCO is another check)" "$g" "$g" "fix: x"
hook fail "name of one, email of the other (author)" "$mixed" "$g" "fix: x"
hook fail "name of one, email of the other (committer)" "$g" "$mixed" "fix: x"
hook fail "an empty sign-off" "$g" "$g" "fix: x

Signed-off-by:"
hook fail "mixed sign-off" "$g" "$g" "fix: x

Signed-off-by: $mixed"
hook fail "a second, unknown sign-off" "$g" "$g" "fix: x

Signed-off-by: $g
Signed-off-by: Someone Else <someone@example.com>"
hook fail "case differs" "gopal Tathe <44522021+techgopal@users.noreply.github.com>" "$g" "fix: x"
hook fail "web-flow is no author" "$web" "$web" "fix: x"
hook fail "web-flow as committer of a local commit (Fable 085569f, nit 1)" "$g" "$web" "fix: x"
# Every Signed-off-by line counts, not only the trailer block (Fable 085569f, finding 2).
hook fail "a paragraph after a mixed sign-off" "$g" "$g" "fix: x

Signed-off-by: $mixed

Tested on the VPS."
hook fail "a message of only a mixed sign-off" "$g" "$g" "Signed-off-by: $mixed"
hook fail "a mixed sign-off, lowercase key, mid-message" "$g" "$g" "fix: x

signed-off-by: $mixed
more text"
hook pass "a paragraph after a good sign-off" "$g" "$g" "fix: x

Signed-off-by: $g

Tested on the VPS."
hook fail "a pair with a suffix" "$g" "$g" "fix: x

Signed-off-by: $g extra"
# Forms git's trailer reader takes as Signed-off-by (Fable 88a0fe1, finding 1).
hook fail "a blank before the colon, mixed" "$g" "$g" "fix: x

Signed-off-by : $mixed"
hook pass "a blank before the colon, a pair" "$g" "$g" "fix: x

Signed-off-by : $g"
hook fail "a pair folded onto a second line" "$g" "$g" "fix: x

Signed-off-by: $g
 $mixed"
hook fail "a fold below a --- line (Fable f7b6f97, finding 1)" "$g" "$g" "fix: x

body
---

Signed-off-by: $g
 $mixed"
hook fail "a comment line between a sign-off and its fold (Fable f7b6f97, nit A)" "$g" "$g" "fix: x

Signed-off-by: $g
# x
 $mixed"
hook pass "a comment line after a good sign-off" "$g" "$g" "fix: x

Signed-off-by: $g
# x"
hook fail "a name folded onto its email" "$g" "$g" "fix: x

Signed-off-by: gopal tathe
 <44522021+techgopal@users.noreply.github.com>"
# Co-authored-by is held to the pairs too.
hook pass "a co-author pair" "$g" "$g" "fix: x

Co-authored-by: $t
Signed-off-by: $g"
hook fail "a co-author with two digits swapped (the 12-01 case)" "$g" "$g" "fix: x

Co-authored-by: gopal tathe <44521022+techgopal@users.noreply.github.com>
Signed-off-by: $g"
hook fail "a human co-author outside the pairs" "$g" "$g" "fix: x

Co-authored-by: Gopal Singh <gopal@users.noreply.github.com>"
hook fail "a mixed co-author, lowercase key, mid-message" "$g" "$g" "fix: x

co-authored-by: $mixed
more text"
hook fail "a co-author pair folded onto a second line" "$g" "$g" "fix: x

Co-authored-by: $t
 $mixed"
hook fail "an empty co-author" "$g" "$g" "fix: x

Co-authored-by:"
hook fail "web-flow is no co-author" "$g" "$g" "fix: x

Co-authored-by: $web"

# commit AUTHOR COMMITTER MESSAGE: one commit on HEAD; prints nothing.
commit() {
  with "$1" "$2" git commit -q --allow-empty -m "$3"
}

with "$g" "$g" git commit -q --allow-empty -m "base"
base=$(git rev-parse HEAD)
commit "$g" "$g" "one

Signed-off-by: $g"
commit "$t" "$web" "two

Signed-off-by: $t"
result pass "range: pairs and a web-flow committer" "$script" "$base" HEAD
good=$(git rev-parse HEAD)
commit "$mixed" "$mixed" "three"
result fail "range: a mixed commit" "$script" "$base" HEAD
git reset -q --hard "$good"
commit "$g" "$g" "four

Signed-off-by: $mixed"
result fail "range: a mixed sign-off" "$script" "$base" HEAD
git reset -q --hard "$good"
commit "$g" "$g" "four

Signed-off-by:"
result fail "range: an empty sign-off" "$script" "$base" HEAD
git reset -q --hard "$good"
commit "$g" "$g" "four

Signed-off-by: $mixed

Tested on the VPS."
result fail "range: a paragraph after a mixed sign-off" "$script" "$base" HEAD
git reset -q --hard "$good"
commit "$g" "$g" "four

Signed-off-by : $mixed"
result fail "range: a blank before the colon, mixed" "$script" "$base" HEAD
git reset -q --hard "$good"
commit "$g" "$g" "four

Signed-off-by: $g
 $mixed"
result fail "range: a pair folded onto a second line" "$script" "$base" HEAD
git reset -q --hard "$good"
commit "$g" "$g" "four

body
---

Signed-off-by: $g
 $mixed"
result fail "range: a fold below a --- line" "$script" "$base" HEAD
git reset -q --hard "$good"
# git calls a message of only sign-offs empty unless the cleanup is verbatim.
with "$g" "$g" git commit -q --allow-empty --cleanup=verbatim -m "Signed-off-by: $mixed"
result fail "range: a message of only a mixed sign-off" "$script" "$base" HEAD
git reset -q --hard "$good"
commit "$g" "$g" "four

Co-authored-by: $t"
result pass "range: a co-author pair" "$script" "$base" HEAD
git reset -q --hard "$good"
commit "$g" "$g" "four

Co-authored-by: Gopal Singh <gopal@users.noreply.github.com>"
result fail "range: a co-author outside the pairs" "$script" "$base" HEAD
# The pre-push form: the same commits through --rev-list, a pushed range and a new branch (no remote-tracking refs
# in this repository, so `--not --remotes` names every commit).
result fail "rev-list: a co-author outside the pairs" "$script" --rev-list "$base..HEAD"
result fail "rev-list: a new branch" "$script" --rev-list HEAD --not --remotes
result pass "rev-list: the good range" "$script" --rev-list "$base..$good"
result fail "rev-list: no arguments" "$script" --rev-list
git reset -q --hard "$good"
git checkout -q -b side "$base"
commit "$g" "$g" "side"
git checkout -q -
with "$mixed" "$g" git merge -q --no-ff -m "merge side" side
result fail "range: a mixed merge commit" "$script" "$base" HEAD

# The exempt list: a commit whose sha is listed passes whatever it carries.
git reset -q --hard "$good"
commit "$mixed" "$mixed" "five"
sed "s/^exempt [0-9a-f]* .*//" "$KRISHIV_COMMIT_IDENTITIES" >"$dir/list0"
cp "$dir/list0" "$dir/list"
echo "exempt $(git rev-parse HEAD) a test" >>"$dir/list"
result pass "range: an exempt commit" env KRISHIV_COMMIT_IDENTITIES="$dir/list" "$script" "$base" HEAD
result fail "range: the same commit, not exempt" env KRISHIV_COMMIT_IDENTITIES="$dir/list0" "$script" "$base" HEAD
result fail "usage" "$script" "$base"

# A failing trailer parser fails closed (Fable 1190ab095, finding 2): a `git` on PATH that refuses interpret-trailers
# and runs the real git otherwise. A message with only a good sign-off is refused, a mixed one still is.
real_git=$(command -v git)
mkdir "$dir/shim"
cat >"$dir/shim/git" <<SHIM
#!/usr/bin/env bash
[ "\${1:-}" = interpret-trailers ] && exit 1
exec "$real_git" "\$@"
SHIM
chmod +x "$dir/shim/git"
printf 'fix: x\n\nSigned-off-by: %s\n' "$g" >"$dir/msg"
result fail "parser fails: refused" with "$g" "$g" env PATH="$dir/shim:$PATH" "$script" --message-file "$dir/msg"
result pass "parser works: the same message" with "$g" "$g" "$script" --message-file "$dir/msg"
result fail "parser fails: range refused" env PATH="$dir/shim:$PATH" "$script" "$base" "$good"

# The pre-push hook itself (Fable 1190ab095, finding 1), in a clone of a scratch remote: a branch that merges a main
# holding a commit with a non-pair sign-off (as main's squash commits do) passes, because the remote has that
# commit; the same kind of commit made on the branch is refused.
hook_file="$root/.githooks/pre-push"
git init -q --bare "$dir/remote.git"
git init -q "$dir/push"
cd "$dir/push"
mkdir -p .github/scripts
cp "$root/.github/scripts/check-identity.sh" "$root/.github/scripts/private-terms.sh" .github/scripts/
cp "$KRISHIV_COMMIT_IDENTITIES" .github/commit-identities
git remote add origin "$dir/remote.git"
with "$g" "$g" git commit -q --allow-empty -m "base"
git branch -q -M main
git push -q origin main
git checkout -q -b b
commit "$g" "$g" "branch one"
git push -q origin b
pushed=$(git rev-parse HEAD)
git checkout -q main
commit "$g" "$g" "squash on main

Signed-off-by: $mixed"
git push -q origin main
git checkout -q b
with "$g" "$g" git merge -q --no-ff -m "merge main" main
# prepush WANT LABEL: runs the hook for branch b, pushed at $pushed, with the gitleaks scan and term list out of play.
prepush() {
  result "$1" "pre-push: $2" env KRISHIV_PRIVATE_TERMS_FILE=/dev/null PATH="$dir/nogitleaks:$PATH" \
    bash -c "printf 'refs/heads/b %s refs/heads/b %s\\n' \"\$(git rev-parse HEAD)\" $pushed | bash '$hook_file'"
}
mkdir "$dir/nogitleaks"
printf '#!/bin/sh\nexit 0\n' >"$dir/nogitleaks/gitleaks"
chmod +x "$dir/nogitleaks/gitleaks"
prepush pass "a merge of main whose commit has a non-pair sign-off"
commit "$g" "$g" "branch two

Signed-off-by: $mixed"
prepush fail "a non-pair sign-off made on the branch"

# The private-terms list of the hook: from the environment or the clone's configuration, and a path that is no file stops
# the push. terms WANT LABEL [VAR=value]: the hook, for a push to origin, for one clean commit whose message holds the
# word of the list.
git checkout -q -B c "$pushed"
commit "$g" "$g" "names zebrafish"
printf 'zebrafish\n' >"$dir/terms"
terms() {
  want=$1 label=$2
  shift 2
  result "$want" "pre-push terms: $label" env -u KRISHIV_PRIVATE_TERMS -u KRISHIV_PRIVATE_TERMS_FILE "$@" \
    PATH="$dir/nogitleaks:$PATH" \
    bash -c "printf 'refs/heads/b %s refs/heads/b %s\\n' \"\$(git rev-parse HEAD)\" $pushed | bash '$hook_file' origin url"
}
terms pass "no list anywhere: the generic patterns only"
terms fail "a term, the list from the environment" KRISHIV_PRIVATE_TERMS_FILE="$dir/terms"
terms fail "a list that is not there" KRISHIV_PRIVATE_TERMS_FILE="$dir/none"
terms fail "a folder in place of the list" KRISHIV_PRIVATE_TERMS_FILE="$dir"
git config krishiv.privateTermsFile "$dir/terms"
terms fail "a term, the list from the configuration"
terms pass "the environment before the configuration" KRISHIV_PRIVATE_TERMS_FILE=/dev/null
git config krishiv.privateTermsFile "$dir/none"
terms fail "a configured list that is not there"
printf '# no term yet\n\n' >"$dir/empty"
git config krishiv.privateTermsFile "$dir/empty"
terms fail "a list without a term"
git config krishiv.privateTermsFile "$dir/terms"
# Only another remote has the commit: it is new to origin, for a branch that origin has and for a new one.
git init -q --bare "$dir/other.git"
git remote add other "$dir/other.git"
git push -q other HEAD:refs/heads/c
terms fail "a term in a commit that only another remote has"
result fail "pre-push terms: the same commit on a new branch" env -u KRISHIV_PRIVATE_TERMS \
  -u KRISHIV_PRIVATE_TERMS_FILE PATH="$dir/nogitleaks:$PATH" bash -c "printf 'refs/heads/n %s refs/heads/n %s\\n' \
    \"\$(git rev-parse HEAD)\" 0000000000000000000000000000000000000000 | bash '$hook_file' origin url"
# The same pushes to a URL: of a configured remote, and of none, where nothing is known to be there. by_url WANT LABEL URL SHA.
by_url() {
  result "$1" "pre-push terms: $2" env -u KRISHIV_PRIVATE_TERMS -u KRISHIV_PRIVATE_TERMS_FILE \
    PATH="$dir/nogitleaks:$PATH" \
    bash -c "printf 'refs/heads/b %s refs/heads/b %s\\n' \"\$(git rev-parse HEAD)\" $4 | bash '$hook_file' '$3' '$3'"
}
by_url fail "that commit, to the URL of a remote that lacks it" "$dir/remote.git" "$pushed"
by_url pass "that commit, to the URL of the remote that has it" "$dir/other.git" "$pushed"
by_url fail "that commit, to a URL that is no remote" "$dir/nowhere.git" "$pushed"
by_url fail "that commit on a new branch, to a URL that is no remote" "$dir/nowhere.git" \
  0000000000000000000000000000000000000000
# A term in a commit of main, which origin has: a branch that merges main may still be pushed.
git checkout -q main
commit "$g" "$g" "names zebrafish on main"
git push -q origin main
git checkout -q -B c "$pushed"
with "$g" "$g" git merge -q --no-ff -m "merge main" main
terms pass "a merge of main whose commit holds a term"

[ "$fails" -eq 0 ] || exit 1
echo "check-identity: all cases pass"
