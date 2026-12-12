#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# vps2's job-started hook (go-public, vps2 only for trusted branches). The owner installs it with the runner:
# `ACTIONS_RUNNER_HOOK_JOB_STARTED=<path to this file>` in the runner's `.env`, from a copy outside the runner's work
# folder (a job must not be able to edit its own hook). It ends any job of a pull request whose head is not a branch
# of this repository before checkout, whatever the workflow file says, so a missed `.github/` change in an approved
# fork run cannot put a stranger's code on vps2. Every other event passes: push, merge_group, schedule,
# workflow_dispatch and tags need a writer, and the ones a stranger can start (issue_comment, workflow_run...) run
# the default branch's workflow file, never the fork's. Needs `jq` on vps2; without it (or without the event file)
# every job fails, so the hook fails closed.
set -euo pipefail

event="${GITHUB_EVENT_PATH:?no GITHUB_EVENT_PATH: not started by the runner}"
repo="${GITHUB_REPOSITORY:?no GITHUB_REPOSITORY}"
head=$(jq -r '.pull_request.head.repo.full_name // empty' "$event")
if jq -e 'has("pull_request")' "$event" > /dev/null && [ "$head" != "$repo" ]; then
  echo "vps2 refuses this job: pull request head ${head:-<none>} is not $repo (fork pull requests run on GitHub-hosted runners)" >&2
  exit 1
fi
