#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# The cases of postgres-image.sh that need no registry, no network and no Docker: a stand-in crane serves a small base
# made here, and one .deb built here is the security update. What must pass: only the kept packages' files are in the
# image, a listed update replaces its package's files and dpkg entry, and the same inputs give the same digest. What
# must stop the build: a base with another package version than the list says, a .deb with another SHA-256, an update
# for one architecture only or for a package not kept, a package the base lacks, a library nobody brings, and an
# entrypoint that does not call gosu. The real image is tested by postgres-image-test.sh.
# Needs what postgres-image.sh needs.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
dir=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/postgres-cases.XXXXXX")
trap 'rm -rf "${dir:?}"' EXIT
fails=0

mkdir -p "$dir/s" "$dir/debs" "$dir/bin"
cp "$here/postgres-image.sh" "$here/image-layout.sh" "$dir/s/"
digest="sha256:$(printf 'a%.0s' {1..64})"

# make_base ENTRYPOINT-LINE: the base's file system as crane would export it.
make_base() {
  local b="$dir/base"
  rm -rf "${dir:?}/base"
  mkdir -p "$b"/{etc,var/lib/dpkg/info,usr/{bin,local/bin,lib/locale/C.utf8,share/{man,doc/tool,postgresql/16}}}
  cp "$(type -P true)" "$b/usr/bin/tool"
  cp "$b/usr/bin/tool" "$b/usr/bin/other"
  echo unkept > "$b/usr/bin/gosu"
  readelf -dW "$b/usr/bin/tool" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' | while read -r l; do echo lib > "$b/usr/lib/$l"; done
  echo page > "$b/usr/share/man/tool.1"
  echo license > "$b/usr/share/doc/tool/copyright"
  echo C > "$b/usr/lib/locale/C.utf8/LC_CTYPE"
  echo hosts > "$b/etc/nsswitch.conf"
  ln -s /usr/share/zoneinfo/UTC "$b/etc/localtime"
  echo "listen_addresses = '*'" > "$b/usr/share/postgresql/postgresql.conf.sample"
  ln -s ../postgresql.conf.sample "$b/usr/share/postgresql/16/postgresql.conf.sample"
  printf '#!/bin/bash\n%s\n' "$1" > "$b/usr/local/bin/docker-entrypoint.sh"
  # The list names /bin, as a package from before the merged /usr does.
  printf '%s\n' /. /bin /bin/tool /bin/other /usr/share/man/tool.1 /usr/share/doc/tool/copyright > "$b/var/lib/dpkg/info/tool.list"
  (cd "$b" && find usr/lib -maxdepth 1 -type f -printf '/%p\n') > "$b/var/lib/dpkg/info/libs:amd64.list"
  cp "$b/var/lib/dpkg/info/libs:amd64.list" "$b/var/lib/dpkg/info/libs:arm64.list"
  echo /usr/share/postgresql/16/postgresql.conf.sample > "$b/var/lib/dpkg/info/postgresql-16.list"
  echo /usr/bin/gosu > "$b/var/lib/dpkg/info/extra.list"
  for p in tool:1.0 libs:1.0 postgresql-16:16.16-1 extra:1.0; do
    printf 'Package: %s\nStatus: install ok installed\nArchitecture: any\nVersion: %s\n\n' "${p%%:*}" "${p#*:}"
  done > "$b/var/lib/dpkg/status"
  tar -C "$b" -cf "$dir/base.tar" etc usr var
}
# shellcheck disable=SC2016 # the line of the entrypoint, not expanded here
gosu='exec gosu postgres "$BASH_SOURCE" "$@"'
make_base "$gosu"

cat > "$dir/bin/crane" <<'E2'
#!/usr/bin/env bash
set -euo pipefail
case "$1" in
  digest) echo "sha256:$(printf '%s' "$3" | sha256sum | cut -d' ' -f1)" ;;
  export) cp "$CASE_DIR/base.tar" "$3" ;;
  config)
    for a in amd64 arm64; do
      if [ "${2#*@}" = "sha256:$(printf 'linux/%s' "$a" | sha256sum | cut -d' ' -f1)" ]; then
        echo '{"architecture":"'"$a"'","os":"linux","config":{"Env":["GOSU_VERSION=1","PG_MAJOR=16"],"StopSignal":"SIGINT"}}'
      fi
    done ;;
  *) exit 1 ;;
esac
E2
chmod +x "$dir/bin/crane"

# The update: tool 1.1.
mkdir -p "$dir/pkg/DEBIAN" "$dir/pkg/usr/bin" "$dir/pkg/usr/share/man" "$dir/pkg/usr/share/doc/tool"
cp "$dir/base/usr/bin/tool" "$dir/pkg/usr/bin/tool"
echo fixed > "$dir/pkg/usr/share/doc/tool/copyright"
echo page > "$dir/pkg/usr/share/man/tool.1"
printf 'Package: tool\nVersion: 1.1\nArchitecture: all\nMaintainer: t <t@example.com>\nDescription: t\n' > "$dir/pkg/DEBIAN/control"
dpkg-deb --root-owner-group -b "$dir/pkg" "$dir/debs/tool_1.1_all.deb" > /dev/null
sum=$(sha256sum "$dir/debs/tool_1.1_all.deb" | cut -d' ' -f1)
fix() { printf '%s\n' "$1 ${2:-tool} ${3:-1.0} 1.1 ${4:-$sum} pool/main/t/tool/tool_1.1_all.deb"; }

lists() { # PACKAGES FIXES
  { echo "base postgres@$digest"; printf '%s\n' "$1"; } > "$dir/s/postgres-packages.txt"
  printf '%s\n' "$2" > "$dir/s/postgres-fixes.txt"
}
build() { # OUT [ARCH...]
  local out="$1"; shift
  rm -rf "${dir:?}/$out"
  CASE_DIR="$dir" CRANE="$dir/bin/crane" SOURCE_DATE_EPOCH=0 POSTGRES_FIXES_DEBS="$dir/debs" RUNNER_TEMP="$dir" \
    "$dir/s/postgres-image.sh" "$dir/$out" t:t 1 r "$@"
}
refuse() { # NAME MESSAGE
  if build bad > "$dir/log" 2>&1; then echo "FAIL $1: the build passed"; fails=$((fails + 1))
  elif ! grep -qF "$2" "$dir/log"; then echo "FAIL $1: no '$2' in:"; cat "$dir/log"; fails=$((fails + 1)); fi
}
check() { if [ "$2" != "$3" ]; then echo "FAIL $1: expected '$2', got '$3'"; fails=$((fails + 1)); fi; }
# The files of the first architecture's first layer.
files() {
  local m l
  m=$(jq -r '.manifests[0].digest' "$dir/$1/index.json")
  l=$(jq -r '.layers[0].digest' "$dir/$1/blobs/sha256/${m#sha256:}")
  mkdir -p "$dir/$1-root"
  tar -xzf "$dir/$1/blobs/sha256/${l#sha256:}" -C "$dir/$1-root"
}

keep=$'tool\nlibs\npostgresql-16'
lists "$keep" ""
first=$(build plain)
check "the same inputs give the same digest" "$first" "$(build again)"
files plain
r="$dir/plain-root"
check "a package not kept" no "$([ -e "$r/usr/bin/gosu" ] && echo yes || echo no)"
check "man pages" no "$([ -e "$r/usr/share/man/tool.1" ] && echo yes || echo no)"
check "the license" license "$(cat "$r/usr/share/doc/tool/copyright")"
check "a file listed under /bin" yes "$([ -x "$r/usr/bin/tool" ] && echo yes || echo no)"
check "the sample configuration is a file" "listen_addresses = '*'" "$([ -L "$r/usr/share/postgresql/16/postgresql.conf.sample" ] || cat "$r/usr/share/postgresql/16/postgresql.conf.sample")"
# shellcheck disable=SC2016 # as above
check "the entrypoint" 'exec env HOME=/var/lib/postgresql setpriv --reuid=postgres --regid=postgres --init-groups --inh-caps=-all -- "$BASH_SOURCE" "$@"' "$(tail -1 "$r/usr/local/bin/docker-entrypoint.sh")"
check "dpkg entries" "libs postgresql-16 tool" "$(cd "$r/var/lib/dpkg/status.d" && echo *)"
check "architectures" "amd64 arm64" "$(jq -r '[.manifests[].platform.architecture] | join(" ")' "$dir/plain/index.json")"

lists "$keep" "$(fix amd64; fix arm64)"
build fixed > /dev/null
files fixed
check "an update's files" fixed "$(cat "$dir/fixed-root/usr/share/doc/tool/copyright")"
check "an update's dpkg entry" "Version: 1.1" "$(grep ^Version "$dir/fixed-root/var/lib/dpkg/status.d/tool")"
check "an update's man page" no "$([ -e "$dir/fixed-root/usr/share/man/tool.1" ] && echo yes || echo no)"

lists $'tool usr/bin/t*\nlibs\npostgresql-16' ""
build some > /dev/null
files some
check "a pattern keeps its files and the license" "tool copyright" \
  "$(cd "$dir/some-root/usr/bin" && ls tool other 2>/dev/null) $(ls "$dir/some-root/usr/share/doc/tool")"
lists "$keep" "$(fix amd64 tool 0.9; fix arm64 tool 0.9)"
refuse "another base version" "has tool 1.0, the list says 0.9"
lists "$keep" "$(fix amd64 tool 1.0 "${digest#sha256:}"; fix arm64 tool 1.0 "${digest#sha256:}")"
refuse "another SHA-256" "does not have the pinned SHA-256"
lists "$keep" "$(fix amd64)"
refuse "one architecture only" "lists tool for one architecture only"
lists "$keep" "$(fix amd64 extra; fix arm64 extra)"
refuse "an update for a package not kept" "which postgres-packages.txt does not keep"
lists "$keep"$'\nabsent' ""
refuse "a package the base lacks" "has no absent"
lists $'tool\npostgresql-16' ""
refuse "a library nobody brings" "needs libc.so.6: add the package"
make_base 'exec su-exec postgres "$@"'
lists "$keep" ""
refuse "another entrypoint" "does not drop privileges as expected"

[ "$fails" -eq 0 ] || exit 1
echo "postgres-image-cases: ok"
