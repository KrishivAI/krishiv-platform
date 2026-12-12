#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Builds the platformd image's sample bundle (deploy/samples/build.sh) in the pinned Rust container, as release.yml
# builds platformd: tpchgen-cli at the version ci-tool.sh pins is built there with `cargo install --locked`, its
# cargo home in the job's temp folder, so nothing of the runner user's ~/.cargo or ~/.rustup makes bytes that ship
# (findings 1 and 2). Then deploy/samples/check.sh checks the result. release.yml's `images` job runs it before the
# image; release-bundle.yml's dry run runs it too, so the first tag is not its first run. The bundle is data, so the
# container's glibc does not matter. Usage: IMAGE=<rust image by digest> sample-bundle.sh OUT (run from the
# repository root; OUT must not exist)
set -euo pipefail

out="${1:?usage: IMAGE=<image> sample-bundle.sh OUT}"
image="${IMAGE:?IMAGE names the pinned Rust image}"
case "$image" in *@sha256:*) ;; *) echo "sample-bundle.sh: IMAGE is not by digest: $image" >&2; exit 64 ;; esac
[ ! -e "$out" ] || { echo "sample-bundle.sh: $out exists" >&2; exit 64; }
version=$(sed -n 's/^ *echo "tpchgen-cli \([0-9][0-9.]*\)" ;;$/\1/p' .github/scripts/ci-tool.sh)
[ -n "$version" ] || { echo "sample-bundle.sh: ci-tool.sh pins no tpchgen-cli" >&2; exit 1; }

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/sample-bundle.XXXXXX")
# What the container wrote is the runner user's under rootless Docker and root's under a rootful daemon, so the
# container clears it and the bundle is copied out, not moved: the script works with either.
cleanup() {
  docker run --rm -v "$work:/rel" "$image" rm -rf /rel/cargo /rel/tool /rel/samples >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT
docker run --rm --pull=missing -v "$PWD:/src:ro" -v "$work:/rel" -w /src -e CARGO_HOME=/rel/cargo \
  -e TPCHGEN_VERSION="$version" "$image" bash -euo pipefail -c '
    cargo install --quiet --locked --root /rel/tool "tpchgen-cli@$TPCHGEN_VERSION"
    PATH="/rel/tool/bin:$PATH" sh deploy/samples/build.sh /rel/samples'
deploy/samples/check.sh "$work/samples"
mkdir -p "$(dirname "$out")"
cp -R "$work/samples" "$out"
deploy/samples/check.sh "$out"
echo "sample bundle: $out (tpchgen-cli $version)"
