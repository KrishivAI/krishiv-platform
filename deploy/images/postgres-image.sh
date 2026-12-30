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
packages="$here/postgres-packages.txt"
fixes="$here/postgres-fixes.txt"
base=$(sed -n 's/^base //p' "$packages")
sources=(https://security.debian.org/debian-security https://deb.debian.org/debian
  https://snapshot.debian.org/archive/debian-security/20261218T000000Z
  https://snapshot.debian.org/archive/debian/20261218T000000Z)

die() { echo "postgres-image.sh: $*" >&2; exit 1; }
for tool in jq dpkg-deb readelf; do command -v "$tool" > /dev/null || die "needs $tool"; done
[[ "$base" =~ ^[a-z0-9./_-]+@sha256:[0-9a-f]{64}$ ]] || die "postgres-packages.txt names no base by digest"
[ ! -e "$out" ] || die "$out exists"
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/postgres-image.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
umask 022
mkdir -p "$out/blobs/sha256"

mapfile -t keep < <(grep -vE '^(#|base |$)' "$packages" | cut -d' ' -f1)
missing=$(awk '$1 !~ /^#/ && NF { seen[$2] = seen[$2] " " $1 }
  END { for (p in seen) if (seen[p] !~ / amd64/ || seen[p] !~ / arm64/) printf "%s ", p }' "$fixes")
[ -z "$missing" ] || die "postgres-fixes.txt lists ${missing% } for one architecture only"

# Paths left out of every package.
unwanted='^usr/share/(man|locale|info|lintian|bug|bash-completion|doc/.*/(changelog|examples|NEWS))|/bitcode/|/llvmjit|^usr/lib/systemd/|^etc/(init\.d|cron|pam\.d|logrotate\.d)'

blob() { # FILE: moves it into the layout, prints its digest
  local sum
  sum=$(sha256sum "$1" | cut -d' ' -f1)
  mv "$1" "$out/blobs/sha256/$sum"
  echo "sha256:$sum"
}
size() { stat -c %s "$out/blobs/sha256/${1#sha256:}"; }
control() { sed -n "s/^$1: //p" "$2"; }
# Paths in dpkg's lists may go through the links /bin, /sbin and /lib.
usr_merged() { sed -E 's#^/?(\./)?##; s#^(bin|sbin|lib|lib64)/#usr/\1/#'; }

# kept_files PACKAGE: of the paths on stdin, the ones the image takes. A package with patterns in postgres-packages.txt
# gives only the files that match one, and its documents (the license).
kept_files() {
  local path pattern patterns
  read -ra patterns < <(sed -n "s/^$1 //p" "$packages") || true
  { grep -vE "$unwanted" || true; } | while read -r path; do
    if [ ${#patterns[@]} -eq 0 ] || [[ "$path" == usr/share/doc/* ]]; then echo "$path"; continue; fi
    for pattern in "${patterns[@]}"; do
      # shellcheck disable=SC2053 # the pattern is a glob
      if [[ "$path" == $pattern ]]; then echo "$path"; break; fi
    done
  done
}

# fixed_debs ARCH STATUS_DIR ROOT: lays the pinned .debs of this architecture over ROOT; their names go to $work/fixed.
fixed_debs() {
  local a pkg from to sha path file deb ctl tree have got url
  : > "$work/fixed"
  while read -r a pkg from to sha path; do
    case "$a" in ''|'#'*) continue ;; esac
    [[ "$a" =~ ^(amd64|arm64)$ && "$pkg" =~ ^[a-z0-9][a-z0-9+.-]+$ && "$sha" =~ ^[0-9a-f]{64}$ \
      && "$path" =~ ^pool/[A-Za-z0-9/._+~-]+\.deb$ && "$path" != *..* ]] \
      || die "bad line for $pkg in postgres-fixes.txt"
    [ "$a" = "$1" ] || continue
    [ -f "$2/$pkg" ] || die "postgres-fixes.txt lists $pkg, which postgres-packages.txt does not keep"
    have=$(control Version "$2/$pkg")
    [ "$have" = "$from" ] || die "$base (linux/$a) has $pkg $have, the list says $from: update postgres-fixes.txt"
    file=$(basename "$path")
    deb="$work/$a-$file"
    if [ -n "${POSTGRES_FIXES_DEBS:-}" ] && [ -f "$POSTGRES_FIXES_DEBS/$file" ]; then
      cp "$POSTGRES_FIXES_DEBS/$file" "$deb"
    else
      got=
      for url in "${sources[@]}"; do
        if curl -fsSL --retry 3 -o "$deb" "$url/$path"; then got=1; break; fi
      done
      [ -n "$got" ] || die "cannot download $path"
    fi
    echo "$sha  $deb" | sha256sum -c --quiet - || die "$path does not have the pinned SHA-256"
    ctl="$work/ctl-$a-$pkg"
    tree="$work/deb-$a-$pkg"
    dpkg-deb -e "$deb" "$ctl"
    if [ "$(control Package "$ctl/control")" != "$pkg" ] || [ "$(control Version "$ctl/control")" != "$to" ] \
      || ! [[ "$(control Architecture "$ctl/control")" =~ ^("$a"|all)$ ]]; then die "$path is not $pkg $to for $a"; fi
    dpkg-deb -x "$deb" "$tree"
    (cd "$tree" && find . ! -type d -printf '%P\n') | kept_files "$pkg" > "$work/deb-files"
    tar -C "$tree" --no-recursion -T "$work/deb-files" -c | tar -x -C "$3"
    cp "$ctl/control" "$2/$pkg"
    echo "$pkg" >> "$work/fixed"
  done < "$fixes"
}

layer() { # OWNER tar options: byte-stable for the same files
  local owner="$1"; shift
  tar --sort=name --mtime="@$epoch" --owner="$owner" --group="$owner" --numeric-owner --format=posix \
    --pax-option=exthdr.name=%d/PaxHeaders/%f,delete=atime,delete=ctime "$@"
}

manifests='[]' legacy='[]'
for arch in "$@"; do
  [[ "$arch" =~ ^(amd64|arm64)$ ]] || die "unknown architecture $arch"
  root="$work/root-$arch"
  db="$work/db-$arch"
  status="$root/var/lib/dpkg/status.d"
  mkdir -p "$status" "$db"
  src="${base%@*}@$("$crane" digest --platform "linux/$arch" "$base")"
  "$crane" export "$src" "$work/base.tar"
  tar -tf "$work/base.tar" | sed 's#^\./##' | LC_ALL=C sort > "$work/have"
  tar -x -C "$db" -f "$work/base.tar" var/lib/dpkg/status var/lib/dpkg/info

  # One dpkg entry per kept package, as distroless writes them.
  for pkg in "${keep[@]}"; do
    awk -v p="$pkg" 'BEGIN { RS = ""; FS = "\n" } $1 == "Package: " p { print }' "$db/var/lib/dpkg/status" \
      > "$status/$pkg"
    grep -qx 'Status: install ok installed' "$status/$pkg" || die "$base (linux/$arch) has no $pkg"
  done
  fixed_debs "$arch" "$status" "$root"

  for pkg in "${keep[@]}"; do
    if grep -qxF "$pkg" "$work/fixed"; then continue; fi
    list="$db/var/lib/dpkg/info/$pkg.list"
    [ -f "$list" ] || list="$db/var/lib/dpkg/info/$pkg:$arch.list"
    usr_merged < "$list" | kept_files "$pkg"
  done > "$work/want"
  # Files no package owns: the locales the image generates, its sample configuration, name service and time zone links.
  grep -E '^(usr/lib/locale/.*[^/]|etc/(nsswitch\.conf|localtime)|usr/share/postgresql/postgresql\.conf\.sample|usr/local/bin/docker-entrypoint\.sh)$' \
    "$work/have" >> "$work/want"
  # What dpkg lists and the base does not hold (documents it left out) is skipped. Folders end in / in the base's
  # listing, so they are not taken either; tar makes them.
  LC_ALL=C sort -u "$work/want" | LC_ALL=C comm -12 - "$work/have" > "$work/take"
  tar -x -C "$root" --no-recursion -f "$work/base.tar" -T "$work/take"

  # The sample is a link to the image's own copy: put the copy under the name initdb reads.
  share="$root/usr/share/postgresql"
  major=$(control Version "$status/postgresql-16" | cut -d. -f1)
  mv -f "$share/postgresql.conf.sample" "$share/$major/postgresql.conf.sample"

  entry="$root/usr/local/bin/docker-entrypoint.sh"
  [ "$(grep -c 'exec gosu postgres ' "$entry")" = 1 ] || die "the entrypoint does not drop privileges as expected"
  sed -i 's|exec gosu postgres |exec env HOME=/var/lib/postgresql setpriv --reuid=postgres --regid=postgres --init-groups --inh-caps=-all -- |' "$entry"

  for dir in bin sbin lib lib64; do
    if [ -d "$root/usr/$dir" ] && [ ! -e "$root/$dir" ]; then ln -s "usr/$dir" "$root/$dir"; fi
  done
  [ -e "$root/usr/bin/sh" ] || ln -s dash "$root/usr/bin/sh"
  printf '%s\n' 'root:x:0:0:root:/root:/usr/sbin/nologin' \
    'postgres:x:999:999::/var/lib/postgresql:/bin/bash' > "$root/etc/passwd"
  printf '%s\n' 'root:x:0:' 'postgres:x:999:' > "$root/etc/group"
  mkdir -p "$root"/{dev,docker-entrypoint-initdb.d,home,proc,root,run,sys,tmp,var/tmp}
  find "$root" -type d -exec chmod 0755 {} +
  find "$root" -type f -perm /7000 -exec chmod a-s,-t {} +
  chmod 0700 "$root/root"
  chmod 1777 "$root/tmp" "$root/var/tmp"

  # Every library a program or library names is in the image (arm64 cannot be run here, so it is read).
  find "$root" \( -type f -o -type l \) -name '*.so*' -printf '%f\n' | LC_ALL=C sort -u > "$work/libs"
  { find "$root/usr" -type f \( -perm /111 -o -name '*.so*' \) -print0 | xargs -0 readelf -dW 2>/dev/null || true; } \
    | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' | LC_ALL=C sort -u > "$work/needed"
  [ -s "$work/needed" ] || die "read no library names for linux/$arch"
  absent=$(LC_ALL=C comm -23 "$work/needed" "$work/libs" | tr '\n' ' ')
  [ -z "$absent" ] || die "linux/$arch needs ${absent% }: add the package to postgres-packages.txt"

  layer 0 -C "$root" -cf "$work/files.tar" .
  state="$work/state-$arch"
  mkdir -p "$state/run/postgresql" "$state/var/lib/postgresql/data"
  chmod 3777 "$state/run/postgresql"
  chmod 1777 "$state/var/lib/postgresql/data"
  layer 999 -C "$state" -cf "$work/state.tar" run/postgresql var/lib/postgresql

  diff_ids='[]' layers='[]'
  for tar in files state; do
    diff_ids=$(jq -c --arg d "sha256:$(sha256sum "$work/$tar.tar" | cut -d' ' -f1)" '. + [$d]' <<<"$diff_ids")
    gzip -n -9 "$work/$tar.tar"
    digest=$(blob "$work/$tar.tar.gz")
    layers=$(jq -c --arg d "$digest" --argjson s "$(size "$digest")" \
      '. + [{mediaType: "application/vnd.oci.image.layer.v1.tar+gzip", digest: $d, size: $s}]' <<<"$layers")
  done
  # The base's config (entrypoint, volume, stop signal, environment) without what names gosu.
  created=$(date -u -d "@$epoch" +%Y-%m-%dT%H:%M:%SZ)
  "$crane" config "$src" | jq -c --argjson ids "$diff_ids" --arg at "$created" --arg v "$version" --arg r "$revision" \
    --arg b "$base" --arg arch "$arch" 'if .architecture != $arch or .os != "linux" then error("not linux/" + $arch) else {
      architecture, os, created: $at,
      config: (.config | .Env |= map(select(startswith("GOSU_") | not)) | .Labels = {
        "io.krishiv.base.image": $b,
        "org.opencontainers.image.title": "postgres",
        "org.opencontainers.image.description": "PostgreSQL for the Krishiv Data Platform: the official image without the packages the server does not need",
        "org.opencontainers.image.source": "https://github.com/KrishivAI/krishiv-platform",
        "org.opencontainers.image.version": $v,
        "org.opencontainers.image.revision": $r}),
      rootfs: {type: "layers", diff_ids: $ids},
      history: [{created: $at, created_by: "postgres-image.sh: files"}, {created: $at, created_by: "postgres-image.sh: state folders"}]
    } end' > "$work/config.json"
  config=$(blob "$work/config.json")
  jq -cn --arg c "$config" --argjson s "$(size "$config")" --argjson l "$layers" '{
    schemaVersion: 2, mediaType: "application/vnd.oci.image.manifest.v1+json",
    config: {mediaType: "application/vnd.oci.image.config.v1+json", digest: $c, size: $s}, layers: $l}' > "$work/manifest.json"
  manifest=$(blob "$work/manifest.json")
  manifests=$(jq -c --arg d "$manifest" --argjson s "$(size "$manifest")" --arg a "$arch" \
    '. + [{mediaType: "application/vnd.oci.image.manifest.v1+json", digest: $d, size: $s, platform: {os: "linux", architecture: $a}}]' \
    <<<"$manifests")
  legacy=$(jq -c --arg c "$config" --argjson l "$layers" --arg n "$name" '
    def path: "blobs/sha256/" + ltrimstr("sha256:");
    . + [{Config: ($c | path), RepoTags: [$n], Layers: [$l[].digest | path]}]' <<<"$legacy")
done

echo '{"imageLayoutVersion":"1.0.0"}' > "$out/oci-layout"
jq -cn --argjson m "$manifests" \
  '{schemaVersion: 2, mediaType: "application/vnd.oci.image.index.v1+json", manifests: $m}' > "$out/index.json"
# One architecture is for `docker load`: containerd's image store takes the name from the index, the older store from
# manifest.json. The pushed index carries neither.
if [ $# -eq 1 ]; then
  jq -c . <<<"$legacy" > "$out/manifest.json"
  jq -c --arg n "docker.io/library/$name" '.manifests[0].annotations = {"io.containerd.image.name": $n}' \
    "$out/index.json" > "$work/index.json"
  mv "$work/index.json" "$out/index.json"
fi
echo "sha256:$(sha256sum "$out/index.json" | cut -d' ' -f1)"
