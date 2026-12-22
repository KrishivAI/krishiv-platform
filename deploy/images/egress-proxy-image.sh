#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds and pushes the image of the sandboxes' egress proxy (KRISHIV_SANDBOXES_DOCKER_PROXY_IMAGE) and prints its
# reference by digest: a multi-arch index of linux/amd64 and linux/arm64. release.yml's `images` job runs it. As
# platformd-image.sh, it compiles nothing and needs no Docker daemon: crane appends two layers to the same pinned
# distroless base.
# layer 0 the Debian security updates the base does not have yet (base-fixes.sh)
# layer 1 /usr/local/bin/krishiv-egress-proxy (0755; KRISHIV_SANDBOXES_DOCKER_PROXY_PROGRAM) and
# /usr/share/doc/krishiv-platform/{LICENSE,LICENSE-APACHE,NOTICE}, owned by root
# config user 65532:65532, workdir /, entrypoint the program, OCI labels. The backend sets the user, the program and
# its `--state` argument itself and mounts a volume for the state, so the image holds no folder for it.
# Each architecture's image is pushed as `<repo>:<version>-<arch>` first; the index is `<repo>:<version>`.
# Usage: CRANE=<crane> SOURCE_DATE_EPOCH=<seconds> egress-proxy-image.sh REPO VERSION REVISION BIN_DIR
# BIN_DIR holds <arch>/krishiv-egress-proxy for amd64 and arm64; LICENSE, LICENSE-APACHE and NOTICE come from the
# working folder (the repository root). crane must already be logged in to the registry.
set -euo pipefail

repo="${1:?usage: egress-proxy-image.sh REPO VERSION REVISION BIN_DIR}"
version="${2:?version}"
revision="${3:?revision}"
bin_dir="${4:?bin dir}"
crane="${CRANE:?CRANE names the crane binary}"
epoch="${SOURCE_DATE_EPOCH:?SOURCE_DATE_EPOCH is the commit time}"
base="gcr.io/distroless/cc-debian12@sha256:e5d81ddde149641e2a9ba55be4545bc125c67de07508b03ba4c22e6eb0ded5aa"
program=/usr/local/bin/krishiv-egress-proxy

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/egress-proxy-image.XXXXXX")
trap 'rm -rf "$work"' EXIT
die() { echo "egress-proxy-image.sh: $*" >&2; exit 1; }
# Only what crane says it pushed is read back, never a tag, which someone else may have moved.
pushed() { [[ "$1" =~ ^"$repo"@sha256:[0-9a-f]{64}$ ]] || die "crane printed '$1', not $repo@sha256:<digest>"; }
umask 022

manifests=() want=()
for arch in amd64 arm64; do
  [ -f "$bin_dir/$arch/krishiv-egress-proxy" ] || die "no $bin_dir/$arch/krishiv-egress-proxy"
  root="$work/$arch/root"
  install -D -m 0755 "$bin_dir/$arch/krishiv-egress-proxy" "$root$program"
  install -d -m 0755 "$root/usr/share/doc/krishiv-platform"
  install -m 0644 LICENSE LICENSE-APACHE NOTICE "$root/usr/share/doc/krishiv-platform/"
  # Byte-stable for the same files.
  tar --sort=name --mtime="@$epoch" --owner=0 --group=0 --numeric-owner --format=posix \
    --pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime -C "$root" -cf "$work/$arch/files.tar" usr

  "$(dirname "$0")/base-fixes.sh" "$base" "$arch" "$work/$arch/fixes.tar"

  ref="$repo:$version-$arch"
  appended=$("$crane" append --platform "linux/$arch" -b "$base" -f "$work/$arch/fixes.tar" -f "$work/$arch/files.tar" \
    -t "$ref")
  pushed "$appended"
  image=$("$crane" mutate "$appended" -t "$ref" --entrypoint "$program" --user 65532:65532 --workdir / \
    -l org.opencontainers.image.title=egress-proxy \
    -l "org.opencontainers.image.description=Krishiv sandbox egress proxy" \
    -l org.opencontainers.image.source=https://github.com/KrishivAI/krishiv-platform \
    -l org.opencontainers.image.licenses=AGPL-3.0-only \
    -l "org.opencontainers.image.version=$version" \
    -l "org.opencontainers.image.revision=$revision")
  pushed "$image"
  digest=${image#*@}
  # The pushed image is the architecture it claims, and its config is the one set above.
  config=$("$crane" config "$repo@$digest")
  [ "$(jq -r '.os + "/" + .architecture' <<<"$config")" = "linux/$arch" ] || die "$ref is not linux/$arch"
  [ "$(jq -c '[.config.Entrypoint, .config.User, .config.WorkingDir]' <<<"$config")" \
    = "[[\"$program\"],\"65532:65532\",\"/\"]" ] || die "$ref has the wrong entrypoint, user or workdir"
  manifests+=(-m "$image")
  want+=("$digest linux/$arch")
done

index=$("$crane" index append "${manifests[@]}" -t "$repo:$version")
pushed "$index"
# The index is exactly the images checked above, one per architecture.
jq -e --argjson want "$(printf '%s\n' "${want[@]}" | jq -R . | jq -sc 'sort')" \
  '(.manifests | length) == 2 and ([.manifests[] | .digest + " " + .platform.os + "/" + .platform.architecture] | sort) == $want' \
  <<<"$("$crane" manifest "$index")" > /dev/null || die "$index is not the index of the images checked above"
echo "$index"
