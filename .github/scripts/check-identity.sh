#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Every author, committer, `Signed-off-by` and `Co-authored-by` of a commit is exactly one of the pairs of
# .github/commit-identities, name and email together (or GIT_AUTHOR_NAME alone, pairs one person's name with the
# other's email). Matching is exact, case included. `Co-authored-by` counts too (commit identity check): a squash
# merge copies the trailers of its commits, so one co-author with a mistyped or foreign email credits a stranger.
# check-identity.sh --message-file FILE commit-msg hook: the author and committer git will record (git var, which
# sees --author, the GIT_AUTHOR_* / GIT_COMMITTER_* variables and config) and the message's Signed-off-by and
# Co-authored-by lines check-identity.sh BASE HEAD CI: every commit in BASE..HEAD, merges included, except the
# exempt ones check-identity.sh --rev-list ARGS... pre-push: every commit `git rev-list ARGS...` names; ARGS go to
# rev-list as they are (object ids and --not --remotes from the hook; an option such as --max-count=0 would check
# nothing)
set -euo pipefail
root=$(git rev-parse --show-toplevel)
list="${KRISHIV_COMMIT_IDENTITIES:-$root/.github/commit-identities}"
[ -r "$list" ] || {
  echo "identity: cannot read $list" >&2
  exit 1
}
pairs=$(sed -n 's/^pair //p' "$list")
committers=$(sed -n 's/^committer //p' "$list")
exempt=$(sed -n 's/^exempt \([0-9a-f]\{40\}\) .*/\1/p' "$list")

# allowed ROLE IDENT: ROLE is author, committer, local committer or sign-off; IDENT is `Name <email>`. Only
# `committer` (a commit read from the remote) also takes the `committer` lines.
allowed() {
  if grep -qxF -- "$2" <<<"$pairs"; then return 0; fi
  [ "$1" = committer ] && grep -qxF -- "$2" <<<"$committers"
}

# check LABEL ROLE IDENT: prints a refusal and returns 1 when IDENT is not allowed in ROLE.
check() {
  allowed "$2" "$3" && return 0
  echo "identity: $1: $2 '$3' is not one of the pairs of .github/commit-identities (set user.name and user.email together)" >&2
  return 1
}

# trailers: `ROLE VALUE` for every Signed-off-by (role sign-off) and Co-authored-by (role co-author) value of
# the message on stdin, one a line, from two readers, and every value of both must be a pair (Fable 88a0fe1,
# finding 1):
# - a line scan: every line that starts with the key (case ignored, blanks allowed before the colon), wherever it
#   is, not only the trailer block (Fable 085569f, finding 2: a paragraph after the sign-off, or a message of only
#   that line, hid it). A folded value is read as its first line here.
# - `git interpret-trailers --parse --no-divider`, which reads the trailer block as git reads a commit message: it
#   unfolds a value continued on the next line and normalises the key, so a pair whose next line adds text is the
#   whole unfolded value here. `--no-divider`: a commit message has no patch part, so a `---` line ends nothing
#   (Fable f7b6f97, finding 1).
# The readers run inside a process substitution, where neither `set -e` nor `pipefail` reaches the caller, so a
# failing `git interpret-trailers` fails closed here: it prints an empty sign-off, which `check` refuses, and the line
# scan still runs (Fable f7b6f97, nit B; Fable 1190ab095, finding 2). It cannot fail on text today.
trailers() {
  local msg parsed key role
  msg=$(cat)
  if ! parsed=$(git interpret-trailers --parse --no-divider <<<"$msg"); then
    echo "identity: git interpret-trailers failed; the message is refused" >&2
    echo "sign-off "
    parsed=""
  fi
  for key in Signed-off-by Co-authored-by; do
    role=sign-off
    [ "$key" = Co-authored-by ] && role=co-author
    {
      sed -n "s/^${key}[[:space:]]*:[[:space:]]*//Ip" <<<"$msg"
      sed -n "s/^${key}[[:space:]]*:[[:space:]]*//Ip" <<<"$parsed"
    } | sed 's/[[:space:]]*$//' | sed "s/^/$role /"
  done
}

# check_trailers LABEL: checks every `ROLE VALUE` line on stdin; returns 1 when one is not a pair.
check_trailers() {
  local role value rc=0
  while read -r role value; do
    check "$1" "$role" "$value" || rc=1
  done
  return "$rc"
}

# ident_of VAR: `Name <email>` of git var's ident, without the date.
ident_of() {
  git var "$1" | sed -E 's/ [0-9]+ [-+][0-9]{4}$//'
}

bad=0
if [ "${1:-}" = "--message-file" ] && [ $# -eq 2 ]; then
  [ -r "$2" ] || {
    echo "identity: cannot read message file: $2" >&2
    exit 1
  }
  check "commit" author "$(ident_of GIT_AUTHOR_IDENT)" || bad=1
  # A local commit is never one of GitHub's web-flow commits, so the committer is held to the pairs too (Fable
  # 085569f, nit 1): the `committer` lines count only for commits CI reads from the remote.
  check "commit" "local committer" "$(ident_of GIT_COMMITTER_IDENT)" || bad=1
  # The hook reads the message before git removes its comment lines, and a comment line between a sign-off and its
  # folded line breaks the fold here but not in the commit (Fable f7b6f97, nit A). Both forms are read, so the hook
  # refuses what CI would, whatever the cleanup mode. Every value is checked, an empty one too: a bare
  # `Signed-off-by:` is no pair.
  check_trailers "commit" < <(
    trailers <"$2"
    git stripspace --strip-comments <"$2" | trailers
  ) || bad=1
  [ "$bad" -eq 0 ] && echo "identity: OK (commit)"
  exit "$bad"
elif [ "${1:-}" = "--rev-list" ] && [ $# -ge 2 ]; then
  shift
  what="$*"
elif [ $# -eq 2 ]; then
  what="$1..$2"
  set -- "$1..$2"
else
  echo "usage: $0 --message-file FILE | BASE HEAD | --rev-list ARGS..." >&2
  exit 2
fi

revs=$(git rev-list "$@" 2>/dev/null) || {
  echo "identity: cannot list commits: $what (fetch first if a commit is not in this clone)" >&2
  exit 1
}
while read -r sha; do
  [ -n "$sha" ] || continue
  if grep -qxF -- "$sha" <<<"$exempt"; then
    echo "identity: commit ${sha:0:7} exempt (.github/commit-identities)"
    continue
  fi
  label="commit ${sha:0:7}"
  check "$label" author "$(git log -1 --format='%an <%ae>' "$sha")" || bad=1
  check "$label" committer "$(git log -1 --format='%cn <%ce>' "$sha")" || bad=1
  check_trailers "$label" < <(git log -1 --format=%B "$sha" | trailers) || bad=1
done <<<"$revs"
[ "$bad" -eq 0 ] || exit 1
echo "identity: OK (commits $what)"
