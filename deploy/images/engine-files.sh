#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Takes the engine a local compute's members run out of the pinned engine image, for platformd-image.sh: per
# architecture OUT/<arch>/krishiv and OUT/<arch>/doc/ (its LICENSE, NOTICE and THIRD-PARTY-NOTICES.txt).
# release.yml's `images` job runs it after it checked that digest's attestation. No Docker daemon: crane exports the
# image's files. Nothing of the image is run. Each file must be a regular file: a link in the image would make a later
# step copy a file of this machine instead.
# Usage: CRANE=<crane> engine-files.sh IMAGE@sha256:<digest> OUT
set -euo pipefail

image="${1:?usage: engine-files.sh IMAGE@sha256:<digest> OUT}"
out="${2:?out dir}"
crane="${CRANE:?CRANE names the crane binary}"
[[ "$image" =~ @sha256:[0-9a-f]{64}$ ]] || { echo "engine-files.sh: $image is not by digest" >&2; exit 64; }
[ ! -e "$out" ] || { echo "engine-files.sh: $out exists" >&2; exit 64; }

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/engine-files.XXXXXX")
trap 'rm -rf "$work"' EXIT
for pair in amd64:3e arm64:b7; do
  arch=${pair%%:*}
  mkdir -p "$work/$arch" "$out/$arch"
  "$crane" export --platform "linux/$arch" "$image" "$work/$arch.tar"
  tar -xf "$work/$arch.tar" -C "$work/$arch" usr/local/bin/krishiv usr/share/doc/krishiv
  rm "$work/$arch.tar"
  for f in usr/local/bin/krishiv usr/share/doc/krishiv/{LICENSE,NOTICE,THIRD-PARTY-NOTICES.txt}; do
    if [ -L "$work/$arch/$f" ] || [ ! -f "$work/$arch/$f" ]; then
      echo "engine-files.sh: $f of the $arch image is not a regular file" >&2
      exit 1
    fi
  done
  [ ! -L "$work/$arch/usr/share/doc/krishiv" ] || { echo "engine-files.sh: the $arch doc folder is a link" >&2; exit 1; }
  mv "$work/$arch/usr/local/bin/krishiv" "$out/$arch/krishiv"
  mv "$work/$arch/usr/share/doc/krishiv" "$out/$arch/doc"
  # The ELF header names the machine (0x3e x86-64, 0xb7 AArch64): an index entry can claim the wrong one.
  [ "$(od -An -tx1 -j18 -N1 "$out/$arch/krishiv" | tr -d ' ')" = "${pair#*:}" ] \
    || { echo "engine-files.sh: the $arch krishiv is built for another machine" >&2; exit 1; }
done
