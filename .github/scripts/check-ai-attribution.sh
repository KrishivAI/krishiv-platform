#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright 2026 Krishiv authors
# Owner rule: no AI attribution anywhere. Rejects text that carries it:
#   - `Co-Authored-By:` lines naming an AI or assistant (Claude, Anthropic,
#     noreply@anthropic.com, opencode, ChatGPT, GPT, OpenAI, Codex, Copilot,
#     Cursor, Gemini, Grok, Devin AI, Aider, Llama, Mistral, Kimi, GLM, Muse,
#     Meta AI, DeepSeek, Qwen) or a bot (`[bot]` noreply address); Devin only
#     as "Devin AI" / "devin-ai", since Devin is also a person's name;
#   - `Claude-Session:` lines, a "Generated with" footer (line start, or an
#     assistant's name after it on the line), and the robot emoji.
# Matching is case-insensitive and whole-word for names (so "Museum" passes)
# and for "Generated with" (so "regenerated with the generator", "generated
# without network access" and a sentence that quotes the phrase pass).
# Human co-authors pass this check; check-identity.sh holds every co-author
# to the pairs of .github/commit-identities.
#   check-ai-attribution.sh --message-file FILE   commit-msg hook
#   check-ai-attribution.sh BASE HEAD             CI: every non-merge commit in
#                                                 BASE..HEAD, plus PR_TITLE and
#                                                 PR_BODY when those are set
set -euo pipefail

coauthor_names='(^|[^a-z])(claude|anthropic|noreply@anthropic\.com|opencode|chatgpt|gpt|openai|codex|copilot|cursor|gemini|grok|devin ai|devin-ai|aider|llama|mistral|kimi|glm|muse|meta ai|deepseek|qwen)([^a-z]|$)|\[bot\]'
# "Generated with" counts as a footer, not as a phrase: at the start of a line (after spaces, list marks or an
# emoji), or anywhere when an assistant's name follows it on the same line. A line that describes the rule ("- the
# check: `generated with` needs a boundary") passes. The names after the phrase are the shorter list: words of
# everyday prose (cursor, llama, mistral, muse, aider) would refuse "page list generated with cursor pagination"
# (Fable 085569f, nit 3); as co-authors they still count.
phrase_names='(^|[^a-z])(claude|anthropic|noreply@anthropic\.com|opencode|chatgpt|gpt|openai|codex|copilot|gemini|grok|devin ai|devin-ai|kimi|meta ai|deepseek|qwen)([^a-z]|$)|\[bot\]'
footer_pattern="^[^[:alnum:]]*generated with([^a-z]|$)|(^|[^a-z])generated with([^a-z].*)?(${phrase_names})"
text_pattern="^[[:space:]]*co-authored-by:.*(${coauthor_names})|^[[:space:]]*claude-session:|${footer_pattern}"
robot='🤖'

# check_text LABEL TEXT: prints each offending line, returns 1 when there is one.
check_text() {
  local label=$1 text=$2 hits
  hits=$({
    printf '%s\n' "$text" | grep -inE "$text_pattern" || true
    printf '%s\n' "$text" | grep -nF "$robot" || true
  })
  [ -z "$hits" ] && return 0
  while IFS= read -r hit; do
    [ -n "$hit" ] && echo "ai-attribution: $label line ${hit%%:*}: ${hit#*:}" >&2
  done <<< "$hits"
  echo "ai-attribution: remove the AI attribution above (no AI attribution anywhere)" >&2
  return 1
}

if [ "${1:-}" = "--message-file" ] && [ $# -eq 2 ]; then
  text=$(cat "$2" 2>/dev/null) || {
    echo "ai-attribution: cannot read message file: $2" >&2
    exit 1
  }
  check_text "commit message" "$text" && echo "ai-attribution: OK (commit message)"
  exit $?
elif [ $# -ne 2 ]; then
  echo "usage: $0 --message-file FILE | BASE HEAD" >&2
  exit 2
fi

base=$1
head=$2
bad=0
revs=$(git rev-list --no-merges "$base..$head" 2>/dev/null) || {
  echo "ai-attribution: cannot list commits in range $base..$head" >&2
  exit 1
}
while read -r sha; do
  [ -n "$sha" ] || continue
  check_text "commit $(git rev-parse --short "$sha")" "$(git log -1 --format=%B "$sha")" || bad=1
done <<< "$revs"
if [ -n "${PR_TITLE+set}" ]; then
  check_text "PR title" "$PR_TITLE" || bad=1
fi
if [ -n "${PR_BODY+set}" ]; then
  check_text "PR body" "$PR_BODY" || bad=1
fi
[ "$bad" -eq 0 ] || exit 1
echo "ai-attribution: OK (commits $base..$head, PR title and body)"
