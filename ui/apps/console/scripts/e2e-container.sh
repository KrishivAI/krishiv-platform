#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Runs the Playwright suite (policy, U6 page gates and the screenshot gate) in the pinned Playwright image on the
# files `pnpm build` made, with no network, so pictures and fonts match on every machine. `--update` rewrites
# tests/screens/ (commit the pictures with the change that moved them); other arguments go to `playwright test`.
# `--stop` (the workflow's always() step) kills any container this job (and shard) of the CI run left behind,
# never another shard's.
# With KRISHIV_E2E_SETUP_LINK (crates/platformd/tests/console_on_engine.rs sets it) it runs playwright.engine.config.ts
# instead, against the platformd that link names on this machine's loopback: that run alone gets the host's network.
set -euo pipefail
IMAGE="mcr.microsoft.com/playwright:v1.65.1-noble@sha256:1507cbfc550a63a6b7396791ca4f00df17beb56342d2447b3f106c306f525579"
console="$(cd "$(dirname "$0")/.." && pwd)"
ui="$(cd "$console/../.." && pwd)"
# A user without access to the system socket (the vps2 runner) uses its own rootless daemon when it has one.
rootless_sock="/run/user/$(id -u)/docker.sock"
if [[ -z "${DOCKER_HOST:-}" && ! -w /var/run/docker.sock && -S "$rootless_sock" ]]; then
  export DOCKER_HOST="unix://$rootless_sock"
fi
# Containers are named per CI run, so a cancelled job's container can be found and stopped: a killed `docker run`
# client leaves its container running, and it would keep writing reports into the next job's checkout.
# The run, the job and the shard (E2E_SHARD, set by the sharded job): shards of one run can share a Docker host,
# and one shard's `--stop` must not kill another's container.
run_prefix="e2e-${GITHUB_RUN_ID:-local}-${GITHUB_JOB:-job}-${E2E_SHARD:-0}-"
if [[ "${1:-}" == "--stop" ]]; then
  [[ -n "${GITHUB_RUN_ID:-}" ]] || { echo "--stop is for CI (GITHUB_RUN_ID unset)" >&2; exit 1; }
  # A container that ends between `ps` and `kill` makes `kill` fail; that is not an error here.
  docker ps -q --filter "name=^$run_prefix" | xargs -r docker kill >/dev/null 2>&1 || true
  exit 0
fi
args=()
for a in "$@"; do
  if [[ "$a" == "--update" ]]; then args+=(--update-snapshots); else args+=("$a"); fi
done
[[ -f "$console/build/csp-script-hashes.json" ]] || { echo "run pnpm build first" >&2; exit 1; }
# Under rootless Docker, uid 0 in the container is this user on the host (with no capabilities), so the reports
# it writes into the checkout stay this user's; any other uid maps to a subordinate id that cannot write there.
user="$(id -u):$(id -g)"
if ! options="$(docker info --format '{{.SecurityOptions}}' 2>&1)"; then
  echo "no Docker daemon reached (DOCKER_HOST=${DOCKER_HOST:-unset}): $options" >&2
  exit 1
fi
if grep -q rootless <<<"$options"; then user="0:0"; fi
network=(--network none)
if [[ -n "${KRISHIV_E2E_SETUP_LINK:-}" ]]; then
  network=(--network host -e KRISHIV_E2E_SETUP_LINK)
  args+=(--config playwright.engine.config.ts)
fi
name="${run_prefix}${GITHUB_RUN_ATTEMPT:-1}-$$"
trap 'docker kill "$name" >/dev/null 2>&1 || true' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
# In the background with `wait`: bash runs a trap only after a foreground child ends, so a signal would wait for
# the whole suite; `wait` returns at once and the EXIT trap stops the container. This serves local `timeout` and
# Ctrl-C runs: on a cancelled CI job the runner signals only the step's outer shell, which waits for this script,
# so there the workflow's always() step (`--stop`) is what stops the container.
docker run --rm --name "$name" "${network[@]}" --cap-drop ALL --security-opt no-new-privileges --shm-size=1g --user "$user" -e HOME=/tmp -e CI=1 -e KRISHIV_SCREENSHOTS=1 \
  -v "$ui:$ui" -w "$console" "$IMAGE" node_modules/.bin/playwright test "${args[@]}" &
wait "$!"
