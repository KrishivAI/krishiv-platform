#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds our postgres image for amd64 and arm64 (deploy/images/postgres-image.sh: no container runs) and pushes it as
# REPO:<postgres version>-<VERSION>. crane prints the digest it pushed; it has to be the digest of the layout the script
# wrote. Prints the image by digest. release.yml pushes to GHCR, release-rehearsal.yml to a registry of its own job.
# Usage: CRANE=<crane> SOURCE_DATE_EPOCH=<seconds> postgres-push.sh OUT REPO VERSION REVISION
set -euo pipefail

out="${1:?usage: postgres-push.sh OUT REPO VERSION REVISION}"
repo="${2:?repo}"
version="${3:?version}"
revision="${4:?revision}"
crane="${CRANE:?CRANE names the crane binary}"
here=$(cd "$(dirname "$0")" && pwd)

digest=$("$here/../../deploy/images/postgres-image.sh" "$out" krishiv-postgres:release "$version" "$revision")
manifest=$(jq -r '.manifests[0].digest | ltrimstr("sha256:")' "$out/index.json")
config=$(jq -r '.config.digest | ltrimstr("sha256:")' "$out/blobs/sha256/$manifest")
pg=$(jq -r '.config.Env[] | select(startswith("PG_VERSION=")) | ltrimstr("PG_VERSION=")' "$out/blobs/sha256/$config")
[[ "${pg%%-*}" =~ ^[0-9]+\.[0-9]+$ ]] || { echo "::error::the postgres image names version '$pg'" >&2; exit 1; }
image=$("$crane" push "$out" "$repo:${pg%%-*}-$version" --index)
[ "$image" = "$repo@$digest" ] || { echo "::error::crane pushed '$image', the layout is $digest" >&2; exit 1; }
echo "$image"
