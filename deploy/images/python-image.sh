#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Builds one of our Python images as an OCI layout in OUT and prints the digest of its index: the official Python image
# cut down to the packages python-packages.txt names (image-layout.sh), the Python packages of the image's lock files
# as wheels, and the sandbox agent. No container runs and nothing is compiled from source, so one machine makes both
# architectures.
# kernel  what a notebook's Python session runs in:
#           /opt/krishiv/bridge  the kernel bridge (deploy/kernel-bridge), its own environment
#           /opt/krishiv/kernel  the environment of a person's cells (python/kernel)
# Every image also has /opt/krishiv/{krishiv-sandboxd,krishiv-sandbox-files}, as the sandbox backend expects.
# layer 1 the system and Python: without pip, IDLE, Tk and the modules that load GPL libraries (readline, gdbm)
# layer 2 the environments: wheels only, each checked against the hashes of its lock file and python-licences.txt
# layer 3 the agent and our license files
# Python files are compiled here, since a sandbox's root is read-only. The same inputs give the same digest.
# The user is 10001, as the backend sets it; the entrypoint is the agent.
# Usage: CRANE=<crane> UV=<uv> SOURCE_DATE_EPOCH=<seconds> python-image.sh OUT IMAGE NAME VERSION REVISION BIN_DIR [ARCH...]
#   OUT      a folder that does not exist yet. With one ARCH, `tar -C OUT -c . | docker load` loads it as NAME
#   BIN_DIR  holds <arch>/krishiv-sandboxd and <arch>/krishiv-sandbox-files
#   ARCH     amd64 and arm64 by default
#   PYTHON   a Python 3.13 of this machine; by default the one uv finds or installs
# Needs what image-layout.sh needs, and uv.
set -euo pipefail

usage="usage: python-image.sh OUT IMAGE NAME VERSION REVISION BIN_DIR [ARCH...]"
out="${1:?$usage}"
image="${2:?$usage}"
name="${3:?$usage}"
version="${4:?$usage}"
revision="${5:?$usage}"
bin_dir="${6:?$usage}"
shift 6
[ $# -gt 0 ] || set -- amd64 arm64
crane="${CRANE:?CRANE names the crane binary}"
uv="${UV:?UV names the uv binary}"
epoch="${SOURCE_DATE_EPOCH:?SOURCE_DATE_EPOCH is the commit time}"
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
py=3.13
# What image-layout.sh reads.
# shellcheck disable=SC2034
{
  me=python-image.sh
  packages="$here/python-packages.txt"
  fixes="$here/python-fixes.txt"
  debs="${PYTHON_FIXES_DEBS:-}"
  lib="usr/local/lib/python3\\.13"
  # Python as its official image installs it, the certificates, and what the loader and the name service read.
  unowned="^(usr/local/bin/python[0-9.]*|usr/local/lib/libpython3[0-9.]*\\.so[0-9.]*|$lib/.*[^/]|etc/ssl/certs/.*[^/]|etc/(ld\\.so\\.cache|ld\\.so\\.conf|nsswitch\\.conf|localtime)|etc/ld\\.so\\.conf\\.d/.*[^/])\$"
  # Left out: manuals and service files; of Python its installer, its graphical programs, its tests, the files to
  # build against it, and the modules that load GPL libraries.
  unwanted="^usr/share/(man|locale|info|lintian|bug|bash-completion|doc/.*/(changelog|examples|NEWS))|^usr/lib/systemd/|^etc/(init\\.d|cron|pam\\.d|logrotate\\.d)|^$lib/(site-packages|idlelib|tkinter|turtledemo|turtle\\.py|test|ensurepip|config-3)|^$lib/lib-dynload/(readline|_gdbm|_dbm|_tkinter|_test|_ctypes_test|_xx|xx)"
}
# shellcheck source=deploy/images/image-layout.sh
. "$here/image-layout.sh"

# What the image holds: folder under /opt/krishiv = the project whose lock file it installs.
case "$image" in
  kernel)
    environments=("bridge=$repo/deploy/kernel-bridge" "kernel=$here/python/kernel")
    path=/opt/krishiv/kernel/bin title=krishiv-kernel
    description="The Python kernel of Krishiv notebooks" ;;
  *) die "no image '$image' (kernel)" ;;
esac

begin
python="${PYTHON:-}"
if [ -z "$python" ]; then
  python=$("$uv" python find --no-config --no-project "$py" 2>/dev/null) || {
    "$uv" python install --no-config "$py"
    python=$("$uv" python find --no-config --no-project "$py")
  }
fi
have=$("$python" -I -c 'import sys; print("%d.%d" % sys.version_info[:2])')
[ "$have" = "$py" ] || die "$python is Python $have, the image has $py"

# environment ROOT FOLDER PROJECT PLATFORM: a virtual environment at /opt/krishiv/FOLDER with the lock file's packages.
environment() {
  local venv="$1/opt/krishiv/$2" site="$1/opt/krishiv/$2/lib/python$py/site-packages" list="$work/$2.txt" program
  mkdir -p "$venv/bin" "$site"
  "$uv" export --no-config --quiet --frozen --no-emit-project --project "$3" --python "$python" > "$list"
  "$uv" pip install --no-config --quiet --no-deps --only-binary :all: --require-hashes --link-mode copy \
    --python "$python" --python-version "$py" --python-platform "$4" --target "$site" -r "$list"
  # Programs with this machine's interpreter in their first line, manuals and kernel descriptions nothing here reads.
  rm -rf "${site:?}/bin" "${site:?}/share" "${site:?}/.lock"
  "$python" -I "$here/python_env.py" "$site" "$here/python-licences.txt" "$repo/licensing.toml" \
    || die "the licences of $2 are not settled"
  printf '%s\n' 'home = /usr/local/bin' 'include-system-site-packages = false' > "$venv/pyvenv.cfg"
  ln -s "/usr/local/bin/python$py" "$venv/bin/python"
  for program in python3 "python$py"; do ln -s python "$venv/bin/$program"; done
}

for arch in "$@"; do
  case "$arch" in
    amd64) platform=x86_64-manylinux_2_28 machine='X86-64' ;;
    arm64) platform=aarch64-manylinux_2_28 machine='AArch64' ;;
    *) die "unknown architecture $arch" ;;
  esac
  root="$work/root-$arch"
  cut_base "$arch" "$root"
  [ -f "$root/usr/local/bin/python$py" ] || die "$base (linux/$arch) has no /usr/local/bin/python$py"
  # A link through /etc/alternatives in the base, which no package owns.
  [ -e "$root/usr/bin/awk" ] || ln -s mawk "$root/usr/bin/awk"

  for entry in "${environments[@]}"; do environment "$root" "${entry%%=*}" "${entry#*=}" "$platform"; done
  if [ "$image" = kernel ]; then
    bridge="$root/opt/krishiv/bridge/lib/python$py/site-packages/krishiv_kernel_bridge"
    mkdir "$bridge"
    cp "$repo"/deploy/kernel-bridge/krishiv_kernel_bridge/*.py "$bridge/"
  fi
  # `unchecked-hash`: the compiled file does not hold the source's time, and is used without reading the source.
  # Not with -I, which would ignore the fixed hash seed.
  PYTHONHASHSEED=0 "$python" -P -s -m compileall -q -j 1 --invalidation-mode unchecked-hash -s "$root" -p / \
    "$root/usr/local/lib/python$py" "$root/opt/krishiv" || die "a Python file does not compile"

  docs="$root/usr/share/doc/krishiv-platform"
  mkdir -p "$docs"
  for file in LICENSE LICENSE-APACHE NOTICE; do install -m 0644 "$repo/$file" "$docs/$file"; done
  for program in krishiv-sandboxd krishiv-sandbox-files; do
    [ -f "$bin_dir/$arch/$program" ] || die "no $bin_dir/$arch/$program"
    readelf -hW "$bin_dir/$arch/$program" 2>/dev/null | grep -q "Machine:.*$machine" || die "$program is not for linux/$arch"
    install -m 0755 "$bin_dir/$arch/$program" "$root/opt/krishiv/$program"
  done
  chmod -R u=rwX,go=rX "$root/opt"
  finish_root "$root" 'krishiv:x:10001:10001::/home:/bin/bash' 'krishiv:x:10001:'
  check_libraries "$arch" "$root"

  layer 0 -C "$root" --exclude=./opt --exclude=./usr/share/doc/krishiv-platform -cf "$work/system.tar" .
  layer 0 -C "$root" --exclude='opt/krishiv/krishiv-*' -cf "$work/environments.tar" opt
  layer 0 -C "$root" -cf "$work/agent.tar" opt/krishiv/krishiv-sandboxd opt/krishiv/krishiv-sandbox-files \
    usr/share/doc/krishiv-platform

  jq -cn --arg v "$version" --arg r "$revision" --arg b "$base" --arg t "$title" --arg d "$description" \
    --arg path "$path:/usr/local/bin:/usr/bin:/bin" '{
      User: "10001:10001", WorkingDir: "/", Entrypoint: ["/opt/krishiv/krishiv-sandboxd"],
      Env: ["PATH=" + $path, "LANG=C.UTF-8"],
      Labels: {
        "io.krishiv.base.image": $b,
        "org.opencontainers.image.title": $t,
        "org.opencontainers.image.description": $d,
        "org.opencontainers.image.source": "https://github.com/KrishivAI/krishiv-platform",
        "org.opencontainers.image.version": $v,
        "org.opencontainers.image.revision": $r}}' > "$work/run.json"
  add_image "$arch" "$name" "$work/system.tar=system and Python" "$work/environments.tar=Python packages" \
    "$work/agent.tar=sandbox agent"
done
finish "$name"
