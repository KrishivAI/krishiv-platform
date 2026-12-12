#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# pr-base.sh HEAD_SHA: prints the base a pull_request run is tested against, the first parent of the merge commit
# actions/checkout checked out (refs/pull/<n>/merge). The event's `pull_request.base.sha` can name an older commit
# of the base branch than the one GitHub merged onto (seen: 8412e0c while the merge was onto 75f8c45), so a
# `base...HEAD` diff from it also lists what the base gained since, as if the PR had changed it.
# Fails unless HEAD is a two-parent merge whose second parent is HEAD_SHA.
set -euo pipefail

head_sha=${1:?usage: pr-base.sh HEAD_SHA}
read -r -a parents <<<"$(git rev-list --parents -n 1 HEAD)"
if [ "${#parents[@]}" -ne 3 ] || [ "${parents[2]}" != "$head_sha" ]; then
  echo "pr-base: HEAD (${parents[0]}) is not the merge of $head_sha onto a base" >&2
  exit 1
fi
echo "${parents[1]}"
