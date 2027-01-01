#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# report-failure.sh <title>: a failed run on main as one open issue: a comment on the open issue with exactly this
# title, or a new issue. Env: GH_TOKEN (issues: write), REPO (owner/name), RUN_URL.
set -euo pipefail

title="${1:?usage: report-failure.sh <title>}"
body="Failed: $RUN_URL"
number=$(gh issue list -R "$REPO" --state open --search "\"$title\" in:title" --json number,title |
  jq -r --arg t "$title" '[.[] | select(.title == $t) | .number][0] // empty')
if [ -n "$number" ]; then
  gh issue comment "$number" -R "$REPO" --body "$body"
else
  gh issue create -R "$REPO" --title "$title" --body "$body"
fi
