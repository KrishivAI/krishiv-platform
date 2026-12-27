#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for .githooks/pre-commit in a scratch repository with a stub `cargo` on PATH that logs each call: clippy runs for
# the crates a commit changes and never for the workspace unless asked, cargo deny only for a manifest, the lock file or
# deny.toml, a merge checks only the files that are neither side's, and a failing clippy fails the hook. CI runs it in the
# policy job.
set -euo pipefail
hook="$(git rev-parse --show-toplevel)/.githooks/pre-commit"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
fails=0
mkdir -p "$dir/bin" "$dir/repo"
cat >"$dir/bin/cargo" <<'EOF'
#!/usr/bin/env bash
echo "$*" >>"$STUB_LOG"
[ "$1" != "${STUB_FAIL:-}" ]
EOF
chmod +x "$dir/bin/cargo"
export PATH="$dir/bin:$PATH" STUB_LOG="$dir/log"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
unset SKIP_CLIPPY KRISHIV_HOOKS_FULL
cd "$dir/repo"
git init -q -b main
git config user.name t
git config user.email t@example.invalid

# check NAME WANT: run the hook on what is staged; WANT is its cargo calls after fmt, joined with `; `.
check() {
  : >"$STUB_LOG"
  local got
  bash "$hook" || { echo "FAIL: $1: the hook failed" >&2; fails=$((fails + 1)); return; }
  got=$({ grep -v '^fmt ' "$STUB_LOG" || true; } | sed -E 's/ --all-targets.*//' | paste -sd';' | sed 's/;/; /g')
  if [ "$got" = "$2" ]; then echo "ok: $1"; else echo "FAIL: $1: got '$got', want '$2'" >&2; fails=$((fails + 1)); fi
}
put() { mkdir -p "$(dirname "$1")" && echo "$2" >"$1" && git add "$1"; }
commit() { git commit -q -m "$1"; }

for c in crates/a crates/b crates/c xtask; do
  put "$c/Cargo.toml" "x"
  put "$c/src/lib.rs" "x"
done
put Cargo.lock x
check "a first commit: every crate, and deny" "clippy -p a -p b -p c -p xtask; deny check -q"
commit base
put docs/x.md x
check "a page alone: fmt only" ""
put crates/a/src/lib.rs y
put xtask/src/lib.rs y
check "two crates changed: those two" "clippy -p a -p xtask"
KRISHIV_HOOKS_FULL=1 check "asked for the workspace" "clippy --workspace"
SKIP_CLIPPY=1 check "clippy skipped" ""
if STUB_FAIL=clippy bash "$hook" 2>/dev/null; then
  echo "FAIL: a clippy failure passed the hook" >&2; fails=$((fails + 1))
else
  echo "ok: a clippy failure fails the hook"
fi
commit two
put Cargo.lock y
check "the lock file alone: deny, no clippy" "deny check -q"
commit lock
git rm -rq crates/c
check "a deleted crate: nothing to check" "deny check -q"
commit gone

git checkout -q -b topic
put crates/a/src/lib.rs topic
commit topic
git checkout -q main
put crates/a/src/lib.rs main
put crates/b/src/lib.rs main
commit main
git checkout -q topic
git merge -q --no-commit main >/dev/null 2>&1 || true
put crates/a/src/lib.rs both
check "a merge: the resolved file's crate, not what main brings" "clippy -p a"

[ "$fails" = 0 ] || exit 1
echo "all pre-commit cases pass"
