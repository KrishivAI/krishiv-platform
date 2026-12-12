#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Cases for check-ai-attribution.sh and .githooks/commit-msg. Run from anywhere in the repository; CI runs it in
# the policy job. Exit 1 when a case gives the wrong answer.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
script="$root/.github/scripts/check-ai-attribution.sh"
hook="$root/.githooks/commit-msg"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
fails=0
robot=$(printf '\360\237\244\226')

# The hook also runs check-identity.sh, which reads the author and committer from `git var`: the hook cases set one
# of the pairs and read no outside config, so the runner's own identity decides nothing (Fable 085569f, finding 1).
pair='gopal tathe <44522021+techgopal@users.noreply.github.com>'
ident=$pair

# expect WANT RUNNER LABEL TEXT: WANT is pass or fail; RUNNER is the script or the hook.
expect() {
  local want=$1 runner=$2 label=$3 got email=${ident##*<}
  email=${email%>}
  printf '%s\n' "$4" >"$dir/msg"
  if [ "$runner" = "$hook" ]; then
    if GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 \
      GIT_AUTHOR_NAME="${ident% <*}" GIT_AUTHOR_EMAIL="$email" \
      GIT_COMMITTER_NAME="${ident% <*}" GIT_COMMITTER_EMAIL="$email" \
      "$hook" "$dir/msg" >/dev/null 2>&1; then got=pass; else got=fail; fi
  elif "$script" --message-file "$dir/msg" >/dev/null 2>&1; then got=pass; else got=fail; fi
  if [ "$got" != "$want" ]; then
    echo "FAIL ($label): want $want, got $got" >&2
    fails=1
  fi
}

scissors='# ------------------------ >8 ------------------------'

# The script.
expect pass "$script" "plain subject" "fix: tidy"
expect pass "$script" "a line that describes the rule (5020d05)" \
  "- check-ai-attribution: \`generated with\` needs a trailing boundary, so the words in a sentence pass"
expect pass "$script" "regenerated with" "docs: regenerated with the generator"
expect pass "$script" "generated without" "build: generated without network access"
expect pass "$script" "human co-author" "fix: x

Co-Authored-By: Jane Doe <jane@example.com>"
expect pass "$script" "whole word: Museum" "docs: the Museum example"
expect fail "$script" "the real footer" "fix: x

$robot Generated with [Claude Code](https://claude.com/claude-code)"
expect fail "$script" "footer without emoji" "Generated with Claude Code"
expect fail "$script" "footer as a list item" "- Generated with an assistant"
expect fail "$script" "assistant named after the phrase" "fix: this was generated with Copilot"
expect fail "$script" "assistant co-author" "Co-Authored-By: Claude <noreply@anthropic.com>"
expect fail "$script" "bot co-author" "Co-Authored-By: x[bot] <1+x[bot]@users.noreply.github.com>"
expect fail "$script" "session line" "Claude-Session: abc"
# Assistants added after Fable fa3f2e4 (nit 3): one co-author case each, and the prose form for ChatGPT.
for name in ChatGPT Codex Cursor Grok "Devin AI" devin-ai Aider Llama Mistral; do
  expect fail "$script" "assistant co-author $name" "fix: x

Co-Authored-By: $name <noreply@example.com>"
done
expect fail "$script" "ChatGPT after the phrase" "fix: generated with ChatGPT"
expect pass "$script" "a person named Devin" "fix: x

Co-Authored-By: Devin Smith <devin@example.com>"
expect pass "$script" "whole word: cursors" "fix: the editor's cursors"
expect pass "$script" "an everyday word after the phrase (Fable 085569f, nit 3)" \
  "docs: page list generated with cursor pagination"
expect fail "$script" "an assistant after the phrase" "docs: page list generated with Copilot"
expect fail "$script" "an everyday-word assistant as co-author" "fix: x

Co-Authored-By: Cursor <cursoragent@cursor.com>"
expect fail "$script" "robot emoji" "fix: $robot"

# The hook: only what git records counts.
expect pass "$hook" "matching diff line below the scissors" "fix: tidy

$scissors
diff --git a/x b/x
+# robot rule: \"Generated with\" as its own words $robot"
expect fail "$hook" "matching line above the scissors" "fix: tidy

Generated with Claude Code
$scissors
+ok"
# A comment line is recorded with -m / -F and the hook cannot tell, so it counts (Fable fa3f2e4, nit 2).
expect fail "$hook" "matching comment line" "fix: tidy
# Generated with Claude Code"
expect pass "$hook" "git's template comment lines" "fix: tidy

# Please enter the commit message for your changes. Lines starting
# with '#' will be ignored, and an empty message aborts the commit.
#
# On branch pf0/x
# Changes to be committed:
#	modified:   .github/scripts/check-ai-attribution.sh"
expect pass "$hook" "a staged file name in git's status lines" "docs: update examples

# Changes to be committed:
#	new file:   Generated with ChatGPT.txt
#	Generated with Claude Code.md"
# The hook's second check has a case of its own: an identity outside the pairs is refused.
ident='runner <runner@example.com>'
expect fail "$hook" "an identity outside the pairs" "fix: tidy"
ident=$pair

[ "$fails" -eq 0 ] && echo "check-ai-attribution: all cases pass"
exit "$fails"
