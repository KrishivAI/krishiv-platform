#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds the layer of Debian security updates that platformd-image.sh puts directly over its distroless base, and
# compute-image.sh over the engine image, for one architecture, from deploy/images/base-fixes.txt. For each listed package it checks that the base has the listed old
# version, then downloads the fixed .deb, checks its SHA-256, and adds everything the .deb installs. It writes the
# package's control file and md5sums to /var/lib/dpkg/status.d/<package>{,.md5sums}, as distroless does, so scanners
# see the fixed version. The files are owned by root, keep the .deb's modes and have mtime SOURCE_DATE_EPOCH. Only files
# and links go into the layer, no folders, so the base's folders keep their entries. An empty list gives an empty
# layer. A package not in the base, or with another version there, is refused: drop the line, or move the base.
# Downloads come from security.debian.org, falling back to the snapshot.debian.org copy of the debian-security archive.
# BASE_FIXES_DEBS may name a folder that already holds the .debs; they are checked the same way.
# Usage: CRANE=<crane> SOURCE_DATE_EPOCH=<seconds> base-fixes.sh BASE ARCH OUT_TAR
# Needs dpkg-deb, curl, sha256sum and tar.
set -euo pipefail

base="${1:?usage: base-fixes.sh BASE ARCH OUT_TAR}"
arch="${2:?arch}"
out="${3:?out tar}"
crane="${CRANE:?CRANE names the crane binary}"
epoch="${SOURCE_DATE_EPOCH:?SOURCE_DATE_EPOCH is the commit time}"
list="$(dirname "$0")/base-fixes.txt"
primary="https://security.debian.org/debian-security"
fallback="https://snapshot.debian.org/archive/debian-security/20261215T000000Z"

die() { echo "base-fixes.sh: $*" >&2; exit 1; }
command -v dpkg-deb > /dev/null || die "needs dpkg-deb"
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/base-fixes.XXXXXX")
trap 'rm -rf "$work"' EXIT
umask 022
root="$work/root"
mkdir -p "$root" "$work/deb" "$work/ctl"

"$crane" export --platform "linux/$arch" "$base" - | tar -x -C "$work" var/lib/dpkg/status.d 2>/dev/null \
  || die "cannot read /var/lib/dpkg/status.d of $base for linux/$arch"
status="$work/var/lib/dpkg/status.d"

# Every package is listed for both architectures: a line missing for one would ship its old library silently.
missing=$(awk '$1 !~ /^#/ && NF { seen[$2] = seen[$2] " " $1 }
  END { for (p in seen) if (seen[p] !~ / amd64/ || seen[p] !~ / arm64/) printf "%s ", p }' "$list")
[ -z "$missing" ] || die "base-fixes.txt lists ${missing% } for one architecture only"

while read -r a pkg from to sha path; do
  case "$a" in ''|'#'*) continue ;; esac
  [[ "$a" =~ ^(amd64|arm64)$ && "$pkg" =~ ^[a-z0-9][a-z0-9+.-]+$ && "$sha" =~ ^[0-9a-f]{64}$ \
    && "$path" =~ ^pool/[A-Za-z0-9/._+~-]+\.deb$ && "$path" != *..* ]] \
    || die "bad line for $pkg in base-fixes.txt"
  [ "$a" = "$arch" ] || continue
  [ -f "$status/$pkg" ] || die "$base (linux/$arch) has no $pkg: drop its line"
  have=$(sed -n 's/^Version: //p' "$status/$pkg")
  [ "$have" = "$from" ] || die "$base (linux/$arch) has $pkg $have, the list says $from: update base-fixes.txt"
  deb="$work/deb/$(basename "$path")"
  if [ -n "${BASE_FIXES_DEBS:-}" ] && [ -f "$BASE_FIXES_DEBS/$(basename "$path")" ]; then
    cp "$BASE_FIXES_DEBS/$(basename "$path")" "$deb"
  else
    curl -fsSL --retry 3 -o "$deb" "$primary/$path" || curl -fsSL --retry 3 -o "$deb" "$fallback/$path" \
      || die "cannot download $path"
  fi
  echo "$sha  $deb" | sha256sum -c --quiet - || die "$path does not have the pinned SHA-256"
  ctl="$work/ctl/$pkg"
  dpkg-deb -e "$deb" "$ctl"
  [ "$(sed -n 's/^Package: //p' "$ctl/control")" = "$pkg" ] \
    && [ "$(sed -n 's/^Version: //p' "$ctl/control")" = "$to" ] \
    && [ "$(sed -n 's/^Architecture: //p' "$ctl/control")" = "$arch" ] \
    || die "$path is not $pkg $to for $arch"
  dpkg-deb -x "$deb" "$root"
  install -D -m 0644 "$ctl/control" "$root/var/lib/dpkg/status.d/$pkg"
  install -m 0644 "$ctl/md5sums" "$root/var/lib/dpkg/status.d/$pkg.md5sums"
done < "$list"

(cd "$root" && find . ! -type d -printf '%P\n' | LC_ALL=C sort) > "$work/files"
tar --no-recursion --mtime="@$epoch" --owner=0 --group=0 --numeric-owner --format=posix \
  --pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime \
  -C "$root" -cf "$out" -T "$work/files"
