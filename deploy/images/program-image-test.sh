#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for program-image.sh against a local registry (crane registry serve): the pinned base is replaced by a small
# two-architecture stand-in and base-fixes.sh by a script that writes a one-file layer. What must pass, for all
# images: an index of both architectures whose image runs the first program as 65532 and holds that architecture's
# programs. What must fail: an unknown image, a missing program, a failing base-fixes.sh, a config other than the one
# set, a printed index other than the checked images. CI runs it in the policy job. CRANE names crane (default:
# ci-tool.sh's).
set -euo pipefail
root=$(git rev-parse --show-toplevel)
crane="${CRANE:-$("$root/.github/scripts/ci-tool.sh" crane)}"
dir=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null; rm -rf "$dir"' EXIT
fails=0

mkdir -p "$dir/s" "$dir/bin" "$dir/reg" "$dir/repo"
cp "$root/deploy/images/program-image.sh" "$dir/s/"
cat > "$dir/s/base-fixes.sh" <<'EOS'
#!/usr/bin/env bash
set -euo pipefail
[ -z "${BASE_FIXES_FAIL:-}" ] || { echo "base-fixes.sh: stand-in failure" >&2; exit 1; }
d=$(mktemp -d); mkdir -p "$d/var/lib/dpkg/status.d"; echo "Package: libc6 ($2)" > "$d/var/lib/dpkg/status.d/libc6"
tar --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner -C "$d" -cf "$3" var/lib/dpkg/status.d/libc6
rm -rf "$d"
EOS
# A crane wrapper: the pinned base becomes the stand-in; TAMPER=user sets another user after the script's mutate,
# TAMPER=index makes `index append` push and print an index of the first image only.
cat > "$dir/bin/crane" <<'EOS'
#!/usr/bin/env bash
if [ "${1:-}" = append ]; then
  a=()
  while [ $# -gt 0 ]; do
    if [ "$1" = -b ] && [[ "$2" == gcr.io/* ]]; then a+=(-b "$(cat "$TEST_DIR/base")"); shift 2
    else a+=("$1"); shift; fi
  done
  exec "$REAL_CRANE" "${a[@]}"
fi
if [ "${TAMPER:-}" = user ] && [ "${1:-}" = mutate ]; then
  set=$("$REAL_CRANE" "$@") && exec "$REAL_CRANE" mutate "$set" -t "$4" --user 0:0
fi
if [ "${TAMPER:-}" = index ] && [ "${1:-}:${2:-}" = index:append ]; then
  first= tag=
  while [ $# -gt 0 ]; do
    case "$1" in -m) [ -n "$first" ] || first=$2; shift ;; -t) tag=$2; shift ;; esac
    shift
  done
  exec "$REAL_CRANE" index append -m "$first" -t "$tag"
fi
exec "$REAL_CRANE" "$@"
EOS
chmod +x "$dir/s/"*.sh "$dir/bin/crane"

# The registry, on a free port.
for _ in 1 2 3 4 5; do
  port=$((20000 + RANDOM % 20000))
  "$crane" registry serve --address "127.0.0.1:$port" --disk "$dir/reg" > "$dir/reg.log" 2>&1 &
  pid=$!
  for _ in $(seq 50); do "$crane" catalog "127.0.0.1:$port" > /dev/null 2>&1 && break 2; sleep 0.1; done
  kill "$pid" 2>/dev/null || true; pid=
done
[ -n "$pid" ] || { echo "program-image-test: no local registry" >&2; exit 1; }
reg="127.0.0.1:$port"

# The stand-in base: one layer per architecture, an index of both.
echo base > "$dir/repo/base"
tar --mtime=@0 -C "$dir/repo" -cf "$dir/base.tar" base
ms=()
for arch in amd64 arm64; do
  "$crane" append --oci-empty-base -f "$dir/base.tar" -t "$reg/base:$arch" 2>/dev/null > /dev/null
  "$crane" mutate "$reg/base:$arch" -t "$reg/base:$arch" --set-platform "linux/$arch" 2>/dev/null > /dev/null
  ms+=(-m "$reg/base@$("$crane" digest "$reg/base:$arch")")
done
"$crane" index append "${ms[@]}" -t "$reg/base:1" 2>/dev/null > /dev/null
echo "$reg/base@$("$crane" digest "$reg/base:1")" > "$dir/base"

# The programs and the files the script takes from the working folder.
programs=(krishiv-egress-proxy krishiv-sandboxd krishiv-sandbox-files krishiv-dataplane krishiv-collector krishiv-operator krishiv-router)
for arch in amd64 arm64; do
  mkdir -p "$dir/in/$arch"
  for p in "${programs[@]}"; do echo "$p for $arch" > "$dir/in/$arch/$p"; done
done
mkdir -p "$dir/half/amd64"; cp "$dir/in/amd64/"* "$dir/half/amd64/"
mkdir -p "$dir/one"; cp -R "$dir/in/." "$dir/one/"; rm "$dir/one/arm64/krishiv-sandbox-files"
for f in LICENSE LICENSE-APACHE NOTICE; do echo "$f" > "$dir/repo/$f"; done

run() { # LABEL WANT_EXIT IMAGE BIN_DIR [ENV=VALUE...]
  local label=$1 want=$2 name=$3 bins=$4; shift 4
  local got=0
  (cd "$dir/repo" && env "$@" CRANE="$dir/bin/crane" REAL_CRANE="$crane" TEST_DIR="$dir" SOURCE_DATE_EPOCH=1700000000 \
    "$dir/s/program-image.sh" "$name" "$reg/$name" 9.9.9 0123456789abcdef "$bins") > "$dir/out" 2> "$dir/err" || got=$?
  if { [ "$want" = 0 ] && [ "$got" = 0 ]; } || { [ "$want" != 0 ] && [ "$got" != 0 ]; }; then
    echo "ok   $label"
  else
    echo "FAIL $label: exit $got, wanted $want"; grep -v ' pushed blob\| existing blob' "$dir/err" | tail -5 | sed 's/^/     /'
    fails=$((fails + 1))
  fi
}
check() { # LABEL COMMAND...
  local label=$1; shift
  if "$@"; then echo "ok   $label"; else echo "FAIL $label"; fails=$((fails + 1)); fi
}

images() { # IMAGE FOLDER LICENSE PROGRAM...
  local name=$1 folder=$2 license=$3 out arch cfg p; shift 3
  run "$name: good programs" 0 "$name" "$dir/in"
  out=$(cat "$dir/out")
  check "$name: prints the index by digest" grep -qE "^$reg/$name@sha256:[0-9a-f]{64}$" "$dir/out"
  check "$name: index of linux/amd64 and linux/arm64" jq -e \
    '[.manifests[].platform | .os + "/" + .architecture] | sort == ["linux/amd64","linux/arm64"]' \
    <<<"$("$crane" manifest "$out")" > /dev/null
  for arch in amd64 arm64; do
    cfg=$("$crane" config --platform "linux/$arch" "$out")
    # shellcheck disable=SC2016 # $program and $license are jq variables
    check "$name $arch runs $1 as 65532" jq -e --arg program "$folder/$1" --arg license "$license" \
      '.config.Entrypoint == [$program] and .config.User == "65532:65532"
        and .config.Labels["org.opencontainers.image.licenses"] == $license' <<<"$cfg" > /dev/null
    rm -rf "$dir/fs"; mkdir -p "$dir/fs"
    "$crane" export --platform "linux/$arch" "$out" - | tar -x -C "$dir/fs"
    for p in "$@"; do
      check "$name $arch holds its own $p" cmp -s "$dir/fs$folder/$p" "$dir/in/$arch/$p"
      check "$name $arch: $p is executable" test -x "$dir/fs$folder/$p"
    done
    check "$name $arch keeps the base and the fixes" test -f "$dir/fs/base" -a -f "$dir/fs/var/lib/dpkg/status.d/libc6"
    check "$name $arch carries the Apache license" test -f "$dir/fs/usr/share/doc/krishiv-platform/LICENSE-APACHE"
  done
  run "$name: the same files give the same index" 0 "$name" "$dir/in"
  check "$name: byte-stable" test "$(cat "$dir/out")" = "$out"
}
images egress-proxy /usr/local/bin AGPL-3.0-only krishiv-egress-proxy
images sandbox-probe /opt/krishiv Apache-2.0 krishiv-sandboxd krishiv-sandbox-files
images dataplane /usr/local/bin AGPL-3.0-only krishiv-dataplane
images collector /usr/local/bin AGPL-3.0-only krishiv-collector
images operator /usr/local/bin AGPL-3.0-only krishiv-operator
images router /usr/local/bin AGPL-3.0-only krishiv-router

run "an unknown image" 1 sandbox "$dir/in"
run "an architecture is missing" 1 egress-proxy "$dir/half"
run "one program of two is missing" 1 sandbox-probe "$dir/one"
run "base-fixes.sh fails" 1 sandbox-probe "$dir/in" BASE_FIXES_FAIL=1
run "config other than the one set" 1 egress-proxy "$dir/in" TAMPER=user
run "printed index is not the checked images" 1 sandbox-probe "$dir/in" TAMPER=index

[ "$fails" = 0 ] || { echo "program-image-test: $fails case(s) failed"; exit 1; }
echo "program-image-test: all cases passed"
