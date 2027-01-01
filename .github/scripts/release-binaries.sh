#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds the release's programs for x86_64 and aarch64 in pinned containers: the console (ui/), then the eight binaries.
# release.yml's `build` job runs it on a tag and release-rehearsal.yml runs it without one, so a tag is not its first run.
#
# Nothing of the runner's own toolchain makes bytes that ship. The console is built in a pinned Node image (its Node is
# ui/.node-version, checked first; pnpm is ui/package.json's `packageManager`, installed with npm since Node 25+ ships no
# corepack) and lands in ui/apps/console/build; node_modules goes afterwards, so a source SBOM of the workspace does not
# catalog it. The binaries are built in a pinned Rust image, with the workspace mounted read-only and the cargo home and
# target folder in WORK. Both architectures in one container: aarch64 with Debian's cross gcc and libc and the Rust
# target. Those packages come from Debian at run time (apt checks their signatures): the image digest alone does not pin
# them, so the aarch64 build is not reproducible from the digest.
# Each container ends with a trap that gives what it wrote back to the owner of the mounted folder, under a rootless and
# a rootful daemon alike, so no root-owned file is left (v0.1.0 run 49622075552 failed on one).
#
# Usage: NODE_IMAGE=<node image by digest> IMAGE=<rust image by digest> release-binaries.sh WORK
#   Run from the repository root; WORK must not exist. The binaries are WORK/target/<arch>-unknown-linux-gnu/release/.
#   On stderr: the disk space and the seconds each part took.
set -euo pipefail

work="${1:?usage: NODE_IMAGE=<image> IMAGE=<image> release-binaries.sh WORK}"
node_image="${NODE_IMAGE:?NODE_IMAGE names the pinned Node image}"
image="${IMAGE:?IMAGE names the pinned Rust image}"
for i in "$node_image" "$image"; do
  case "$i" in *@sha256:*) ;; *) echo "release-binaries.sh: an image is not by digest: $i" >&2; exit 64 ;; esac
done
[ ! -e "$work" ] || { echo "release-binaries.sh: $work exists" >&2; exit 64; }
mkdir -p "$work"
work=$(cd "$work" && pwd)
bins="platformd krishiv-logwriter krishiv-egress-proxy krishiv-sandboxd krishiv-sandbox-files krishiv-dataplane krishiv-collector krishiv-router"
measured() { echo "release-binaries.sh: $1 after ${SECONDS}s, $(df -h --output=avail "$work" | tail -n1 | tr -d ' ') of disk left" >&2; }
measured "start"

# The single quotes are for the shell in the container.
# shellcheck disable=SC2016
docker run --rm --pull=missing -v "$PWD/ui:/ui" -w /ui/apps/console -e CI=true "$node_image" sh -euc '
  trap '\''chown -R "$(stat -c %u:%g /ui)" /ui'\'' EXIT
  [ "$(node --version)" = "v$(cat /ui/.node-version)" ] || { echo "::error::image Node $(node --version), ui/.node-version $(cat /ui/.node-version)"; exit 1; }
  npm install --global --no-fund --no-audit --loglevel=error "$(node -p "require(\"/ui/package.json\").packageManager")"
  pnpm install --frozen-lockfile
  pnpm build'
find "$PWD/ui" -name node_modules -type d -prune -exec rm -rf {} +
measured "the console"

# KRISHIV_CONSOLE_REQUIRE: build.rs refuses a binary without the console's files.
# shellcheck disable=SC2016
docker run --rm --pull=missing -v "$PWD:/src:ro" -v "$work:/rel" -w /src -e KRISHIV_CONSOLE_REQUIRE=1 -e BINS="$bins" \
  -e CARGO_HOME=/rel/cargo -e CARGO_TARGET_DIR=/rel/target "$image" bash -euo pipefail -c '
    trap '\''chown -R "$(stat -c %u:%g /rel)" /rel'\'' EXIT
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
      gcc-aarch64-linux-gnu libc6-dev-arm64-cross > /dev/null
    rustup target add aarch64-unknown-linux-gnu
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
    export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
    for arch in x86_64 aarch64; do
      target="$arch-unknown-linux-gnu"
      cargo build --release --locked -p platformd --features console --target "$target"
      # The log writer of a local compute'"'"'s members (compose.yml KRISHIV_COMPUTES_LOCAL_LOG_WRITER).
      cargo build --release --locked -p krishiv-platform-computes --bin krishiv-logwriter --target "$target"
      # The program of a Docker sandbox'"'"'s egress proxy container (deploy/images/program-image.sh).
      cargo build --release --locked -p krishiv-platform-egress --bin krishiv-egress-proxy --target "$target"
      # The agent and file helper of the sandbox probe image.
      cargo build --release --locked -p krishiv-sandboxd --bins --target "$target"
      # The data plane, the collector and the compute router of their images.
      cargo build --release --locked -p krishiv-dataplane --target "$target"
      cargo build --release --locked -p krishiv-platform-collector --bin krishiv-collector --target "$target"
      cargo build --release --locked -p krishiv-router --bins --target "$target"
      # The glibc floor of RELEASING.md.
      for bin in $BINS; do
        .github/scripts/glibc-floor.sh "/rel/target/$target/release/$bin" 2.36
      done
    done'
measured "the binaries"

# x86_64 runs here; aarch64 cannot, so its ELF header names the machine (0xb7 = AArch64).
"$work/target/x86_64-unknown-linux-gnu/release/platformd"
for bin in $bins; do
  [ "$(od -An -tx1 -j18 -N1 "$work/target/aarch64-unknown-linux-gnu/release/$bin" | tr -d ' ')" = b7 ] \
    || { echo "::error::the aarch64 $bin is not an AArch64 binary"; exit 1; }
done
