#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds our postgres image as an OCI layout: the official postgres image (the `base` line of postgres-packages.txt)
# cut down to the packages postgres, psql and the entrypoint need, with the Debian security updates the base does not
# have yet. No container runs and nothing is compiled, so one machine makes both architectures. The server's own files
# are the PGDG package's, byte for byte, on the same glibc: a volume of the official image starts under this one as it is.
#
# What goes in, per architecture: every file of the packages in postgres-packages.txt, from the base or, for a package
# postgres-fixes.txt lists, from the pinned .deb (same line format and checks as base-fixes.txt). Each package keeps
# its dpkg entry in /var/lib/dpkg/status.d, so scanners see it and its version. What stays out: gosu (the entrypoint
# uses setpriv), perl, gnupg, apt, dpkg, the ssl-cert package with its generated key, LLVM (no JIT), man pages,
# translations, and every set-user-id bit.
# The image starts as root, as the official one does, and drops to user 999 in the entrypoint: an install made by
# v0.1.0 keeps its password file readable by its owner only, which a container started as 999 could not read.
# Kubernetes sets user 999 itself; the entrypoint then changes nothing.
#
# The script stops when a library some program or library in the image needs is not in the image. It reads the
# `NEEDED` entries, so it does not see a library that is only opened while running (`dlopen`).
# Files have mtime SOURCE_DATE_EPOCH, sorted names and numeric owners: the same inputs give the same layer.
# OUT can be pushed with `crane push OUT REPO:TAG --index` and loaded with `tar -C OUT -c . | docker load`.
# Usage: CRANE=<crane> SOURCE_DATE_EPOCH=<seconds> postgres-image.sh OUT NAME VERSION REVISION [ARCH...]
#   NAME (a local name with a tag, such as krishiv-postgres:test) is what `docker load` calls the image; only a build
#   of one ARCH has it. ARCH defaults to amd64 arm64. Prints the digest of the index.
# POSTGRES_FIXES_DEBS may name a folder that already holds the .debs; they are checked the same way.
# Needs jq, dpkg-deb, curl, sha256sum, tar, gzip and readelf (binutils).
set -euo pipefail

out="${1:?usage: postgres-image.sh OUT NAME VERSION REVISION [ARCH...]}"
name="${2:?name}"
version="${3:?version}"
revision="${4:?revision}"
shift 4
[ $# -gt 0 ] || set -- amd64 arm64
crane="${CRANE:?CRANE names the crane binary}"
epoch="${SOURCE_DATE_EPOCH:?SOURCE_DATE_EPOCH is the commit time}"
here=$(cd "$(dirname "$0")" && pwd)
# What image-layout.sh reads.
# shellcheck disable=SC2034
{
  me=postgres-image.sh
  packages="$here/postgres-packages.txt"
  fixes="$here/postgres-fixes.txt"
  debs="${POSTGRES_FIXES_DEBS:-}"
  # Paths left out of every package.
  unwanted='^usr/share/(man|locale|info|lintian|bug|bash-completion|doc/.*/(changelog|examples|NEWS))|/bitcode/|/llvmjit|^usr/lib/systemd/|^etc/(init\.d|cron|pam\.d|logrotate\.d)'
  # Files no package owns: the locales the image generates, its sample configuration, name service and time zone links.
  unowned='^(usr/lib/locale/.*[^/]|etc/(nsswitch\.conf|localtime)|usr/share/postgresql/postgresql\.conf\.sample|usr/local/bin/docker-entrypoint\.sh)$'
}
# shellcheck source=deploy/images/image-layout.sh
. "$here/image-layout.sh"
begin

for arch in "$@"; do
  [[ "$arch" =~ ^(amd64|arm64)$ ]] || die "unknown architecture $arch"
  root="$work/root-$arch"
  cut_base "$arch" "$root"

  # The sample is a link to the image's own copy: put the copy under the name initdb reads.
  share="$root/usr/share/postgresql"
  major=$(control Version "$root/var/lib/dpkg/status.d/postgresql-16" | cut -d. -f1)
  mv -f "$share/postgresql.conf.sample" "$share/$major/postgresql.conf.sample"

  entry="$root/usr/local/bin/docker-entrypoint.sh"
  [ "$(grep -c 'exec gosu postgres ' "$entry")" = 1 ] || die "the entrypoint does not drop privileges as expected"
  sed -i 's|exec gosu postgres |exec env HOME=/var/lib/postgresql setpriv --reuid=postgres --regid=postgres --init-groups --inh-caps=-all -- |' "$entry"

  mkdir "$root/docker-entrypoint-initdb.d"
  finish_root "$root" 'postgres:x:999:999::/var/lib/postgresql:/bin/bash' 'postgres:x:999:'
  check_libraries "$arch" "$root"

  layer 0 -C "$root" -cf "$work/files.tar" .
  state="$work/state-$arch"
  mkdir -p "$state/run/postgresql" "$state/var/lib/postgresql/data"
  chmod 3777 "$state/run/postgresql"
  chmod 1777 "$state/var/lib/postgresql/data"
  layer 999 -C "$state" -cf "$work/state.tar" run/postgresql var/lib/postgresql

  # The base's config (entrypoint, volume, stop signal, environment) without what names gosu.
  "$crane" config "$src" | jq -c --arg v "$version" --arg r "$revision" \
    --arg b "$base" --arg arch "$arch" 'if .architecture != $arch or .os != "linux" then error("not linux/" + $arch) else
      (.config | .Env |= map(select(startswith("GOSU_") | not)) | .Labels = {
        "io.krishiv.base.image": $b,
        "org.opencontainers.image.title": "postgres",
        "org.opencontainers.image.description": "PostgreSQL for the Krishiv Data Platform: the official image without the packages the server does not need",
        "org.opencontainers.image.source": "https://github.com/KrishivAI/krishiv-platform",
        "org.opencontainers.image.version": $v,
        "org.opencontainers.image.revision": $r})
    end' > "$work/run.json"
  add_image "$arch" "$name" "$work/files.tar=files" "$work/state.tar=state folders"
done
finish "$name"
