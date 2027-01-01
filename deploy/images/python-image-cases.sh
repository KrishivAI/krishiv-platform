#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# The cases of python-image.sh that need no registry, no network, no Docker and no Python 3.13: a stand-in crane serves
# a small base made here, and a stand-in uv installs one small package. What must pass: the image holds the kept
# files, both environments and the agent, Python without the parts it leaves out, and the same inputs give the same
# digest. What must stop the build: a package that is not on the licence list, or has another version, a licence
# licensing.toml does not allow, a package without a licence text, a missing program or one of the other architecture,
# a base without Python, a library nobody brings, and another Python on this machine.
# The shared part (image-layout.sh) has more cases in postgres-image-cases.sh; python-image-test.sh tests the real image.
# Needs what python-image.sh needs, but uv; any Python from 3.11 on.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
dir=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/python-cases.XXXXXX")
trap 'rm -rf "${dir:?}"' EXIT
fails=0
py=usr/local/lib/python3.13

s="$dir/s/deploy/images"
mkdir -p "$s/python/kernel" "$dir/s/deploy/kernel-bridge/krishiv_kernel_bridge" "$dir/bin"
cp "$here/python-image.sh" "$here/image-layout.sh" "$here/python_env.py" "$s/"
echo 'BRIDGE = 1' > "$dir/s/deploy/kernel-bridge/krishiv_kernel_bridge/__init__.py"
for file in LICENSE LICENSE-APACHE NOTICE; do echo "$file" > "$dir/s/$file"; done
echo 'allowed = ["MIT", "Apache-2.0"]' > "$dir/s/licensing.toml"
: > "$s/python-fixes.txt"

# The base's file system as crane would export it.
b="$dir/base"
mkdir -p "$b"/{etc/ssl/certs,var/lib/dpkg/info,usr/{bin,lib/ssl,share/{man,doc/tool}},usr/local/bin,$py/{json,test,idlelib,lib-dynload,site-packages/pip}}
cp "$(type -P true)" "$b/usr/bin/tool"
cp "$b/usr/bin/tool" "$b/usr/local/bin/python3.13"
cp "$b/usr/bin/tool" "$b/usr/local/bin/pip3"
readelf -dW "$b/usr/bin/tool" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p' | while read -r l; do echo lib > "$b/usr/lib/$l"; done
echo unkept > "$b/usr/bin/other"
echo page > "$b/usr/share/man/tool.1"
echo license > "$b/usr/share/doc/tool/copyright"
echo root > "$b/etc/ssl/certs/ca-certificates.crt"
echo 'X = {"a", "b", "c"}' | tee "$b/$py/json/decoder.py" "$b/$py/test/one.py" "$b/$py/idlelib/one.py" \
  "$b/$py/site-packages/pip/one.py" > /dev/null
echo module | tee "$b/$py/lib-dynload/readline.cpython-313.so" "$b/$py/lib-dynload/_gdbm.cpython-313.so" > /dev/null
printf '%s\n' /. /bin /bin/tool /usr/share/man/tool.1 /usr/share/doc/tool/copyright > "$b/var/lib/dpkg/info/tool.list"
(cd "$b" && find usr/lib -maxdepth 1 -type f -printf '/%p\n') > "$b/var/lib/dpkg/info/libs:amd64.list"
cp "$b/var/lib/dpkg/info/libs:amd64.list" "$b/var/lib/dpkg/info/libs:arm64.list"
for p in tool libs; do
  printf 'Package: %s\nStatus: install ok installed\nArchitecture: any\nVersion: 1.0\n\n' "$p"
done > "$b/var/lib/dpkg/status"
base() { tar -C "$b" -cf "$dir/base.tar" etc usr var; }
base

cat > "$dir/bin/crane" <<'E2'
#!/usr/bin/env bash
set -euo pipefail
case "$1" in
  digest) echo "sha256:$(printf '%s' "$3" | sha256sum | cut -d' ' -f1)" ;;
  export) cp "$CASE_DIR/base.tar" "$3" ;;
  config)
    for a in amd64 arm64; do
      if [ "${2#*@}" = "sha256:$(printf 'linux/%s' "$a" | sha256sum | cut -d' ' -f1)" ]; then
        echo '{"architecture":"'"$a"'","os":"linux","config":{"Env":["PYTHON_VERSION=3.13.1"]}}'
      fi
    done ;;
  *) exit 1 ;;
esac
E2
# `uv export` prints a list, `uv pip install … --target SITE …` puts the package `small` there.
cat > "$dir/bin/uv" <<'E2'
#!/usr/bin/env bash
set -euo pipefail
[ "$1" = pip ] || { echo 'small==1.0'; exit 0; }
case " $* " in *' --only-binary :all: '*) ;; *) exit 1 ;; esac
case " $* " in *' --require-hashes '*) ;; *) exit 1 ;; esac
while [ "$1" != --target ]; do shift; done
mkdir -p "$2/small" "$2/bin" "$2/small-1.0.dist-info/licenses"
echo 'Y = {"d", "e", "f"}' > "$2/small/__init__.py"
echo '#!/this/machine/python' > "$2/bin/small"
printf 'Metadata-Version: 2.4\nName: Small\nVersion: 1.0\n' > "$2/small-1.0.dist-info/METADATA"
[ -n "${CASE_NO_LICENCE:-}" ] || echo text > "$2/small-1.0.dist-info/licenses/LICENSE"
E2
# This machine's Python, which says it is the image's.
cat > "$dir/bin/python" <<'E2'
#!/usr/bin/env bash
case "$*" in *sys.version_info*) echo "${CASE_PYTHON:-3.13}" ;; *) exec python3 "$@" ;; esac
E2
chmod +x "$dir/bin/"*

# The agent's programs: for arm64 the same file with that machine in its header.
programs() {
  rm -rf "${dir:?}/programs"
  for arch in amd64 arm64; do
    mkdir -p "$dir/programs/$arch"
    for program in krishiv-sandboxd krishiv-sandbox-files; do cp "$b/usr/bin/tool" "$dir/programs/$arch/$program"; done
  done
  for program in krishiv-sandboxd krishiv-sandbox-files; do
    printf '\xb7' | dd of="$dir/programs/arm64/$program" bs=1 seek=18 conv=notrunc status=none
  done
}
programs

lists() { # PACKAGES LICENCES
  { echo "base python@sha256:$(printf 'a%.0s' {1..64})"; printf '%s\n' "$1"; } > "$s/python-packages.txt"
  printf '%s\n' "$2" > "$s/python-licences.txt"
}
build() { # OUT [IMAGE]
  rm -rf "${dir:?}/$1"
  CASE_DIR="$dir" CRANE="$dir/bin/crane" UV="$dir/bin/uv" PYTHON="$dir/bin/python" SOURCE_DATE_EPOCH=0 RUNNER_TEMP="$dir" \
    "$s/python-image.sh" "$dir/$1" "${2:-kernel}" t:t 1 r "$dir/programs"
}
refuse() { # NAME MESSAGE [IMAGE]
  if build bad "${3:-kernel}" > "$dir/log" 2>&1; then echo "FAIL $1: the build passed"; fails=$((fails + 1))
  elif ! grep -qF -- "$2" "$dir/log"; then echo "FAIL $1: no '$2' in:"; cat "$dir/log"; fails=$((fails + 1)); fi
}
check() { if [ "$2" != "$3" ]; then echo "FAIL $1: expected '$2', got '$3'"; fails=$((fails + 1)); fi; }

keep=$'tool\nlibs' licence='small 1.0 MIT'
lists "$keep" "$licence"
first=$(build plain)
check "the same inputs give the same digest" "$first" "$(build again)"
check "architectures" "amd64 arm64" "$(jq -r '[.manifests[].platform.architecture] | join(" ")' "$dir/plain/index.json")"
blob() { echo "$dir/plain/blobs/sha256/${1#sha256:}"; }
manifest=$(blob "$(jq -r '.manifests[0].digest' "$dir/plain/index.json")")
config=$(blob "$(jq -r '.config.digest' "$manifest")")
check "user and entrypoint" "10001:10001 /opt/krishiv/krishiv-sandboxd" "$(jq -r '.config | .User + " " + .Entrypoint[0]' "$config")"
check "three layers" 3 "$(jq '.layers | length' "$manifest")"
r="$dir/root"
mkdir "$r"
for layer in $(jq -r '.layers[].digest' "$manifest"); do tar -xzf "$(blob "$layer")" -C "$r"; done
holds() { if [ -e "$r/$1" ] || [ -L "$r/$1" ]; then echo yes; else echo no; fi; }
for path in usr/bin/tool usr/local/bin/python3.13 $py/json/decoder.py etc/ssl/certs/ca-certificates.crt \
  usr/share/doc/tool/copyright usr/share/doc/krishiv-platform/LICENSE opt/krishiv/krishiv-sandboxd \
  opt/krishiv/krishiv-sandbox-files opt/krishiv/{bridge,kernel}/{pyvenv.cfg,bin/python3.13} \
  opt/krishiv/{bridge,kernel}/lib/python3.13/site-packages/small/__init__.py \
  opt/krishiv/bridge/lib/python3.13/site-packages/krishiv_kernel_bridge/__init__.py; do
  check "$path" yes "$(holds "$path")"
done
for path in usr/bin/other usr/local/bin/pip3 usr/share/man/tool.1 $py/test $py/idlelib $py/site-packages/pip \
  $py/lib-dynload/readline.cpython-313.so $py/lib-dynload/_gdbm.cpython-313.so \
  opt/krishiv/{bridge,kernel}/lib/python3.13/site-packages/bin \
  opt/krishiv/kernel/lib/python3.13/site-packages/krishiv_kernel_bridge; do
  check "$path" no "$(holds "$path")"
done
check "compiled files" 4 "$(find "$r" -name '*.pyc' | wc -l)"

refuse "another image" "no image 'dbt' (kernel)" dbt
lists "$keep" 'other 1.0 MIT'
refuse "a package that is not on the list" "small 1.0 is not on the licence list"
lists "$keep" 'small 0.9 MIT'
refuse "another version than the list's" "small is 1.0, the licence list says 0.9"
lists "$keep" 'small 1.0 GPL-3.0-only'
refuse "a licence that is not allowed" "licensing.toml does not allow GPL-3.0-only"
lists "$keep" "$licence"
CASE_NO_LICENCE=1 refuse "no licence text" "small carries no licence text"
CASE_PYTHON=3.12 refuse "another Python" "is Python 3.12, the image has 3.13"
rm "$dir/programs/arm64/krishiv-sandbox-files"
refuse "a missing program" "programs/arm64/krishiv-sandbox-files"
programs
cp "$dir/programs/amd64/krishiv-sandboxd" "$dir/programs/arm64/krishiv-sandboxd"
refuse "a program of the other architecture" "krishiv-sandboxd is not for linux/arm64"
programs
lists tool "$licence"
refuse "a library nobody brings" "needs libc.so.6: add the package"
lists "$keep" "$licence"
rm "$b/usr/local/bin/python3.13"
base
refuse "a base without Python" "has no /usr/local/bin/python3.13"

[ "$fails" -eq 0 ] || exit 1
echo "python-image-cases: ok"
