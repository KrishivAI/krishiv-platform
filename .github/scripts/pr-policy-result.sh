#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Brings the verdict of pr-policy.yml into ci.yml's `gates-ready`, the one check the ruleset names.
#   pr-policy-result.sh pull_request   needs HEAD_SHA: `pr-policy` passed on that head
#   pr-policy-result.sh merge_group    needs GROUP_SHA, GROUP_REF and BASE_REF: for every pull request in the group, as
#                                      it is now, `pr-policy` passed on its head, and `security-review` too when it has
#                                      the label `release`
# The queue asks again because an edit or a label after the gate turned green runs pr-policy.yml alone: a red
# `pr-policy` would otherwise leave `gates-ready` green. Both need REPO and GH_TOKEN.
# Only check runs made by GitHub Actions count, the newest by id. Anything unclear fails or waits, never passes.
set -euo pipefail

poll=15       # seconds between two reads
patience=40   # reads (10 minutes) without a live run before giving up: a cancelled run is normally replaced at once

# newest CHECK SHA: the conclusion of the newest run, else its status; `none` without a run, `unknown` without an answer.
newest() {
  local runs
  runs=$(gh api --paginate "repos/$REPO/commits/$2/check-runs?check_name=$1&filter=all&per_page=100" --jq \
    '.check_runs[] | select(.app.slug == "github-actions") | "\(.id) \(.conclusion // .status)"') || { echo unknown; return; }
  if [ -z "$runs" ]; then echo none; return; fi
  sort -n <<<"$runs" | tail -n 1 | cut -d' ' -f2
}

# passed CHECK SHA WHO HELP: waits for the check's verdict; fails unless it is `success`.
passed() {
  local state idle=0
  while :; do
    state=$(newest "$1" "$2")
    echo "$3: $1 is $state"
    case "$state" in
      success) return 0 ;;
      queued | in_progress | waiting | pending | requested) idle=0 ;;
      # The job's time limit ends a wait for an API that does not answer.
      unknown) ;;
      cancelled | none)
        idle=$((idle + 1))
        if [ "$idle" -ge "$patience" ]; then
          echo "::error::$3: no finished $1 run ($state). $4"
          return 1
        fi
        ;;
      *)
        echo "::error::$3: $1 did not pass ($state). $4"
        return 1
        ;;
    esac
    sleep "$poll"
  done
}

policy_help="Fix it, wait for a green pr-policy, then re-run the failed jobs of the ci run (gh run rerun <run id> --failed)."
queue_help="Fix it, wait for a green pr-policy, then queue the pull request again."
# A re-run keeps the labels of its first event, so only a new event starts the review.
review_help="The label release needs it: convert the pull request to draft and back to ready, then queue it again."

case "${1:-}" in
  pull_request)
    passed pr-policy "${HEAD_SHA:?}" "this pull request" "$policy_help"
    ;;
  merge_group)
    base=${BASE_REF:?}
    base=${base#refs/heads/}
    [[ "${GROUP_REF:?}" =~ ^(refs/heads/)?gh-readonly-queue/.+/pr-([0-9]+)-[0-9a-f]{40}$ ]] ||
      { echo "::error::merge group branch $GROUP_REF names no pull request"; exit 1; }
    own=${BASH_REMATCH[2]}
    # Against the branch, not the group's base commit: only the last group of a merge must be green, so it answers for
    # the entries before it. The queue makes one squash commit per pull request, its title ending in `(#<number>)`.
    titles=$(gh api --paginate "repos/$REPO/compare/$base...${GROUP_SHA:?}?per_page=100" --jq \
      '.commits[].commit.message | split("\n")[0]')
    prs=()
    while IFS= read -r title; do
      [[ "$title" =~ \(#([0-9]+)\)$ ]] || { echo "::error::a commit of the group names no pull request: $title"; exit 1; }
      prs+=("${BASH_REMATCH[1]}")
    done <<<"$titles"
    [[ " ${prs[*]} " == *" $own "* ]] || { echo "::error::the group's commits do not include #$own"; exit 1; }
    for pr in "${prs[@]}"; do
      live=$(gh api "repos/$REPO/pulls/$pr" --jq '"\(.head.sha) \(any(.labels[]; .name == "release"))"')
      read -r head release <<<"$live"
      [[ "$head" =~ ^[0-9a-f]{40}$ ]] || { echo "::error::#$pr has no head commit"; exit 1; }
      passed pr-policy "$head" "#$pr" "$queue_help"
      if [ "$release" != false ]; then passed security-review "$head" "#$pr" "$review_help"; fi
    done
    ;;
  *)
    echo "usage: pr-policy-result.sh pull_request|merge_group" >&2
    exit 2
    ;;
esac
