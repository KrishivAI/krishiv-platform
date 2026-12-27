#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Runs the first query of a new person in a real browser, on a running install's own console: the sample table by its
# three-part name, typed in the SQL editor (ui/apps/console/tests/live/).
#
#   SESSION_FILE=<file scan-token.sh wrote> first-query-check.sh
#
# The sample data must be installed and the default compute there (compute-check.sh). Playwright comes from the
# console's node_modules (`pnpm install`), the browser from the image e2e-container.sh pins. For a scan's own install
# only.
set -eu
session=${SESSION_FILE:?SESSION_FILE is the file scan-token.sh wrote}
console=$(cd "$(dirname "$0")/../../ui/apps/console" && pwd)
ui=$(cd "$console/../.." && pwd)
[ -f "$session" ] || { echo "first-query-check: no file $session" >&2; exit 1; }
[ -x "$console/node_modules/.bin/playwright" ] || { echo 'first-query-check: run pnpm install in ui/apps/console' >&2; exit 1; }
image=$(sed -n 's/^IMAGE="\(.*\)"$/\1/p' "$console/scripts/e2e-container.sh")
[ -n "$image" ] || { echo 'first-query-check: no image in e2e-container.sh' >&2; exit 1; }
# Rootless Docker: uid 0 in the container is this user (e2e-container.sh).
user="$(id -u):$(id -g)"
security=$(docker info --format '{{.SecurityOptions}}') || { echo 'first-query-check: docker does not answer' >&2; exit 1; }
case $security in *rootless*) user=0:0 ;; esac
docker run --rm --network host --cap-drop ALL --security-opt no-new-privileges --shm-size=1g --user "$user" \
  -e HOME=/tmp -e CI=1 -e KRISHIV_LIVE_SESSION=/session.json -e KRISHIV_LIVE_OUTPUT=/tmp/results \
  -v "$session:/session.json:ro" -v "$ui:$ui:ro" -w "$console" \
  "$image" node_modules/.bin/playwright test --config playwright.live.config.ts
echo 'first-query-check: the SQL editor reads samples.tpch.customer'
