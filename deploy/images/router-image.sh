#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds and pushes the krishiv-router image and prints its reference by digest:
# `ghcr.io/krishivai/krishiv-router@sha256:<index digest>`, a multi-arch index of linux/amd64 and linux/arm64.
# release.yml's `images` job runs it. As platformd-image.sh: it compiles nothing and needs no Docker daemon.
#
#   base     the distroless cc-debian12 digest platformd-image.sh pins
#   layer 0  the Debian security updates the base does not have yet (base-fixes.sh)
#   layer 1  /usr/local/bin/krishiv-router (0755) and /usr/share/doc/krishiv-platform/{LICENSE,LICENSE-APACHE,NOTICE}
#   layer 2  /var/lib/krishiv-router, for the snapshot file
#   config   user 65533:65532: its own uid, which platformd requires of a router (KRISHIV_PROGRAMS_ROUTER_UID), and
#            platformd's group, which may open the program socket; workdir /var/lib/krishiv-router; entrypoint
#            krishiv-router; command `--config /etc/krishiv/router.toml` (the operator mounts that file)
#
# Usage: CRANE=<crane> SOURCE_DATE_EPOCH=<seconds> router-image.sh REPO VERSION REVISION BIN_DIR
# BIN_DIR holds amd64/krishiv-router and arm64/krishiv-router. LICENSE, LICENSE-APACHE and NOTICE come from the working
# folder (the repository root). crane must already be logged in to the registry.
set -euo pipefail

repo="${1:?usage: router-image.sh REPO VERSION REVISION BIN_DIR}"
version="${2:?version}"
revision="${3:?revision}"
bin_dir="${4:?bin dir}"
crane="${CRANE:?CRANE names the crane binary}"
epoch="${SOURCE_DATE_EPOCH:?SOURCE_DATE_EPOCH is the commit time}"
base="gcr.io/distroless/cc-debian12@sha256:e5d81ddde149641e2a9ba55be4545bc125c67de07508b03ba4c22e6eb0ded5aa"

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/router-image.XXXXXX")
trap 'rm -rf "$work"' EXIT
die() { echo "router-image.sh: $*" >&2; exit 1; }
# The script reads what crane printed, never a tag back (as platformd-image.sh).
pushed() { [[ "$1" =~ ^"$repo"@sha256:[0-9a-f]{64}$ ]] || die "crane printed '$1', not $repo@sha256:<digest>"; }
umask 022
layer() { # tar options: byte-stable for the same files
  tar --sort=name --mtime="@$epoch" --numeric-owner --format=posix \
    --pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime "$@"
}

manifests=() want=()
for arch in amd64 arm64; do
  bin="$bin_dir/$arch/krishiv-router"
  [ -f "$bin" ] || die "no $bin"
  root="$work/$arch/root"
  install -D -m 0755 "$bin" "$root/usr/local/bin/krishiv-router"
  install -d -m 0755 "$root/usr/share/doc/krishiv-platform"
  install -m 0644 LICENSE LICENSE-APACHE NOTICE "$root/usr/share/doc/krishiv-platform/"
  layer --owner=0 --group=0 -C "$root" -cf "$work/$arch/files.tar" usr
  install -d -m 0755 "$work/$arch/state/var/lib/krishiv-router"
  # Only the folder itself: /var and /var/lib keep the base image's entries.
  layer --owner=65533 --group=65532 -C "$work/$arch/state" -cf "$work/$arch/state.tar" var/lib/krishiv-router

  "$(dirname "$0")/base-fixes.sh" "$base" "$arch" "$work/$arch/fixes.tar"

  ref="$repo:$version-$arch"
  appended=$("$crane" append --platform "linux/$arch" -b "$base" -f "$work/$arch/fixes.tar" -f "$work/$arch/files.tar" \
    -f "$work/$arch/state.tar" -t "$ref")
  pushed "$appended"
  image=$("$crane" mutate "$appended" -t "$ref" --entrypoint /usr/local/bin/krishiv-router \
    --cmd=--config,/etc/krishiv/router.toml --user 65533:65532 --workdir /var/lib/krishiv-router \
    -l org.opencontainers.image.title=krishiv-router \
    -l "org.opencontainers.image.description=Krishiv router: SNI pass-through to compute members" \
    -l org.opencontainers.image.source=https://github.com/KrishivAI/krishiv-platform \
    -l org.opencontainers.image.licenses=AGPL-3.0-only \
    -l "org.opencontainers.image.version=$version" \
    -l "org.opencontainers.image.revision=$revision")
  pushed "$image"
  digest=${image#*@}
  config=$("$crane" config "$repo@$digest")
  [ "$(jq -r '.os + "/" + .architecture' <<<"$config")" = "linux/$arch" ] || die "$ref is not linux/$arch"
  [ "$(jq -c '[.config.Entrypoint, .config.Cmd, .config.User, .config.WorkingDir]' <<<"$config")" \
    = '[["/usr/local/bin/krishiv-router"],["--config","/etc/krishiv/router.toml"],"65533:65532","/var/lib/krishiv-router"]' ] \
    || die "$ref has the wrong entrypoint, command, user or workdir"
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
