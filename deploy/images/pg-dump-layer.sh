#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds the layer of platformd-image.sh that holds `pg_dump` for the backup worker and `pg_restore` for a restore, for
# one architecture: both in /usr/lib/postgresql/<major>/bin, the libraries they need that BASE does not have, and their
# licenses, as pg-dump-packages.txt lists them. Nothing is compiled or run. Each package keeps its dpkg entry in
# /var/lib/dpkg/status.d, as distroless does, so scanners see it and its version.
# The script stops when a library that pg_dump or one of its libraries names is neither in the layer nor in BASE,
# when a file would replace one of BASE's, and when pg_dump's major version is not the one of our server. It reads the
# `NEEDED` entries, so it does not see a library that is only opened while running (`dlopen`).
# Only files and links go into the layer, no folders, owned by root, with mtime SOURCE_DATE_EPOCH.
# Usage: CRANE=<crane> SOURCE_DATE_EPOCH=<seconds> pg-dump-layer.sh BASE ARCH OUT_TAR
# Prints the folder of both programs in the image. Needs tar and readelf (binutils).
set -euo pipefail

base="${1:?usage: pg-dump-layer.sh BASE ARCH OUT_TAR}"
arch="${2:?arch}"
out="${3:?out tar}"
crane="${CRANE:?CRANE names the crane binary}"
epoch="${SOURCE_DATE_EPOCH:?SOURCE_DATE_EPOCH is the commit time}"
here=$(cd "$(dirname "$0")" && pwd)
list="$here/pg-dump-packages.txt"
from=$(sed -n 's/^base //p' "$list")

die() { echo "pg-dump-layer.sh: $*" >&2; exit 1; }
command -v readelf > /dev/null || die "needs readelf"
[[ "$arch" =~ ^(amd64|arm64)$ ]] || die "unknown architecture $arch"
[[ "$from" =~ ^[a-z0-9./_-]+@sha256:[0-9a-f]{64}$ ]] || die "pg-dump-packages.txt names no base by digest"
major=$(sed -n 's/^postgresql-client-\([0-9]*\) .*/\1/p' "$list")
server=$(sed -n 's/^postgresql-\([0-9]*\)$/\1/p' "$here/postgres-packages.txt")
[ -n "$major" ] && [ "$major" = "$server" ] || die "pg_dump is of PostgreSQL '$major', our server is '$server'"

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/pg-dump-layer.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
umask 022
root="$work/root"
status="$root/var/lib/dpkg/status.d"
mkdir -p "$status" "$work/db"
# Paths may go through the links /bin, /sbin and /lib.
usr_merged() { sed -E 's#^/?(\./)?##; s#^(bin|sbin|lib|lib64)/#usr/\1/#'; }

"$crane" export --platform "linux/$arch" "$from" "$work/from.tar"
"$crane" export --platform "linux/$arch" "$base" "$work/base.tar"
tar -tf "$work/from.tar" | sed 's#^\./##' | LC_ALL=C sort > "$work/have"
tar -tf "$work/base.tar" | grep -v '/$' | usr_merged | LC_ALL=C sort -u > "$work/in-base"
tar -x -C "$work/db" -f "$work/from.tar" var/lib/dpkg/status var/lib/dpkg/info

while read -r pkg pattern; do
  case "$pkg" in ''|'#'*|base) continue ;; esac
  [ -n "$pattern" ] || die "pg-dump-packages.txt gives no pattern for $pkg"
  awk -v p="$pkg" 'BEGIN { RS = ""; FS = "\n" } $1 == "Package: " p { print }' "$work/db/var/lib/dpkg/status" \
    > "$status/$pkg"
  grep -qx 'Status: install ok installed' "$status/$pkg" || die "$from (linux/$arch) has no $pkg"
  files="$work/db/var/lib/dpkg/info/$pkg.list"
  [ -f "$files" ] || files="$work/db/var/lib/dpkg/info/$pkg:$arch.list"
  usr_merged < "$files" | LC_ALL=C sort -u | LC_ALL=C comm -12 - "$work/have" > "$work/of-package"
  taken=
  while read -r path; do
    # shellcheck disable=SC2053 # the pattern is a glob
    if [[ "$path" == $pattern ]]; then
      echo "$path"
      taken=1
    elif [ "$path" = "usr/share/doc/$pkg/copyright" ]; then
      echo "$path"
    fi
  done < "$work/of-package" >> "$work/take"
  [ -n "$taken" ] || die "no file of $pkg matches $pattern in $from (linux/$arch)"
done < "$list"
tar -x -C "$root" --no-recursion -f "$work/from.tar" -T "$work/take"
find "$root" -type f -perm /7000 -exec chmod a-s,-t {} +

bin="usr/lib/postgresql/$major/bin"
for program in pg_dump pg_restore; do
  [ -x "$root/$bin/$program" ] || die "$from (linux/$arch) has no $program"
done

(cd "$root" && find . ! -type d -printf '%P\n' | LC_ALL=C sort) > "$work/files"
double=$(LC_ALL=C comm -12 "$work/files" "$work/in-base" | tr '\n' ' ')
[ -z "$double" ] || die "$base (linux/$arch) already has ${double% }"

# arm64 cannot be run here, so it is read.
{ grep '\.so' "$work/in-base"; grep '\.so' "$work/files"; } | sed 's#.*/##' | LC_ALL=C sort -u > "$work/libs"
find "$root/usr/lib" -type f -print0 | xargs -0 readelf -dW \
  | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' | LC_ALL=C sort -u > "$work/needed"
[ -s "$work/needed" ] || die "read no library names for linux/$arch"
absent=$(LC_ALL=C comm -23 "$work/needed" "$work/libs" | tr '\n' ' ')
[ -z "$absent" ] || die "linux/$arch needs ${absent% }: add the package to pg-dump-packages.txt"

tar --no-recursion --mtime="@$epoch" --owner=0 --group=0 --numeric-owner --format=posix \
  --pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime \
  -C "$root" -cf "$out" -T "$work/files"
echo "/$bin"
