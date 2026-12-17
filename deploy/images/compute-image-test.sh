#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for compute-image.sh against a local registry (crane registry serve) and a small two-architecture stand-in
# engine image; base-fixes.sh is replaced by a stand-in that writes a one-file layer. What must pass: the pushed index
# is the engine image plus that layer and the four labels. What must fail: an engine image not named by digest, a
# failing base-fixes.sh, a push that loses an engine layer, one that changes the config beyond the labels, and a
# printed index other than the checked images. A tag another writer moves after the push must not change what it prints.
# CI runs it in the policy job. CRANE names crane (default: ci-tool.sh's).
set -euo pipefail
root=$(git rev-parse --show-toplevel)
crane="${CRANE:-$("$root/.github/scripts/ci-tool.sh" crane)}"
dir=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null; rm -rf "$dir"' EXIT
fails=0

# The script under test, beside a stand-in base-fixes.sh (BASE_FIXES_FAIL=1 makes it fail).
mkdir -p "$dir/s" "$dir/bin" "$dir/reg"
cp "$root/deploy/images/compute-image.sh" "$dir/s/"
cat > "$dir/s/base-fixes.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[ -z "${BASE_FIXES_FAIL:-}" ] || { echo "base-fixes.sh: stand-in failure" >&2; exit 1; }
d=$(mktemp -d); mkdir -p "$d/var/lib/dpkg/status.d"; echo "Package: libc6 ($2)" > "$d/var/lib/dpkg/status.d/libc6"
tar --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner -C "$d" -cf "$3" var/lib/dpkg/status.d/libc6
rm -rf "$d"
EOF
# A crane wrapper: TAMPER=layer appends onto a stand-in missing the engine image's last layer, TAMPER=env sets an
# environment variable after the labels, TAMPER=index makes `index append` push and print an index of the first image
# only, TAMPER=retag pushes that one-image index to the tag right after the real one (what another writer could do).
cat > "$dir/bin/crane" <<'EOF'
#!/usr/bin/env bash
if [ "${TAMPER:-}" = layer ] && [ "$1" = append ]; then
  a=()
  while [ $# -gt 0 ]; do
    if [ "$1" = -b ]; then a+=(-b "$(cat "$TEST_DIR/short")"); shift 2; else a+=("$1"); shift; fi
  done
  exec "$REAL_CRANE" "${a[@]}"
fi
if [ "${TAMPER:-}" = env ] && [ "$1" = mutate ]; then
  "$REAL_CRANE" "$@" && exec "$REAL_CRANE" mutate "$2" -t "$2" -e TAMPERED=1
fi
if [ "${1:-}:${2:-}" = index:append ] && { [ "${TAMPER:-}" = index ] || [ "${TAMPER:-}" = retag ]; }; then
  orig=("$@") first= tag=
  while [ $# -gt 0 ]; do
    case "$1" in -m) [ -n "$first" ] || first=$2; shift ;; -t) tag=$2; shift ;; esac
    shift
  done
  if [ "$TAMPER" = index ]; then exec "$REAL_CRANE" index append -m "$first" -t "$tag"; fi
  real=$("$REAL_CRANE" "${orig[@]}") || exit 1
  "$REAL_CRANE" index append -m "$first" -t "$tag" > /dev/null
  echo "$real"; exit 0
fi
exec "$REAL_CRANE" "$@"
EOF
chmod +x "$dir/s/"*.sh "$dir/bin/crane"

# The registry, on a free port.
for _ in 1 2 3 4 5; do
  port=$((20000 + RANDOM % 20000))
  "$crane" registry serve --address "127.0.0.1:$port" --disk "$dir/reg" > "$dir/reg.log" 2>&1 &
  pid=$!
  for _ in $(seq 50); do "$crane" catalog "127.0.0.1:$port" > /dev/null 2>&1 && break 2; sleep 0.1; done
  kill "$pid" 2>/dev/null || true; pid=
done
[ -n "$pid" ] || { echo "compute-image-test: no local registry" >&2; exit 1; }
reg="127.0.0.1:$port"

# The stand-in engine image: two layers per architecture, a label, an entrypoint; an index of both.
layer() { mkdir -p "$dir/l/$1"; echo "$1" > "$dir/l/$1/$1"; tar --mtime=@0 -C "$dir/l/$1" -cf "$dir/$1.tar" "$1"; }
layer one; layer two
ms=()
for arch in amd64 arm64; do
  "$crane" append --oci-empty-base -f "$dir/one.tar" -f "$dir/two.tar" -t "$reg/engine:$arch" 2>/dev/null > /dev/null
  "$crane" mutate "$reg/engine:$arch" -t "$reg/engine:$arch" --set-platform "linux/$arch" --entrypoint /krishiv \
    -l org.opencontainers.image.source=https://example.invalid/engine 2>/dev/null > /dev/null
  ms+=(-m "$reg/engine@$("$crane" digest "$reg/engine:$arch")")
done
"$crane" index append "${ms[@]}" -t "$reg/engine:1" 2>/dev/null > /dev/null
engine="$reg/engine@$("$crane" digest "$reg/engine:1")"
# For TAMPER=layer: the engine amd64 image without its last layer.
"$crane" append --oci-empty-base -f "$dir/one.tar" -t "$reg/short:1" 2>/dev/null > /dev/null
"$crane" mutate "$reg/short:1" -t "$reg/short:1" --set-platform linux/amd64 2>/dev/null > /dev/null
echo "$reg/short@$("$crane" digest "$reg/short:1")" > "$dir/short"

run() { # LABEL WANT_EXIT ENGINE_IMAGE [ENV=VALUE...]
  local label=$1 want=$2 image=$3; shift 3
  local got=0
  env "$@" CRANE="$dir/bin/crane" REAL_CRANE="$crane" TEST_DIR="$dir" SOURCE_DATE_EPOCH=1700000000 \
    "$dir/s/compute-image.sh" "$reg/compute" 9.9.9 0123456789abcdef "$image" > "$dir/out" 2> "$dir/err" || got=$?
  if { [ "$want" = 0 ] && [ "$got" = 0 ]; } || { [ "$want" != 0 ] && [ "$got" != 0 ]; }; then
    echo "ok   $label"
  else
    echo "FAIL $label: exit $got, wanted $want"; sed 's/^/     /' "$dir/err" | grep -v ' pushed blob\| existing blob' | tail -5
    fails=$((fails + 1))
  fi
}
expect() { # LABEL CONDITION (a jq filter that must be true) JSON
  if jq -e "$2" <<<"$3" > /dev/null; then echo "ok   $1"; else echo "FAIL $1"; fails=$((fails + 1)); fi
}

run "good engine image" 0 "$engine"
out=$(cat "$dir/out")
expect "prints the index by digest" '. | test("^'"$reg"'/compute@sha256:[0-9a-f]{64}$")' "\"$out\""
expect "index of linux/amd64 and linux/arm64" '[.manifests[].platform | .os + "/" + .architecture] | sort == ["linux/amd64","linux/arm64"]' \
  "$("$crane" manifest "$out")"
cfg=$("$crane" config --platform linux/arm64 "$out")
expect "engine layers kept, one added" '.rootfs.diff_ids | length == 3' "$cfg"
expect "engine config kept" '.config.Entrypoint == ["/krishiv"] and .config.Labels["org.opencontainers.image.source"] == "https://example.invalid/engine"' "$cfg"
expect "names the engine image" '.config.Labels["io.krishiv.engine.image"] == "'"$engine"'" and .config.Labels["io.krishiv.platform.version"] == "9.9.9"' "$cfg"
run "engine image by tag" 1 "$reg/engine:1"
run "base-fixes.sh fails" 1 "$engine" BASE_FIXES_FAIL=1
run "an engine layer lost" 1 "$engine" TAMPER=layer
run "config changed beyond the labels" 1 "$engine" TAMPER=env
run "printed index is not the checked images" 1 "$engine" TAMPER=index
run "tag moved after the push" 0 "$engine" TAMPER=retag
expect "prints the index it pushed, not the tag's" '.manifests | length == 2' "$("$crane" manifest "$(cat "$dir/out")")"

[ "$fails" = 0 ] || { echo "compute-image-test: $fails case(s) failed"; exit 1; }
echo "compute-image-test: all cases passed"
