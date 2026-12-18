#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# The private-terms search: no added line, commit message or commit identity of a commit range names a private
# term. The repository is published with its history, so the search runs from the first commit. The exact terms are
# never written here (this file is public on the day of publishing): they come from KRISHIV_PRIVATE_TERMS (one per
# line; the CI secret PRIVATE_TERMS) or the file KRISHIV_PRIVATE_TERMS_FILE (the internal repository's list, in the
# pre-push hook). Generic patterns (a home folder path, but not the hosted
# runner's) are always searched. Usage: private-terms.sh <git revisions, e.g. base..head, or head --not
# --remotes>; exit 1 on a finding, 3 when no term list was given.
set -euo pipefail

[ "$#" -gt 0 ] || { echo "usage: private-terms.sh <revisions>" >&2; exit 2; }
range=("$@")
terms=$(mktemp)
trap 'rm -f "$terms"' EXIT
if [ -n "${KRISHIV_PRIVATE_TERMS:-}" ]; then
  printf '%s\n' "$KRISHIV_PRIVATE_TERMS" >"$terms"
elif [ -n "${KRISHIV_PRIVATE_TERMS_FILE:-}" ] && [ -f "$KRISHIV_PRIVATE_TERMS_FILE" ]; then
  cp "$KRISHIV_PRIVATE_TERMS_FILE" "$terms"
fi
# Comments and blank lines are not terms.
sed -i -e 's/[[:space:]]*#.*$//' -e '/^[[:space:]]*$/d' "$terms"

# Added lines, merge commits included as a remerge diff: the lines a merge adds beyond git's own merge of its parents
# (a conflict resolution, an evil merge) count; the other side's lines do not, as they are searched in their own
# commits. A first-parent diff counted every line a merge of main brought in, so a PR that once merged main was red
# for every term main's other commits held, and merging main again never cleared it. A file header `+++ b/<path>`
# is read only between `diff --git` and the first `@@`: an added line `++ x` also starts `+++`.
# git prints no remerge diff for a merge of three or more parents (an octopus), so those are diffed against their
# first parent as well: that over-counts (the other sides' lines too), the safe side for a rare merge. The `&&` keeps
# a failure of the first call (a git without `remerge`) as the group's status: `-e` is off in a substitution.
diffs=$({
  git log --format='commit %H' -p --diff-merges=remerge --no-color --unified=0 "${range[@]}" -- . &&
  git log --min-parents=3 --format='commit %H' -p --diff-merges=first-parent --no-color --unified=0 \
    "${range[@]}" -- .
} | awk '/^commit [0-9a-f]+$/{c=$2; h=0; next}
         /^diff --git /{h=1; next}
         h && /^\+\+\+ /{f=substr($0,7); next}
         /^@@/{h=0; next}
         !h && /^\+/{print c":"f": "substr($0,2)}')
# Every commit's message and its author and committer names and emails: all of it is published with the history.
meta=$(git log --format='%x01%H%n%an <%ae>%n%cn <%ce>%n%B' --no-color "${range[@]}" \
  | awk '/^\x01/{c=substr($0,2); next} {print c":message: "$0}')
added=$(printf '%s\n%s\n' "$diffs" "$meta")
# Where a hit is: the commit and a hash of the path (or `message`). A private term can be part of a path, and the log
# of a public run must not repeat it; `git log -p <sha>` shows the path to whoever has the clone.
where() {
  local c f
  cut -d: -f1,2 | sort -u | while IFS=: read -r c f; do
    printf '%s in %s, path hash %s\n' "$1" "$c" "$(printf '%s' "$f" | sha256sum | cut -c1-12)"
  done
}
found=0
if [ -s "$terms" ] && grep -i -F -f "$terms" <<<"$added" >/dev/null; then
  # Print where, never which term.
  grep -i -F -f "$terms" <<<"$added" | where "private term"
  found=1
fi
# The home folder of GitHub's hosted runners is fixed (public, names nobody), so a workflow may name it (a
# deny rule for the runner's temp folder, say); every other user's home folder is a finding.
# Only where the runner's home folder starts a path (not after a path character, as inside a macOS home folder or a
# relative path ending in a folder `home`), and replaced by a placeholder, so nothing on either side is joined into a path.
# A line whose runner path holds `..` keeps its finding: it can name another user's folder.
homes=$(sed -E '/home\/runner\/[^[:space:]]*\.\./!s#(^|[^A-Za-z0-9._/-])/+home/runner/#\1<runner-home>/#g' <<<"$added")
if grep -E '/(home|Users)/[A-Za-z0-9._-]+/' <<<"$homes" >/dev/null; then
  grep -E '/(home|Users)/[A-Za-z0-9._-]+/' <<<"$homes" | where "home folder path"
  found=1
fi
[ "$found" = 0 ] || exit 1
if [ ! -s "$terms" ]; then
  echo "private-terms: no term list (set the PRIVATE_TERMS secret or KRISHIV_PRIVATE_TERMS_FILE); generic patterns only" >&2
  exit 3
fi
echo "private-terms: ok ($(wc -l <"$terms") terms, ${range[*]})"
