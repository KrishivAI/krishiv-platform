#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds and pushes the platformd image of the compose form (platform 0.1 checklist R1) and prints its reference by
# digest: `ghcr.io/krishivai/platformd@sha256:<index digest>`, a multi-arch index of linux/amd64 and linux/arm64.
# release.yml's `images` job runs it. It compiles nothing and needs no Docker daemon: crane appends its layers to the
# pinned base, so the image runs the same bytes as the release archives (glibc 2.36 floor, the console compiled in).
# base distroless cc-debian12 (glibc, libgcc, no shell), pinned by the digest the engine image uses (krishiv-engine
# docker/Dockerfile), so the platform and compute images move together layer 0 the Debian security updates the base
# does not have yet (base-fixes.sh, from base-fixes.txt: pinned .debs, their files and dpkg status entries), right
# over the base, so every later layer and the scanners see the fixed libraries; an empty list gives an empty layer
# layer 1 /usr/local/bin/platformd (0755), /usr/libexec/krishiv/krishiv-logwriter (0755: the log writer of a local
# compute's members, compose.yml's KRISHIV_COMPUTES_LOCAL_LOG_WRITER, which keeps each member's output in a bounded
# ring),
# /usr/share/doc/krishiv-platform/{LICENSE,LICENSE-APACHE,NOTICE, THIRD-PARTY-NOTICES.txt} (the last from the release
# archive, the console's npm packages and fonts) and the sample bundle /usr/share/krishiv/samples
# (deploy/samples/build.sh's output, checked by deploy/samples/check.sh, and only the files SHA256SUMS lists plus
# SHA256SUMS and NOTICE are copied, so nothing unlisted ships), owned by root, read-only to the image user. compose.yml
# points KRISHIV_SAMPLES_DIR at it; the image config does not set it, because platformd refuses to start with it and no
# KRISHIV_STORAGE_ROOT layer 2 the krishiv engine a local compute's members run (compose.yml's
# KRISHIV_COMPUTES_LOCAL_ENGINE): /usr/libexec/krishiv/krishiv (0755) and its license, notice and third-party notices
# in /usr/share/doc/krishiv, taken out of the pinned engine image by release.yml after its attestation was checked;
# owned by root, read-only to the image user. Same distroless base, so it finds the same glibc layer 3
# /var/lib/krishiv, owned by 65532: a named volume mounted there starts with this owner, so the image user can write
# its state (compose.yml `krishiv-platformd:/var/lib/krishiv`), and /run/krishiv/programs (0750, the same owner) for the
# volume with the socket of the programs (compose.yml KRISHIV_LISTEN_PROGRAMS), config user 65532:65532, workdir /var/lib/krishiv,
# entrypoint /usr/local/bin/platformd, OCI labels, the engine's version as KRISHIV_COMPUTES_LOCAL_ENGINE_VERSION (set
# here and not in compose.yml, so the version always names the binary beside it) and its image as the label
# io.krishiv.engine.image. The compose healthcheck is the exec form `platformd probe --ready`, which needs no shell.
# Between layers 0 and 1 lies pg_dump and pg_restore for backups (pg-dump-layer.sh, from pg-dump-packages.txt): the programs,
# their libraries and licenses from the pinned official postgres image; KRISHIV_PG_DUMP and KRISHIV_PG_RESTORE in the
# config name them.
# Each architecture's image is pushed as `<repo>:<version>-<arch>` first; the index is `<repo>:<version>`. Layers are
# byte-stable for one commit (sorted names, numeric owners, mtime SOURCE_DATE_EPOCH). Usage: CRANE=<crane>
# SOURCE_DATE_EPOCH=<seconds> platformd-image.sh REPO VERSION REVISION BIN_DIR SAMPLES_DIR \ ENGINE_DIR ENGINE_VERSION
# ENGINE_IMAGE BIN_DIR holds <arch>/platformd and <arch>/krishiv-logwriter for amd64 and arm64, each with its
# archive's THIRD-PARTY-NOTICES.txt;
# SAMPLES_DIR is a bundle build.sh made (the same files for both architectures); LICENSE, LICENSE-APACHE and NOTICE
# come from the working folder (the repository root). ENGINE_DIR holds <arch>/krishiv and <arch>/doc/ (LICENSE, NOTICE,
# THIRD-PARTY-NOTICES.txt); ENGINE_VERSION is that engine's release and ENGINE_IMAGE the image it came from, by digest.
# crane must already be logged in to the registry.
set -euo pipefail

repo="${1:?usage: platformd-image.sh REPO VERSION REVISION BIN_DIR SAMPLES_DIR ENGINE_DIR ENGINE_VERSION ENGINE_IMAGE}"
version="${2:?version}"
revision="${3:?revision}"
bin_dir="${4:?bin dir}"
samples_dir="${5:?samples dir}"
engine_dir="${6:?engine dir}"
engine_version="${7:?engine version}"
engine_image="${8:?engine image}"
crane="${CRANE:?CRANE names the crane binary}"
epoch="${SOURCE_DATE_EPOCH:?SOURCE_DATE_EPOCH is the commit time}"
base="gcr.io/distroless/cc-debian12@sha256:e5d81ddde149641e2a9ba55be4545bc125c67de07508b03ba4c22e6eb0ded5aa"

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/platformd-image.XXXXXX")
trap 'rm -rf "$work"' EXIT
die() { echo "platformd-image.sh: $*" >&2; exit 1; }
# crane prints what it pushed as REPO@sha256:<digest>; the script reads that, never a tag back, so a tag moved by
# someone else in between cannot reach the checks or the printed index.
pushed() { [[ "$1" =~ ^"$repo"@sha256:[0-9a-f]{64}$ ]] || die "crane printed '$1', not $repo@sha256:<digest>"; }
[[ "$engine_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] \
  || { echo "platformd-image.sh: engine version '$engine_version' is not MAJOR.MINOR.PATCH[-pre]" >&2; exit 1; }
[[ "$engine_image" =~ ^[a-z0-9./:_-]+@sha256:[0-9a-f]{64}$ ]] \
  || { echo "platformd-image.sh: engine image '$engine_image' is not by digest" >&2; exit 1; }
umask 022
layer() { # tar options: byte-stable for the same files
  tar --sort=name --mtime="@$epoch" --numeric-owner --format=posix \
    --pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime "$@"
}

# The bundle ships only whole and only its listed files.
"$(dirname "$0")/../samples/check.sh" "$samples_dir" || exit 1

manifests=() want=()
for arch in amd64 arm64; do
  for b in platformd krishiv-logwriter; do
    [ -f "$bin_dir/$arch/$b" ] || { echo "platformd-image.sh: no $bin_dir/$arch/$b" >&2; exit 1; }
  done
  notices="$bin_dir/$arch/THIRD-PARTY-NOTICES.txt"
  [ -f "$notices" ] || { echo "platformd-image.sh: no $notices" >&2; exit 1; }
  root="$work/$arch/root"
  install -D -m 0755 "$bin_dir/$arch/platformd" "$root/usr/local/bin/platformd"
  install -D -m 0755 "$bin_dir/$arch/krishiv-logwriter" "$root/usr/libexec/krishiv/krishiv-logwriter"
  install -d -m 0755 "$root/usr/share/doc/krishiv-platform"
  install -m 0644 LICENSE LICENSE-APACHE NOTICE "$notices" "$root/usr/share/doc/krishiv-platform/"
  samples="$root/usr/share/krishiv/samples"
  install -d -m 0755 "$samples"
  install -m 0644 "$samples_dir/SHA256SUMS" "$samples_dir/NOTICE" "$samples/"
  while read -r _ name; do
    install -d -m 0755 "$samples/$(dirname "$name")"
    install -m 0644 "$samples_dir/$name" "$samples/$name"
  done <"$samples_dir/SHA256SUMS"
  layer --owner=0 --group=0 -C "$root" -cf "$work/$arch/files.tar" usr
  for f in krishiv doc/LICENSE doc/NOTICE doc/THIRD-PARTY-NOTICES.txt; do
    [ -f "$engine_dir/$arch/$f" ] || { echo "platformd-image.sh: no $engine_dir/$arch/$f" >&2; exit 1; }
  done
  engine="$work/$arch/engine"
  install -D -m 0755 "$engine_dir/$arch/krishiv" "$engine/usr/libexec/krishiv/krishiv"
  install -d -m 0755 "$engine/usr/share/doc/krishiv"
  install -m 0644 "$engine_dir/$arch/doc/"{LICENSE,NOTICE,THIRD-PARTY-NOTICES.txt} "$engine/usr/share/doc/krishiv/"
  layer --owner=0 --group=0 -C "$engine" -cf "$work/$arch/engine.tar" usr
  install -d -m 0755 "$work/$arch/state/var/lib/krishiv"
  # Closed to everyone outside of the group: platformd refuses a socket in a folder that others can enter.
  install -d -m 0755 "$work/$arch/state/run/krishiv"
  install -d -m 0750 "$work/$arch/state/run/krishiv/programs"
  # Only these folders: /run, /var and /var/lib keep the base image's entries.
  layer --owner=65532 --group=65532 -C "$work/$arch/state" -cf "$work/$arch/state.tar" \
    run/krishiv var/lib/krishiv

  "$(dirname "$0")/base-fixes.sh" "$base" "$arch" "$work/$arch/fixes.tar"

  pg_bin=$("$(dirname "$0")/pg-dump-layer.sh" "$base" "$arch" "$work/$arch/pg-dump.tar")

  ref="$repo:$version-$arch"
  appended=$("$crane" append --platform "linux/$arch" -b "$base" -f "$work/$arch/fixes.tar" \
    -f "$work/$arch/pg-dump.tar" -f "$work/$arch/files.tar" \
    -f "$work/$arch/engine.tar" -f "$work/$arch/state.tar" \
    -t "$ref")
  pushed "$appended"
  image=$("$crane" mutate "$appended" -t "$ref" --entrypoint /usr/local/bin/platformd --user 65532:65532 \
    --workdir /var/lib/krishiv \
    --env "KRISHIV_COMPUTES_LOCAL_ENGINE_VERSION=$engine_version" \
    --env "KRISHIV_PG_DUMP=$pg_bin/pg_dump" \
    --env "KRISHIV_PG_RESTORE=$pg_bin/pg_restore" \
    -l "io.krishiv.engine.image=$engine_image" \
    -l org.opencontainers.image.title=platformd \
    -l "org.opencontainers.image.description=Krishiv Data Platform daemon" \
    -l org.opencontainers.image.source=https://github.com/KrishivAI/krishiv-platform \
    -l org.opencontainers.image.licenses=AGPL-3.0-only \
    -l "org.opencontainers.image.version=$version" \
    -l "org.opencontainers.image.revision=$revision")
  pushed "$image"
  digest=${image#*@}
  # The pushed image is the architecture it claims, and its config is the one set above.
  config=$("$crane" config "$repo@$digest")
  [ "$(jq -r '.os + "/" + .architecture' <<<"$config")" = "linux/$arch" ] \
    || { echo "platformd-image.sh: $ref is not linux/$arch" >&2; exit 1; }
  [ "$(jq -c '[.config.Entrypoint, .config.User, .config.WorkingDir]' <<<"$config")" \
    = '[["/usr/local/bin/platformd"],"65532:65532","/var/lib/krishiv"]' ] \
    || { echo "platformd-image.sh: $ref has the wrong entrypoint, user or workdir" >&2; exit 1; }
  jq -e --arg v "KRISHIV_COMPUTES_LOCAL_ENGINE_VERSION=$engine_version" '.config.Env | index($v)' <<<"$config" > /dev/null \
    || { echo "platformd-image.sh: $ref does not name its engine's version" >&2; exit 1; }
  jq -e --arg d "KRISHIV_PG_DUMP=$pg_bin/pg_dump" --arg r "KRISHIV_PG_RESTORE=$pg_bin/pg_restore" \
    '.config.Env | index($d) and index($r)' <<<"$config" > /dev/null \
    || die "$ref does not name its pg_dump and pg_restore"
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
