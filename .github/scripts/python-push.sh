#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds one of our Python images for amd64 and arm64 (deploy/images/python-image.sh: no container runs) and pushes it as
# REPO:VERSION. crane prints the digest it pushed; it has to be the digest of the layout the script wrote. Prints the
# image by digest. release.yml pushes to GHCR, release-rehearsal.yml to a registry of its own job.
# Usage: CRANE=<crane> UV=<uv> SOURCE_DATE_EPOCH=<seconds> python-push.sh OUT IMAGE REPO VERSION REVISION BIN_DIR
set -euo pipefail

usage="usage: python-push.sh OUT IMAGE REPO VERSION REVISION BIN_DIR"
out="${1:?$usage}"
image="${2:?$usage}"
repo="${3:?$usage}"
version="${4:?$usage}"
revision="${5:?$usage}"
bin_dir="${6:?$usage}"
crane="${CRANE:?CRANE names the crane binary}"
here=$(cd "$(dirname "$0")" && pwd)

digest=$("$here/../../deploy/images/python-image.sh" "$out" "$image" "krishiv-$image:release" "$version" "$revision" "$bin_dir")
pushed=$("$crane" push "$out" "$repo:$version" --index)
[ "$pushed" = "$repo@$digest" ] || { echo "::error::crane pushed '$pushed', the layout is $digest" >&2; exit 1; }
echo "$pushed"
