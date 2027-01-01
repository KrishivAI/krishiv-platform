#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Takes the engine this repository pins (engine-version.toml) out of its signed image, as a release does, and names
# it to the job's later steps as KRISHIV_PLATFORM_TEST_ENGINE. Needs GH_TOKEN with `packages: read`.
set -euo pipefail
image=ghcr.io/krishivai/krishiv
repo=KrishivAI/krishiv-engine
CRANE="$(.github/scripts/ci-tool.sh crane)"
export CRANE
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' engine-version.toml)
digest=$("$CRANE" digest "$image:$version")
gh attestation verify "oci://$image@$digest" -R "$repo" --bundle-from-oci \
  --signer-workflow "$repo/.github/workflows/publish-docker.yml" --source-ref "refs/tags/v$version"
deploy/images/engine-files.sh "$image@$digest" "$RUNNER_TEMP/engine"
engine="$RUNNER_TEMP/engine/amd64/krishiv"
"$engine" --version
echo "KRISHIV_PLATFORM_TEST_ENGINE=$engine" >> "$GITHUB_ENV"
