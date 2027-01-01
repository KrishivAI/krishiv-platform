# shellcheck shell=bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# What postgres-image.sh and python-image.sh share: cutting an official Debian image down to listed packages, laying
# pinned security updates over it, and writing an OCI layout. Sourced, never run. No container runs and nothing is
# compiled, so one machine makes both architectures.
#
# The script that sources it sets, before `begin`:
#   me        its name, for messages
#   packages  the list of packages: a `base` line with the image by digest, then one package a line. Patterns after a
#             name keep only the matching files of that package, and its documents (the license)
#   fixes     the list of security updates, in the line format of base-fixes.txt; debs may name a folder that already
#             holds the .debs, which are checked the same way
#   unowned   a regular expression of paths no package owns that go in
#   unwanted  a regular expression of paths left out of both
#   crane, epoch, out
# Needs jq, dpkg-deb, curl, sha256sum, tar, gzip and readelf (binutils).
# shellcheck disable=SC2154 # the variables above are the sourcing script's

sources=(https://security.debian.org/debian-security https://deb.debian.org/debian
  https://snapshot.debian.org/archive/debian-security/20261218T000000Z
  https://snapshot.debian.org/archive/debian/20261218T000000Z)

die() { echo "$me: $*" >&2; exit 1; }

# begin: checks the lists, makes the layout's folder and the working folder `work`, reads the packages into `keep`.
begin() {
  local tool missing
  for tool in jq dpkg-deb readelf; do command -v "$tool" > /dev/null || die "needs $tool"; done
  base=$(sed -n 's/^base //p' "$packages")
  [[ "$base" =~ ^[a-z0-9./_-]+@sha256:[0-9a-f]{64}$ ]] || die "$(basename "$packages") names no base by digest"
  [ ! -e "$out" ] || die "$out exists"
  work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/${me%.sh}.XXXXXX")
  trap 'rm -rf "${work:?}"' EXIT
  umask 022
  mkdir -p "$out/blobs/sha256"
  mapfile -t keep < <(grep -vE '^(#|base |$)' "$packages" | cut -d' ' -f1)
  missing=$(awk '$1 !~ /^#/ && NF { seen[$2] = seen[$2] " " $1 }
    END { for (p in seen) if (seen[p] !~ / amd64/ || seen[p] !~ / arm64/) printf "%s ", p }' "$fixes")
  [ -z "$missing" ] || die "$(basename "$fixes") lists ${missing% } for one architecture only"
  manifests='[]' legacy='[]'
}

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

# kept_files PACKAGE: of the paths on stdin, the ones the image takes. A package with patterns in its line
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
      || die "bad line for $pkg in $(basename "$fixes")"
    [ "$a" = "$1" ] || continue
    [ -f "$2/$pkg" ] || die "$(basename "$fixes") lists $pkg, which $(basename "$packages") does not keep"
    have=$(control Version "$2/$pkg")
    [ "$have" = "$from" ] || die "$base (linux/$a) has $pkg $have, the list says $from: update $(basename "$fixes")"
    file=$(basename "$path")
    deb="$work/$a-$file"
    if [ -n "${debs:-}" ] && [ -f "$debs/$file" ]; then
      cp "$debs/$file" "$deb"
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

# cut_base ARCH ROOT: fills ROOT with the kept packages' files, their dpkg entries and what matches `unowned`; `src` is
# then the base of this architecture by digest.
cut_base() {
  local arch="$1" root="$2" db="$work/db-$1" status="$2/var/lib/dpkg/status.d" pkg list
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
  { grep -E "$unowned" "$work/have" || true; } | { grep -vE "$unwanted" || true; } >> "$work/want"
  # What dpkg lists and the base does not hold (documents it left out) is skipped. Folders end in / in the base's
  # listing, so they are not taken either; tar makes them.
  LC_ALL=C sort -u "$work/want" | LC_ALL=C comm -12 - "$work/have" > "$work/take"
  tar -x -C "$root" --no-recursion -f "$work/base.tar" -T "$work/take"
}

# finish_root ROOT USER-LINE GROUP-LINE: the links of the merged /usr, sh, the accounts (root and one more), the empty
# folders of a root file system, and the modes: no set-user-id bits.
finish_root() {
  local root="$1" dir
  for dir in bin sbin lib lib64; do
    if [ -d "$root/usr/$dir" ] && [ ! -e "$root/$dir" ]; then ln -s "usr/$dir" "$root/$dir"; fi
  done
  [ -e "$root/usr/bin/sh" ] || ln -s dash "$root/usr/bin/sh"
  printf '%s\n' 'root:x:0:0:root:/root:/usr/sbin/nologin' "$2" > "$root/etc/passwd"
  printf '%s\n' 'root:x:0:' "$3" > "$root/etc/group"
  mkdir -p "$root"/{dev,home,proc,root,run,sys,tmp,var/tmp}
  find "$root" -type d -exec chmod 0755 {} +
  find "$root" -type f -perm /7000 -exec chmod a-s,-t {} +
  chmod 0700 "$root/root"
  chmod 1777 "$root/tmp" "$root/var/tmp"
}

# check_libraries ARCH ROOT: every library a program or library names is in the image (arm64 cannot be run here, so it
# is read). It does not see a library that is only opened while running (`dlopen`).
check_libraries() {
  local root="$2" absent
  find "$root" \( -type f -o -type l \) -name '*.so*' -printf '%f\n' | LC_ALL=C sort -u > "$work/libs"
  { find "$root" -type f \( -perm /111 -o -name '*.so*' \) -print0 | xargs -0 readelf -dW 2>/dev/null || true; } \
    | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' | LC_ALL=C sort -u > "$work/needed"
  [ -s "$work/needed" ] || die "read no library names for linux/$1"
  absent=$(LC_ALL=C comm -23 "$work/needed" "$work/libs" | tr '\n' ' ')
  [ -z "$absent" ] || die "linux/$1 needs ${absent% }: add the package to $(basename "$packages")"
}

# add_image ARCH NAME TAR=WHAT...: puts the layers into the layout and the image into the index. The config's `config`
# part is read from $work/run.json. NAME is what `docker load` calls it.
add_image() {
  local arch="$1" name="$2" entry tar digest diff_ids='[]' layers='[]' history='[]' created config manifest
  shift 2
  created=$(date -u -d "@$epoch" +%Y-%m-%dT%H:%M:%SZ)
  for entry in "$@"; do
    tar="${entry%%=*}"
    diff_ids=$(jq -c --arg d "sha256:$(sha256sum "$tar" | cut -d' ' -f1)" '. + [$d]' <<<"$diff_ids")
    gzip -n -9 "$tar"
    digest=$(blob "$tar.gz")
    layers=$(jq -c --arg d "$digest" --argjson s "$(size "$digest")" \
      '. + [{mediaType: "application/vnd.oci.image.layer.v1.tar+gzip", digest: $d, size: $s}]' <<<"$layers")
    history=$(jq -c --arg at "$created" --arg by "$me: ${entry#*=}" '. + [{created: $at, created_by: $by}]' <<<"$history")
  done
  jq -c --argjson ids "$diff_ids" --argjson history "$history" --arg at "$created" --arg arch "$arch" '{
    architecture: $arch, os: "linux", created: $at, config: .,
    rootfs: {type: "layers", diff_ids: $ids}, history: $history}' "$work/run.json" > "$work/config.json"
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
}

# finish NAME: writes the index and prints its digest.
finish() {
  echo '{"imageLayoutVersion":"1.0.0"}' > "$out/oci-layout"
  jq -cn --argjson m "$manifests" \
    '{schemaVersion: 2, mediaType: "application/vnd.oci.image.index.v1+json", manifests: $m}' > "$out/index.json"
  # One architecture is for `docker load`: containerd's image store takes the name from the index, the older store from
  # manifest.json. The pushed index carries neither.
  if [ "$(jq length <<<"$manifests")" = 1 ]; then
    jq -c . <<<"$legacy" > "$out/manifest.json"
    jq -c --arg n "docker.io/library/$1" '.manifests[0].annotations = {"io.containerd.image.name": $n}' \
      "$out/index.json" > "$work/index.json"
    mv "$work/index.json" "$out/index.json"
  fi
  echo "sha256:$(sha256sum "$out/index.json" | cut -d' ' -f1)"
}
