#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# The public-tree check: no file of the tree, and no file path, names a private term or matches a generic pattern
# of text that belongs to the maintainers' private notes. CI runs it on every change once the repository is public;
# a maintainer runs it on a release tree before that tree is pushed anywhere public.
#
# Generic patterns (always searched; this file holds nothing more specific):
#   private-repo   the name of the maintainers' private notes repository
#   home-path      a home folder path (/home/<user>/, /Users/<user>/, also the folder itself at a space or line end)
#   private-doc    a path into the private notes (the platform design folders, the handoff folder, any `ops/`
#                  path: the platform tree has no `ops/` folder of its own)
#   private-ref    a reference to a private decision record ("ADR" and four digits) or a spec section (the section
#                  sign; a line that also names a public standard, such as an RFC, is not a hit)
#   private-note   a dated maintainer note ("owner" and a month-day date)
# The private terms come from KRISHIV_SCRUB_TERMS (one per line; CI's secret) or the file KRISHIV_SCRUB_TERMS_FILE.
# A term is a fixed string; a line that starts `re:` is an extended regular expression. Both match without case
# (ASCII letters only, under LC_ALL=C: list a term with a non-ASCII letter in each case it may be written in).
# `#` after a space, and blank lines, are comments.
#
# The output names the file and the line of each hit and the generic class, never the text of the line or which
# private term matched. A path that itself contains a private term is shown as a hash: the log of a public run must
# not repeat the term. The hash hides only the term: the paths are public, so anyone with the tree can hash them and
# match. Last, one line per class with its count (before/after counts for a scrub), and the number of files skipped
# as binary (not searched at all; gitleaks and trufflehog do not search for the term list either). A release tree's
# report (S6) lists them: KRISHIV_SCRUB_LIST_SKIPPED=1 prints each one.
# A line is counted once per class, however many terms it holds.
#
# Usage: public-scrub-check.sh [DIR] (default: the repository root). Files: when DIR is the top of a git work tree,
# the tracked files and the untracked ones that are not ignored; elsewhere (an exported tree, also one inside an
# ignored folder of another repository) every file below DIR but .git. Binary files (and UTF-16) are skipped.
# A symbolic link is never followed: its target (the text git stores for it) is searched as one line, reported as
# `<path>: <class> in the link target`.
# Exit 0 clean, 1 on a hit, 2 usage, 3 clean but no private term list was given (generic patterns only).
set -euo pipefail
export LC_ALL=C

case "${1:-}" in
  -h | --help) sed -n '4,/^set -euo pipefail$/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//'; exit 0 ;;
esac
[ "$#" -le 1 ] || { echo "usage: public-scrub-check.sh [DIR]" >&2; exit 2; }
if [ "$#" = 1 ]; then
  dir=$1
else
  dir=$(git rev-parse --show-toplevel 2>/dev/null) || { echo "public-scrub-check: not in a git work tree; name a DIR" >&2; exit 2; }
fi
[ -d "$dir" ] || { echo "public-scrub-check: not a folder: $dir" >&2; exit 2; }
cd "$dir"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The term list: fixed strings and regular expressions apart.
terms="$work/terms"
if [ -n "${KRISHIV_SCRUB_TERMS:-}" ]; then
  printf '%s\n' "$KRISHIV_SCRUB_TERMS" >"$terms"
elif [ -n "${KRISHIV_SCRUB_TERMS_FILE:-}" ]; then
  [ -f "$KRISHIV_SCRUB_TERMS_FILE" ] || { echo "public-scrub-check: no such term file" >&2; exit 2; }
  cp "$KRISHIV_SCRUB_TERMS_FILE" "$terms"
else
  : >"$terms"
fi
sed -i -e 's/^#.*$//' -e 's/[[:space:]]#.*$//' -e 's/[[:space:]]*$//' -e '/^[[:space:]]*$/d' "$terms"
grep -v '^re:' "$terms" >"$work/fixed" || true
{ grep '^re:' "$terms" || true; } | cut -c4- >"$work/regex"
# An empty pattern matches every line: a usage error, not a list of hits. (A blank fixed term is a blank line, which
# was dropped above.)
if grep -q -x '[[:space:]]*' "$work/regex" "$work/fixed"; then
  echo "public-scrub-check: an empty term (\`re:\` with nothing after it)" >&2
  exit 2
fi
# A regular expression grep cannot compile is a usage error, not a clean tree.
if [ -s "$work/regex" ]; then
  code=0
  grep -E -i -f "$work/regex" /dev/null 2>/dev/null || code=$?
  [ "$code" = 1 ] || { echo "public-scrub-check: a re: term does not compile" >&2; exit 2; }
fi
# One pattern list: each fixed term escaped into an extended expression, so a line with several terms is one hit.
sed 's/[][\\.*^$+?(){}|]/\\&/g' "$work/fixed" >"$work/all"
cat "$work/regex" >>"$work/all"
# A term that matches the empty string (`re:x*`, `re:a|`) marks every line: a usage error too.
if [ -s "$work/all" ] && printf '\n' | grep -E -i -q -f "$work/all"; then
  echo "public-scrub-check: a re: term matches the empty string" >&2
  exit 2
fi

# The files, NUL-separated. Git's list only when DIR is the work tree's top: inside an ignored folder of another
# repository git would list nothing, and nothing searched would pass.
if [ "$(git rev-parse --show-toplevel 2>/dev/null || true)" = "$(pwd -P)" ]; then
  git ls-files -z --cached --others --exclude-standard >"$work/files"
else
  find . -path ./.git -prune -o \( -type f -o -type l \) -print0 | sed -z 's|^\./||' >"$work/files"
fi
# A deleted but still tracked file is not in the tree. Symbolic links go to their own list (a dangling one and one
# to a folder included): their content is never read through the link, only their target text.
: >"$work/links"
: >"$work/targets"
while IFS= read -r -d '' f; do
  if [ -L "$f" ]; then
    printf '%s\0' "$f" >>"$work/links"
    readlink "$f" | tr '\n' ' ' >>"$work/targets"
    printf '\n' >>"$work/targets"
  elif [ -f "$f" ]; then
    printf '%s\0' "$f"
  fi
done <"$work/files" >"$work/present"
[ -s "$work/present" ] || [ -s "$work/links" ] || { echo "public-scrub-check: no files to search in $dir" >&2; exit 2; }
declare -a link_path=()
while IFS= read -r -d '' f; do link_path+=("$f"); done <"$work/links"
# Every path, files and links, for the path checks.
cat "$work/present" "$work/links" >"$work/paths"

# private_match: reads lines on stdin, prints those that contain a private term.
private_match() {
  local in="$work/pm.in"
  cat >"$in"
  [ ! -s "$work/all" ] || grep -E -i -f "$work/all" "$in" || true
}

# Paths that contain a private term are shown hashed.
declare -A hidden=()
while IFS= read -r p; do
  [ -n "$p" ] && hidden["$p"]=1
done < <(tr '\0' '\n' <"$work/paths" | private_match)
show() {
  if [ -n "${hidden[$1]+x}" ]; then
    printf 'path hash %s' "$(printf '%s' "$1" | sha256sum | cut -c1-12)"
  else
    printf '%s' "$1"
  fi
}

declare -A count=()
hits=0
# report CLASS: reads `grep -n -H -Z` output on stdin and prints one line per hit.
report() {
  local class=$1 path rest
  while IFS= read -r -d '' path && IFS= read -r rest; do
    printf '%s:%s: %s\n' "$(show "$path")" "${rest%%:*}" "$class"
    count[$class]=$((${count[$class]:-0} + 1))
    hits=$((hits + 1))
  done
}
# link_report CLASS: reads `grep -n` output over the targets list (line N = link N) and prints one line per hit.
link_report() {
  local class=$1 rest n
  while IFS= read -r rest; do
    n=${rest%%:*}
    printf '%s: %s in the link target\n' "$(show "${link_path[$((n - 1))]}")" "$class"
    count[$class]=$((${count[$class]:-0} + 1))
    hits=$((hits + 1))
  done
}
# search CLASS GREP-ARGS...: one grep over every file, and one over the link targets.
search() {
  local class=$1
  shift
  if [ -s "$work/present" ]; then
    report "$class" < <(xargs -0 grep -I -n -H -Z "$@" <"$work/present" 2>/dev/null || true)
  fi
  if [ -s "$work/targets" ]; then
    link_report "$class" < <(grep -n "$@" "$work/targets" 2>/dev/null || true)
  fi
}

search private-repo -i -E 'krishiv[-_]internal'
# The home folder of GitHub's hosted runners is fixed and names nobody, so a file may name it, under the same rule as
# private-terms.sh: only where it starts a path, and not on a line whose runner path holds `..`.
home_path='/(home|Users)/[A-Za-z0-9._-]+(/|[[:space:]]|$)'
not_runner() {
  [[ $(sed -E '/home\/runner\/[^[:space:]]*\.\./!s#(^|[^A-Za-z0-9._/-])/+home/runner/#\1<runner-home>/#g' <<<"$1") =~ $home_path ]]
}
if [ -s "$work/present" ]; then
  report home-path < <(xargs -0 grep -I -n -H -Z -E "$home_path" <"$work/present" 2>/dev/null \
    | while IFS= read -r -d '' path && IFS= read -r rest; do
      ! not_runner "${rest#*:}" || printf '%s\0%s\n' "$path" "$rest"
    done || true)
fi
if [ -s "$work/targets" ]; then
  link_report home-path < <(grep -n -E "$home_path" "$work/targets" 2>/dev/null | while IFS= read -r rest; do
    ! not_runner "${rest#*:}" || printf '%s\n' "$rest"
  done || true)
fi
search private-doc -E '(^|[^A-Za-z0-9_.-])(design/platform-[a-z-]+/|handoff[s]/|ops/[A-Za-z0-9._-]+)'
search private-ref -E '(^|[^A-Za-z0-9_])ADRs? ?-?[0-9]{4}([^0-9]|$)'
# A section sign counts unless the same line names a public standard.
public='(RFC ?[0-9]|W3C|WebAuthn|NIST|OWASP|SigV4|OAuth|OpenID|OpenAPI|ISO ?[0-9]|ECMA|IEEE|SQL:? ?[0-9]{4}|Iceberg|POSIX|PEP ?[0-9]|CommonMark|SPDX|AGPL|GPL|Apache License)'
# The sign as bytes, so this line is not a hit itself.
sect=$(printf '\302\247')
if [ -s "$work/present" ]; then
  report private-ref < <(xargs -0 grep -I -n -H -Z -F "$sect" <"$work/present" 2>/dev/null \
    | while IFS= read -r -d '' path && IFS= read -r rest; do
      shopt -s nocasematch
      [[ $rest =~ $public ]] || printf '%s\0%s\n' "$path" "$rest"
    done || true)
fi
if [ -s "$work/targets" ]; then
  link_report private-ref < <(grep -n -F "$sect" "$work/targets" 2>/dev/null | while IFS= read -r rest; do
    shopt -s nocasematch
    [[ $rest =~ $public ]] || printf '%s\n' "$rest"
  done || true)
fi
search private-note -i -E '(^|[^A-Za-z0-9_])owner (rule,? )?(20[0-9]{2}-)?[01][0-9]-[0-3][0-9]'
if [ -s "$work/all" ]; then
  search private-term -i -E -f "$work/all"
fi
# File paths themselves (a folder or file named after a private term or matching a generic pattern).
for p in "${!hidden[@]}"; do
  printf '%s: private-term in the path\n' "$(show "$p")"
  count[private-path]=$((${count[private-path]:-0} + 1))
  hits=$((hits + 1))
done
while IFS= read -r p; do
  # A path already counted for a term is not counted again.
  [ -n "$p" ] && [ -z "${hidden[$p]+x}" ] || continue
  printf '%s: private-doc or private-repo in the path\n' "$(show "$p")"
  count[private-path]=$((${count[private-path]:-0} + 1))
  hits=$((hits + 1))
done < <(tr '\0' '\n' <"$work/paths" | grep -i -E 'krishiv[-_]internal|(^|/)(handoff[s]|ops|design/platform-[a-z-]+)/' || true)

# Binary files: grep -I searched none of their bytes. A text file with no newline still has a line for `grep -l ''`.
xargs -0 grep -I -l -Z '' <"$work/present" 2>/dev/null >"$work/text" || true
declare -A text=()
while IFS= read -r -d '' f; do text["$f"]=1; done <"$work/text"
skipped=0
while IFS= read -r -d '' f; do
  if [ -s "$f" ] && [ -z "${text[$f]+x}" ]; then
    skipped=$((skipped + 1))
    [ "${KRISHIV_SCRUB_LIST_SKIPPED:-0}" != 1 ] || printf '%s: skipped, binary\n' "$(show "$f")"
  fi
done <"$work/present"

nterms=$(wc -l <"$terms")
for class in private-repo home-path private-doc private-ref private-note private-term private-path; do
  printf 'public-scrub-check: %s %d\n' "$class" "${count[$class]:-0}"
done
printf 'public-scrub-check: skipped as binary %d\n' "$skipped"
if [ "$hits" -gt 0 ]; then
  echo "public-scrub-check: $hits hits ($nterms private terms)"
  exit 1
fi
if [ "$nterms" = 0 ]; then
  echo "public-scrub-check: no private term list (KRISHIV_SCRUB_TERMS or KRISHIV_SCRUB_TERMS_FILE); generic patterns only" >&2
  exit 3
fi
echo "public-scrub-check: ok ($nterms private terms)"
