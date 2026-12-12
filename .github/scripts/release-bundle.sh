#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Assembles the dry-run release bundle (RELEASING.md). Publishes, tags and signs nothing, and leaves the checkout
# as it was. Usage: release-bundle.sh <version> <dir>
#   <dir>/bin/ holds the built binaries, named platformd-linux-<arch>, one per arch in $RELEASE_ARCHES (default
#   "x86_64 aarch64"). The script adds to <dir>: the binaries, a CycloneDX SBOM per binary, compat.json, the
#   CHANGELOG.md this release would have, DRY-RUN.txt and SHA256SUMS over all of them. Needs cargo-cyclonedx on
#   PATH. Unsigned on purpose: a private repository on the Team plan has no build attestations (EP5); the
#   attestation step arrives with the owner's approval to publish.
set -euo pipefail

version="${1:?usage: release-bundle.sh <version> <dir>}"
dir="${2:?usage: release-bundle.sh <version> <dir>}"
arches="${RELEASE_ARCHES:-x86_64 aarch64}"
root="$(git rev-parse --show-toplevel)"
cd "$root"

fail() { echo "::error::$*" >&2; exit 1; }
[ -d "$dir/bin" ] || fail "no $dir/bin with the built binaries"
out="$(cd "$dir" && pwd)/bundle"
rm -rf "$out"
mkdir -p "$out"

# GH_TOKEN (read-only: contents, checks) goes to release-check alone, which reads the commit's checks; the
# build scripts that cargo-cyclonedx and the other xtask runs start never see it. xtask is built first without the
# token and its binary then runs with it, so no build script of a cold build inherits it either.
gh_token="${GH_TOKEN:-}"
unset GH_TOKEN
xtask_bin="$(cargo build --quiet --package xtask --message-format=json-render-diagnostics |
  jq -r 'select(.reason == "compiler-artifact" and .target.name == "xtask" and .executable != null) | .executable')"
[ -x "$xtask_bin" ] || fail "cargo build gave no xtask binary"
GH_TOKEN="$gh_token" "$xtask_bin" release-check "$version"

for arch in $arches; do
  f="platformd-linux-$arch"
  [ -s "$dir/bin/$f" ] || fail "missing $dir/bin/$f"
  cp "$dir/bin/$f" "$out/$f"
  chmod 0755 "$out/$f"
done

# One SBOM per shipped binary. The dependency set is the same on both arches today (no target-specific
# dependencies); the SBOM records the crate graph, not the target.
# cargo cyclonedx writes one file per workspace member, next to its manifest; they are removed on exit. A file of
# that name the run did not write would be overwritten and then deleted, so one already there stops the run first.
stale="$(find crates xtask -name "platformd-sbom.cdx.json" 2>/dev/null)"
[ -z "$stale" ] || fail "remove the SBOM files this run did not write first: ${stale//$'\n'/ }"
trap 'find crates xtask -name "platformd-sbom.cdx.json" -delete 2>/dev/null || true' EXIT
cargo cyclonedx --format json --spec-version 1.5 --override-filename platformd-sbom.cdx -q
[ -s crates/platformd/platformd-sbom.cdx.json ] || fail "cargo cyclonedx wrote no SBOM for platformd"
for arch in $arches; do
  cp crates/platformd/platformd-sbom.cdx.json "$out/platformd-linux-$arch.cdx.json"
done

cp compat.json "$out/compat.json"
cargo xtask changelog-fold --version "$version" --date "$(date -u +%F)" --out "$out/CHANGELOG.md"

{
  echo "Krishiv platform $version: release dry run"
  echo "commit $(git rev-parse HEAD)"
  echo "built $(date -u +%FT%TZ)"
  case "$version" in
    *-*) echo "A pre-release ($version): a dry run of the release process, not a release." ;;
  esac
  echo "Not signed and not published: a private repository has no build attestations (EP5)."
} > "$out/DRY-RUN.txt"

# Every file of the bundle but the sums file, NUL-separated so a name with a space stays one name.
# shellcheck disable=SC2094 # SHA256SUMS is a name find leaves out, not a file the pipeline reads
(cd "$out" && find . -maxdepth 1 -type f ! -name SHA256SUMS ! -name '.*' -printf '%P\0' | LC_ALL=C sort -z \
  | xargs -0 -r sha256sum -- > SHA256SUMS && cat SHA256SUMS)
echo "bundle: $out"
