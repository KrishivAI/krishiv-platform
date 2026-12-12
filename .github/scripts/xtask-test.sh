#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# Cases for xtask.sh in a scratch repository with a stub `cargo` on PATH (it logs each call; `cargo build` writes a
# stub xtask binary that echoes its arguments): no cache folder is plain `cargo xtask`; a miss builds once and caches,
# a hit calls no cargo; only the binary's output reaches stdout; a change under xtask/ is a new key and old keys beyond
# KEEP are deleted; a binary another checkout built is not cached; a miss builds in the runner's own xtask target
# folder, not the job's CARGO_TARGET_DIR, and without `--quiet`. CI runs it in the policy job.
set -euo pipefail
script="$(git rev-parse --show-toplevel)/.github/scripts/xtask.sh"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
fails=0
fail() { echo "FAIL: $1" >&2; fails=$((fails + 1)); }
pass() { echo "ok: $1"; }

mkdir -p "$dir/bin" "$dir/repo/xtask/src" "$dir/target/debug"
cat >"$dir/bin/cargo" <<'EOF'
#!/usr/bin/env bash
echo "$* target=$CARGO_TARGET_DIR" >>"$STUB_LOG"
if [ "$1" = build ]; then
  mkdir -p "$CARGO_TARGET_DIR/debug"
  printf '#!/usr/bin/env bash\nif [ -n "${FOREIGN:-}" ] && [ -n "${KRISHIV_XTASK_REBUILT:-}" ]; then\n  echo "error: this xtask binary was built from other sources than x" >&2; exit 1\nfi\necho "xtask $*"\n' \
    >"$CARGO_TARGET_DIR/debug/xtask"
  chmod +x "$CARGO_TARGET_DIR/debug/xtask"
  echo "compiling" >&2
elif [ "$1" = xtask ]; then
  shift
  echo "cargo-xtask $*"
fi
EOF
chmod +x "$dir/bin/cargo"
cd "$dir/repo"
git init -q .
echo 'fn main() {}' >xtask/src/main.rs
echo '[workspace]' >Cargo.toml
git add -A
# The runner's own name (CI sets it) would change the folder the cases expect.
unset RUNNER_NAME
export STUB_LOG="$dir/log" CARGO_TARGET_DIR="$dir/target" PATH="$dir/bin:$PATH"
calls() { grep -c "^$1" "$STUB_LOG" 2>/dev/null || true; }

out=$(env -u KRISHIV_CI_CACHE "$script" changes --base x)
if [ "$out" = "cargo-xtask changes --base x" ]; then pass "no cache folder: plain cargo xtask"; else fail "no cache: $out"; fi

export KRISHIV_CI_CACHE="$dir/cache"
: >"$STUB_LOG"
out=$("$script" changes --base x 2>/dev/null)
if [ "$out" = "xtask changes --base x" ] && [ "$(calls build)" = 1 ]; then pass "a miss builds once and runs the binary"; else fail "miss: $out / $(cat "$STUB_LOG")"; fi
if [ "$(find "$dir/cache/xtask" -name xtask -type f | wc -l)" = 1 ]; then pass "the miss cached one binary"; else fail "not cached"; fi
if grep -q "^build .* target=$dir/cache/xtask-target-runner\$" "$STUB_LOG" && [ ! -e "$dir/target/debug/xtask" ]; then
  pass "a miss builds in the xtask target folder, not the job's"
else
  fail "build target: $(cat "$STUB_LOG")"
fi
if grep -q -- "--quiet" "$STUB_LOG"; then fail "the build is quiet: $(cat "$STUB_LOG")"; else pass "the build is not quiet"; fi
: >"$STUB_LOG"
rm -rf "$dir/cache/xtask"
RUNNER_NAME='server platform/2' "$script" changes >/dev/null 2>&1
if grep -q "target=$dir/cache/xtask-target-server_platform_2\$" "$STUB_LOG"; then pass "one xtask target folder per runner, name made safe"; else fail "runner folder: $(cat "$STUB_LOG")"; fi

: >"$STUB_LOG"
out=$("$script" pr-size --base y)
if [ "$out" = "xtask pr-size --base y" ] && [ ! -s "$STUB_LOG" ]; then pass "a hit calls no cargo, stdout is the binary's alone"; else fail "hit: $out / $(cat "$STUB_LOG")"; fi

echo '// changed' >>xtask/src/main.rs
git add -A
: >"$STUB_LOG"
KRISHIV_CI_XTASK_KEEP=1 "$script" changes >/dev/null 2>&1
if [ "$(calls build)" = 1 ]; then pass "a change under xtask/ is a new key"; else fail "no rebuild: $(cat "$STUB_LOG")"; fi
if [ "$(find "$dir/cache/xtask" -mindepth 1 -maxdepth 1 -type d | wc -l)" = 1 ]; then pass "keys beyond KEEP are deleted"; else fail "kept: $(ls "$dir/cache/xtask")"; fi

echo '// foreign' >>xtask/src/main.rs
git add -A
: >"$STUB_LOG"
out=$(FOREIGN=1 "$script" changes --base z 2>/dev/null)
if [ "$out" = "cargo-xtask changes --base z" ] && [ "$(calls xtask)" = 1 ]; then pass "another checkout's binary: not cached, cargo xtask runs"; else fail "foreign: $out / $(cat "$STUB_LOG")"; fi
if [ "$(find "$dir/cache/xtask" -name xtask -type f | wc -l)" = 1 ]; then pass "the foreign binary left no cache entry"; else fail "foreign cached: $(find "$dir/cache/xtask" -type f)"; fi

[ "$fails" = 0 ] || { echo "$fails case(s) failed" >&2; exit 1; }
echo "all xtask.sh cases pass"
