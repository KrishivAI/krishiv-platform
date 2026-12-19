#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for router-image.sh against a local registry (crane registry serve): a stand-in binary per architecture, a
# stand-in base in place of the pinned distroless one, and a stand-in base-fixes.sh. What must pass: an index of both
# architectures with the config the script promises, the binary in place and the state folder owned by 65533. What must
# fail: a missing binary, a failing base-fixes.sh, and a printed index other than the checked images.
# CI runs it in the policy job. CRANE names crane (default: ci-tool.sh's).
set -euo pipefail
root=$(git rev-parse --show-toplevel)
cd "$root"
crane="${CRANE:-$("$root/.github/scripts/ci-tool.sh" crane)}"
dir=$(mktemp -d)
pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null; rm -rf "$dir"' EXIT
fails=0

mkdir -p "$dir/s" "$dir/bin" "$dir/reg" "$dir/in/amd64" "$dir/in/arm64" "$dir/half/amd64" "$dir/l"
cp "$root/deploy/images/router-image.sh" "$dir/s/"
cat > "$dir/s/base-fixes.sh" <<'EOS'
#!/usr/bin/env bash
set -euo pipefail
[ -z "${BASE_FIXES_FAIL:-}" ] || { echo "base-fixes.sh: stand-in failure" >&2; exit 1; }
tar --mtime="@$SOURCE_DATE_EPOCH" -cf "$3" -T /dev/null
EOS
# A crane wrapper: the script's pinned base becomes the stand-in of the platform it appends for; TAMPER=index makes
# `index append` push and print an index of the first image only.
cat > "$dir/bin/crane" <<'EOS'
#!/usr/bin/env bash
if [ "$1" = append ]; then
  a=() arch=
  while [ $# -gt 0 ]; do
    case "$1" in
      --platform) arch=${2#linux/}; a+=("$1" "$2"); shift 2 ;;
      -b) a+=(-b "$(cat "$TEST_DIR/base-$arch")"); shift 2 ;;
      *) a+=("$1"); shift ;;
    esac
  done
  exec "$REAL_CRANE" "${a[@]}"
fi
if [ "${TAMPER:-}" = index ] && [ "$1:$2" = index:append ]; then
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
for arch in amd64 arm64; do echo "router $arch" > "$dir/in/$arch/krishiv-router"; done
cp "$dir/in/amd64/krishiv-router" "$dir/half/amd64/"

# The registry, on a free port.
for _ in 1 2 3 4 5; do
  port=$((20000 + RANDOM % 20000))
  "$crane" registry serve --address "127.0.0.1:$port" --disk "$dir/reg" > "$dir/reg.log" 2>&1 &
  pid=$!
  for _ in $(seq 50); do "$crane" catalog "127.0.0.1:$port" > /dev/null 2>&1 && break 2; sleep 0.1; done
  kill "$pid" 2>/dev/null || true; pid=
done
[ -n "$pid" ] || { echo "router-image-test: no local registry" >&2; exit 1; }
reg="127.0.0.1:$port"

echo base > "$dir/l/base"; tar --mtime=@0 -C "$dir/l" -cf "$dir/base.tar" base
for arch in amd64 arm64; do
  "$crane" append --oci-empty-base -f "$dir/base.tar" -t "$reg/base:$arch" 2>/dev/null > /dev/null
  "$crane" mutate "$reg/base:$arch" -t "$reg/base:$arch" --set-platform "linux/$arch" 2>/dev/null > /dev/null
  echo "$reg/base@$("$crane" digest "$reg/base:$arch")" > "$dir/base-$arch"
done

run() { # LABEL WANT_EXIT BIN_DIR [ENV=VALUE...]
  local label=$1 want=$2 bins=$3; shift 3
  local got=0
  env "$@" CRANE="$dir/bin/crane" REAL_CRANE="$crane" TEST_DIR="$dir" SOURCE_DATE_EPOCH=1700000000 \
    "$dir/s/router-image.sh" "$reg/router" 9.9.9 0123456789abcdef "$bins" > "$dir/out" 2> "$dir/err" || got=$?
  if { [ "$want" = 0 ] && [ "$got" = 0 ]; } || { [ "$want" != 0 ] && [ "$got" != 0 ]; }; then
    echo "ok   $label"
  else
    echo "FAIL $label: exit $got, wanted $want"; sed 's/^/     /' "$dir/err" | grep -v ' pushed blob\| existing blob' | tail -5
    fails=$((fails + 1))
  fi
}
check() { # LABEL COMMAND...
  local label=$1; shift
  if "$@" > /dev/null; then echo "ok   $label"; else echo "FAIL $label"; fails=$((fails + 1)); fi
}

run "two stand-in binaries" 0 "$dir/in"
out=$(cat "$dir/out")
check "prints the index by digest" grep -Eqx "$reg/router@sha256:[0-9a-f]{64}" "$dir/out"
check "index of linux/amd64 and linux/arm64" jq -e \
  '[.manifests[].platform | .os + "/" + .architecture] | sort == ["linux/amd64","linux/arm64"]' \
  <<<"$("$crane" manifest "$out")"
check "user, entrypoint and command" jq -e '.config | .User == "65533:65532"
  and .Entrypoint == ["/usr/local/bin/krishiv-router"] and .Cmd == ["--config","/etc/krishiv/router.toml"]' \
  <<<"$("$crane" config --platform linux/arm64 "$out")"
"$crane" export --platform linux/arm64 "$out" "$dir/fs.tar" 2>/dev/null
check "the arm64 image holds the arm64 binary" test "$(tar -xOf "$dir/fs.tar" usr/local/bin/krishiv-router)" = "router arm64"
check "the state folder is the router's" grep -Eq ' 65533/65532 .* var/lib/krishiv-router/?$' \
  <<<"$(tar --numeric-owner -tvf "$dir/fs.tar")"
run "no arm64 binary" 1 "$dir/half"
run "base-fixes.sh fails" 1 "$dir/in" BASE_FIXES_FAIL=1
run "printed index is not the checked images" 1 "$dir/in" TAMPER=index

[ "$fails" = 0 ] || { echo "router-image-test: $fails case(s) failed"; exit 1; }
echo "router-image-test: all cases passed"
