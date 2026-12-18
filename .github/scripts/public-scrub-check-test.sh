#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for public-scrub-check.sh, on scratch trees. Run from anywhere in the repository; CI runs it in the policy
# job. Exit 1 when a case gives the wrong answer. The strings that would be hits are assembled at run time, so this
# file passes the check itself.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
script="$root/.github/scripts/public-scrub-check.sh"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
unset KRISHIV_SCRUB_TERMS KRISHIV_SCRUB_TERMS_FILE
fails=0

# The hits, built from parts.
repo_name="krishiv-""internal"
home="/""home/someone/src"
doc="see handoff""s/2026-01-01-x.md"
adr="ADR"" 0012"
sect=$(printf '\302\247')
note="(owner"" 2026-01-02)"
term="zebra""-lane-7"

# tree NAME: a fresh git repository with one clean file; prints its path.
tree() {
  local t="$dir/$1"
  git init -q "$t"
  printf 'fn main() {}\n' >"$t/main.rs"
  printf '%s\n' "$t"
}

# expect WANT-EXIT LABEL DIR: runs the check on DIR (the terms from the environment) and compares the exit code;
# the output is left in $dir/out.
expect() {
  local want=$1 label=$2 t=$3 got=0
  "$script" "$t" >"$dir/out" 2>&1 || got=$?
  if [ "$got" = "$want" ]; then
    echo "ok   $label"
  else
    echo "FAIL $label: exit $got, want $want"
    sed 's/^/     /' "$dir/out"
    fails=$((fails + 1))
  fi
}
# has LABEL PATTERN / lacks LABEL PATTERN: the last output contains / does not contain a fixed string.
has() {
  if grep -q -F -- "$2" "$dir/out"; then echo "ok   $1"; else echo "FAIL $1: no '$2'"; sed 's/^/     /' "$dir/out"; fails=$((fails + 1)); fi
}
lacks() {
  if grep -q -i -F -- "$2" "$dir/out"; then echo "FAIL $1: printed it"; sed 's/^/     /' "$dir/out"; fails=$((fails + 1)); else echo "ok   $1"; fi
}

# Clean trees.
t=$(tree clean)
expect 3 "clean, no term list: exit 3" "$t"
KRISHIV_SCRUB_TERMS="$term" expect 0 "clean with a term list: exit 0" "$t"
printf '# a comment\n\n%s   # why\n' "$term" >"$dir/terms"
KRISHIV_SCRUB_TERMS_FILE="$dir/terms" expect 0 "term file with comments and blanks" "$t"
has "term file: counts one term" "ok (1 private terms)"
KRISHIV_SCRUB_TERMS_FILE="$dir/missing" expect 2 "missing term file: usage error" "$t"
KRISHIV_SCRUB_TERMS='re:(' expect 2 "a re: term that does not compile: usage error" "$t"
KRISHIV_SCRUB_TERMS=$'re:\nzebra' expect 2 "an empty re: term: usage error" "$t"
has "empty re: term: says so" "an empty term"
KRISHIV_SCRUB_TERMS=$'re:   # why' expect 2 "a re: term that is only a comment: usage error" "$t"
mkdir -p "$dir/empty-tree"
git init -q "$dir/empty-tree"
KRISHIV_SCRUB_TERMS="$term" expect 2 "no files to search: usage error" "$dir/empty-tree"
got=0
(cd "$dir" && GIT_CEILING_DIRECTORIES="$dir" "$script" >/dev/null 2>&1) || got=$?
if [ "$got" = 2 ]; then echo "ok   no argument outside a work tree: usage error"; else echo "FAIL no argument outside a work tree: exit $got, want 2"; fails=$((fails + 1)); fi
"$script" "$t" "$t" >/dev/null 2>&1 && { echo "FAIL two arguments accepted"; fails=$((fails + 1)); }
expect 2 "not a folder" "$dir/nowhere"

# One generic class per tree.
for c in private-repo:"$repo_name" home-path:"$home" private-doc:"$doc" private-doc:"see ops/""runbook.md" \
  private-doc:"(ops/""work-breakdown-input-platform-4.md)" private-ref:"$adr" private-ref:"spec ${sect}4.2" \
  private-note:"$note"; do
  class=${c%%:*} text=${c#*:}
  t=$(tree "g-$class-$RANDOM")
  printf 'line one\n// %s\n' "$text" >"$t/a.rs"
  expect 1 "$class: hit" "$t"
  has "$class: file, line and class" "a.rs:2: $class"
  lacks "$class: never the line's text" "$text"
done

# What is not a hit.
t=$(tree not-hits)
printf '%s\n' "// RFC 9110 ${sect}15.5 and OAuth 2.1 ${sect}4" "// ADR""S are four letters" "// the owner"" role" \
  "// devops/""runbook.md, cloud-ops/""x" "let x = 20120;" >"$t/ok.rs"
KRISHIV_SCRUB_TERMS="$term" expect 0 "public-standard sections, near misses" "$t"

# Private terms: fixed and regular expressions, any case; never printed.
t=$(tree fixed-term)
printf 'a\nRuns on %s\n' "$(tr '[:lower:]' '[:upper:]' <<<"$term")" >"$t/a.md"
KRISHIV_SCRUB_TERMS="$term" expect 1 "fixed term, other case" "$t"
has "fixed term: where" "a.md:2: private-term"
lacks "fixed term: never the term" "$term"
t=$(tree regex)
printf 'x\ny\nlane quail-12 ran it\n' >"$t/b.txt"
KRISHIV_SCRUB_TERMS=$'re:quail-[0-9]+\n# comment' expect 1 "re: term" "$t"
has "re: term: where" "b.txt:3: private-term"
lacks "re: term: never the term" "quail"
t=$(tree two-terms)
printf 'x\n%s and quail-3 [and] a.b\n' "$term" >"$t/c.txt"
KRISHIV_SCRUB_TERMS=$'re:quail-[0-9]+\n'"$term"$'\n[and]\na.b' expect 1 "a line with a fixed and a re: term" "$t"
has "two terms: one hit" "private-term 1"
t=$(tree special)
printf 'a-b x\n' >"$t/d.txt"
KRISHIV_SCRUB_TERMS=$'a.b\n(x' expect 0 "a fixed term's special characters are literal" "$t"

# A path that contains a term is shown hashed, everywhere.
t=$(tree path)
mkdir -p "$t/notes-$term"
printf 'ADR''S\n%s\n' "$repo_name" >"$t/notes-$term/f.md"
KRISHIV_SCRUB_TERMS="$term" expect 1 "term in a path" "$t"
has "term in a path: hashed" "path hash "
has "term in a path: the path itself counts" "private-term in the path"
lacks "term in a path: never the path" "$term"
t=$(tree docpath)
mkdir -p "$t/handoff""s"
printf 'fine\n' >"$t/handoff""s/x.md"
KRISHIV_SCRUB_TERMS="$term" expect 1 "a private-doc folder in the tree" "$t"
has "private-doc folder: named" "in the path"
t=$(tree opspath)
mkdir -p "$t/ops"
printf 'fine\n' >"$t/ops/""x.md"
KRISHIV_SCRUB_TERMS="$term" expect 1 "an ops/ folder in the tree" "$t"
has "ops folder: named" "ops/""x.md: private-doc or private-repo in the path"
t=$(tree pathonce)
mkdir -p "$t/handoff""s/$term"
printf 'fine\n' >"$t/handoff""s/$term/y.md"
KRISHIV_SCRUB_TERMS="$term" expect 1 "a path with a term in a private-doc folder" "$t"
has "path with both: counted once" "private-path 1"

# Which files: ignored and deleted files are not in the tree, untracked ones are; binary files are skipped.
t=$(tree files)
printf 'secret.txt\n' >"$t/.gitignore"
printf '%s\n' "$repo_name" >"$t/secret.txt"
printf '\0\001%s\n' "$repo_name" >"$t/blob.bin"
KRISHIV_SCRUB_TERMS="$term" expect 0 "ignored and binary files skipped" "$t"
has "binary file: counted as skipped" "skipped as binary 1"
lacks "binary file: not listed by default" "blob.bin"
KRISHIV_SCRUB_LIST_SKIPPED=1 KRISHIV_SCRUB_TERMS="$term" expect 0 "skipped files listed on request" "$t"
has "skipped list: names the file" "blob.bin: skipped, binary"
printf '%s\n' "$repo_name" >"$t/gone.md"
git -C "$t" add gone.md
rm "$t/gone.md"
KRISHIV_SCRUB_TERMS="$term" expect 0 "a deleted tracked file is not in the tree" "$t"
printf '%s\n' "$repo_name" >"$t/new.md"
KRISHIV_SCRUB_TERMS="$term" expect 1 "an untracked file counts" "$t"

# Outside a git work tree (an exported tree before its first commit): every file but .git.
t="$dir/plain"
mkdir -p "$t/.git" "$t/sub dir"
printf '%s\n' "$repo_name" >"$t/.git/config"
printf 'a:b\n%s\n' "$note" >"$t/sub dir/x:y.txt"
KRISHIV_SCRUB_TERMS="$term" GIT_CEILING_DIRECTORIES="$dir" expect 1 "plain folder, path with a space and a colon" "$t"
has "plain folder: where" "sub dir/x:y.txt:2: private-note"
has "plain folder: count line" "public-scrub-check: private-note 1"
lacks "plain folder: .git is not searched" "private-repo 1"

# An exported tree inside an ignored folder of another repository is searched file by file, not by that repository's
# (empty) git list; no ceiling variable here.
p="$dir/parent"
git init -q "$p"
printf 'export/\n' >"$p/.gitignore"
mkdir -p "$p/export"
printf '%s\n%s\n' "$repo_name" "$term" >"$p/export/a.md"
KRISHIV_SCRUB_TERMS="$term" expect 1 "an export in an ignored folder of a repository" "$p/export"
has "ignored export: private-repo found" "a.md:1: private-repo"
has "ignored export: term found" "a.md:2: private-term"

# --help prints the whole header: the usage and the exit codes (a header edit cannot cut them off again).
"$script" --help >"$dir/out" 2>&1
has "help: usage" "Usage:"
has "help: exit codes" "Exit 0 clean"
lacks "help: stops before the code" "set -euo"

# A term that matches the empty string marks every line: refused.
t=$(tree empty-match)
KRISHIV_SCRUB_TERMS="re:x*" expect 2 "a re: term matching the empty string" "$t"

# Symbolic links are never followed, but their target text is searched, in both modes; a dangling link and a link
# to a folder included.
links() {
  local t=$1
  printf 'clean\n' >"$t/a.md"
  mkdir -p "$t/real"
  printf 'clean\n' >"$t/real/f.md"
  ln -s "../../$repo_name/ops" "$t/notes"
  ln -s "$home/x" "$t/dang"
  ln -s "real" "$t/folder"
  ln -s "real/f.md" "$t/ok-link"
}
t=$(tree links-git)
links "$t"
git -C "$t" add -A
KRISHIV_SCRUB_TERMS="$term" expect 1 "git tree: link targets searched" "$t"
has "git links: private repo in a target" "notes: private-repo in the link target"
has "git links: home path in a dangling target" "dang: home-path in the link target"
lacks "git links: a clean link is no hit" "ok-link:"
lacks "git links: a folder link is no hit" "folder:"
t="$dir/links-plain"
mkdir -p "$t"
links "$t"
KRISHIV_SCRUB_TERMS="$term" GIT_CEILING_DIRECTORIES="$dir" expect 1 "plain folder: link targets searched" "$t"
has "plain links: private repo in a target" "notes: private-repo in the link target"
has "plain links: home path in a dangling target" "dang: home-path in the link target"
t="$dir/links-term"
mkdir -p "$t"
printf 'clean\n' >"$t/a.md"
ln -s "$term/x" "$t/t-link"
KRISHIV_SCRUB_TERMS="$term" GIT_CEILING_DIRECTORIES="$dir" expect 1 "a private term in a link target" "$t"
has "term link: reported" "private-term in the link target"
lacks "term link: the term is not printed" "$term"

# The hosted runner's home may be named where it starts a path; the paths are built from parts.
H="/""home" U="/""Users"
runners=0
runner_case() {
  local want=$1 label=$2 line=$3 t
  runners=$((runners + 1))
  t=$(tree "runner$runners")
  printf '%s\n' "$line" >"$t/b.md"
  KRISHIV_SCRUB_TERMS="$term" expect "$want" "$label" "$t"
}
runner_case 0 "the hosted runner's temp folder" "Read($H/runner/work/_temp/**)"
runner_case 1 "a longer user name than runner" "$H/runnerx/y"
runner_case 1 "the runner's home and a user's home on one line" "a $H/runner/ b $H/bob/c"
runner_case 1 "a user's home right after the runner's" "$H/runner/$H/alice/"
runner_case 1 "the runner's home inside a macOS home" "${U}$H/runner/x"
runner_case 1 "a path that goes up from the runner's home" "$H/runner/../alice/x"
t=$(tree runnerlink)
ln -s "$H/runner/x" "$t/r"
KRISHIV_SCRUB_TERMS="$term" expect 0 "a link into the hosted runner's home" "$t"

# A home folder itself: a link to it, and the path at a line end.
t=$(tree homeend)
ln -s "/""home/someone" "$t/h"
printf 'cd %s\n' "/""Users/someone" >"$t/b.md"
KRISHIV_SCRUB_TERMS="$term" expect 1 "a home folder at a target end and a line end" "$t"
has "home folder: link target" "h: home-path in the link target"
has "home folder: line end" "b.md:1: home-path"

# This repository's own copy of the script and of this test are clean.
for f in public-scrub-check.sh public-scrub-check-test.sh; do
  t="$dir/self-$f"
  mkdir -p "$t"
  cp "$root/.github/scripts/$f" "$t/"
  KRISHIV_SCRUB_TERMS="$term" GIT_CEILING_DIRECTORIES="$dir" expect 0 "$f passes itself" "$t"
done

[ "$fails" = 0 ] || { echo "$fails cases failed"; exit 1; }
echo "public-scrub-check-test: all cases pass"
