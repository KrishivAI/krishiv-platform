#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# The release's compute image: the engine's own image (ENGINE_IMAGE, by digest, whose attestation release.yml checked
# first) with one layer more per architecture, the Debian security updates of deploy/images/base-fixes.txt
# (base-fixes.sh), until the engine publishes an image whose base has them. Nothing else changes: every layer of the
# engine image is kept, byte for byte and in order, and its config gains only the new layer and four labels
# (io.krishiv.engine.image names the image it was made from). The script checks both after the push, and that
# the index it prints is exactly those two images; it reads the digests crane prints, never a tag back. base-fixes.sh
# refuses an engine image whose packages are not the listed old versions, so an engine image on another base stops
# here; drop the lines it already covers.
# Pushes REPO:VERSION-amd64, REPO:VERSION-arm64 and the index REPO:VERSION; prints REPO@<index digest>.
# Usage: CRANE=<crane> SOURCE_DATE_EPOCH=<seconds> compute-image.sh REPO VERSION REVISION ENGINE_IMAGE
# Needs jq, sha256sum and what base-fixes.sh needs.
set -euo pipefail

repo="${1:?usage: compute-image.sh REPO VERSION REVISION ENGINE_IMAGE}"
version="${2:?version}"
revision="${3:?revision}"
engine_image="${4:?engine image}"
crane="${CRANE:?CRANE names the crane binary}"
: "${SOURCE_DATE_EPOCH:?SOURCE_DATE_EPOCH is the commit time}"

die() { echo "compute-image.sh: $*" >&2; exit 1; }
[[ "$engine_image" =~ ^([a-z0-9./:_-]+)@sha256:[0-9a-f]{64}$ ]] \
  || die "engine image '$engine_image' is not by digest"
engine_repo="${BASH_REMATCH[1]}"
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/compute-image.XXXXXX")
trap 'rm -rf "$work"' EXIT
# crane prints what it pushed as REPO@sha256:<digest>; the script reads that, never a tag back, so a tag moved by
# someone else in between cannot reach the checks or the printed index.
pushed() { [[ "$1" =~ ^"$repo"@sha256:[0-9a-f]{64}$ ]] || die "crane printed '$1', not $repo@sha256:<digest>"; }

# The labels the script adds; everything else in the config must be the engine image's.
labels=$(jq -cn --arg e "$engine_image" --arg v "$version" --arg r "$revision" '{
  "io.krishiv.engine.image": $e,
  "io.krishiv.platform.version": $v,
  "io.krishiv.platform.revision": $r,
  "io.krishiv.platform.source": "https://github.com/KrishivAI/krishiv-platform"}')
label_args=()
while IFS=$'\t' read -r k v; do label_args+=(-l "$k=$v"); done < <(jq -r 'to_entries[] | [.key, .value] | @tsv' <<<"$labels")

manifests=() want=()
for arch in amd64 arm64; do
  src="$engine_repo@$("$crane" digest --platform "linux/$arch" "$engine_image")"
  fixes="$work/fixes-$arch.tar"
  "$(dirname "$0")/base-fixes.sh" "$src" "$arch" "$fixes"

  ref="$repo:$version-$arch"
  appended=$("$crane" append --platform "linux/$arch" -b "$src" -f "$fixes" -t "$ref")
  pushed "$appended"
  image=$("$crane" mutate "$appended" -t "$ref" "${label_args[@]}")
  pushed "$image"
  digest=${image#*@}

  # The pushed image is the engine image plus that one layer: the same layers in the same order, then the fixes,
  # and the same config but for the new layer's entries and the labels above.
  old_m=$("$crane" manifest "$src")
  new_m=$("$crane" manifest "$repo@$digest")
  jq -e --argjson old "$old_m" '(.layers | length) == ($old.layers | length) + 1
      and ([.layers[:-1][].digest] == [$old.layers[].digest])' <<<"$new_m" > /dev/null \
    || die "$ref does not keep every layer of $src in order"
  old_c=$("$crane" config "$src")
  new_c=$("$crane" config "$repo@$digest")
  diff_id="sha256:$(sha256sum "$fixes" | cut -d' ' -f1)"
  jq -e --argjson old "$old_c" --argjson add "$labels" --arg d "$diff_id" --arg p "linux/$arch" '
      def rest: del(.rootfs, .history, .config.Labels);
      (rest == ($old | rest))
      and (.os + "/" + .architecture) == $p
      and .rootfs.diff_ids == $old.rootfs.diff_ids + [$d]
      and .config.Labels == (($old.config.Labels // {}) + $add)
      and (.history | length) == ($old.history | length) + 1
      and .history[:-1] == $old.history' <<<"$new_c" > /dev/null \
    || die "$ref changes more of $src than the fixes layer and the labels"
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
