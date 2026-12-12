#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv authors
# `cargo xtask ARGS` from a cached binary on the self-hosted runner. The machine's cargo wrapper gives every
# `cargo xtask` a build slot in its fair queue, even when xtask is already built, so the light jobs (`changes`,
# `pr-policy`, `workflow-lint`) waited for a slot behind the test builds and were cancelled at their 10-minute limit
# (run 48473016571, 2026-12-10). A built xtask is kept under KRISHIV_CI_CACHE/xtask/<key>/, where <key>
# hashes the blob ids of everything that goes into the binary (xtask/, the workspace manifest and lock file, the
# toolchain file, .cargo/); a hit runs it with no cargo build (commands that read `cargo metadata` still call that
# light subcommand, which takes no slot). A miss builds it with `cargo build` (which waits
# for a slot in the queue as any build does: nothing here goes around the queue), copies it in atomically and keeps the
# newest KEEP (3) keys. Outside the self-hosted runner (no KRISHIV_CI_CACHE: a fork's pull request on a GitHub-hosted
# runner) it is plain `cargo xtask`. The cache sits beside the target folder, not in it: target-cap.sh may clear that.
# A miss builds in a small target folder of its own per runner (KRISHIV_CI_CACHE/xtask-target-<runner>), never in the
# job's CARGO_TARGET_DIR: a light job does not wait on a test build's lock there, and the wait for a lock or a slot is
# printed (no `--quiet`), so a slow job says what it waits for.
# Usage: xtask.sh ARGS...  (KRISHIV_CI_XTASK_KEEP: how many keys to keep, default 3)
set -euo pipefail

if [ -z "${KRISHIV_CI_CACHE:-}" ]; then
  exec cargo xtask "$@"
fi
root=$(git rev-parse --show-toplevel)
key=$(git -C "$root" ls-files -s -- xtask Cargo.toml Cargo.lock rust-toolchain.toml .cargo | sha256sum | cut -c1-16)
dir="$KRISHIV_CI_CACHE/xtask"
bin="$dir/$key/xtask"
if [ ! -x "$bin" ]; then
  runner=$(printf '%s' "${RUNNER_NAME:-runner}" | tr -c 'A-Za-z0-9._-' '_')
  # Not pruned: xtask depends only on serde, serde_json and toml, so this folder stays at a few hundred MiB.
  xtarget="$KRISHIV_CI_CACHE/xtask-target-$runner"
  echo "xtask: building in $xtarget" >&2
  (cd "$root" && CARGO_TARGET_DIR="$xtarget" cargo build --locked --package xtask)
  built="$xtarget/debug/xtask"
  mkdir -p "$dir/$key"
  tmp=$(mktemp "$dir/$key/.xtask.XXXXXX")
  cp "$built" "$tmp"
  chmod 755 "$tmp"
  # A guard: the xtask folder is this runner's own, so no other checkout rebuilds debug/xtask between the build and the
  # copy; should one (a shared folder by mistake), the binary compares its baked-in source hash with this checkout's
  # xtask/ (main.rs `own_build`); with KRISHIV_XTASK_REBUILT set it refuses on a mismatch instead of rebuilding, which
  # this probe reads, so a foreign binary is never cached under this key (the run then goes through cargo, as before).
  probe=$(KRISHIV_XTASK_REBUILT=1 "$tmp" probe 2>&1 || true)
  case "$probe" in
    *'was built from other sources'*)
      rm -f "$tmp"
      echo "xtask: $xtarget held another checkout's xtask; not cached" >&2
      exec cargo xtask "$@"
      ;;
  esac
  mv -f "$tmp" "$bin"
  # Keep the newest KEEP keys (another job may be running an older one: its open file survives the delete).
  find "$dir" -mindepth 1 -maxdepth 1 -type d -printf '%T@ %f\n' | sort -rn |
    tail -n +"$((${KRISHIV_CI_XTASK_KEEP:-3} + 1))" | cut -d' ' -f2- | while read -r old; do
    rm -rf -- "${dir:?}/$old"
  done
  echo "xtask: built and cached as $key" >&2
fi
exec "$bin" "$@"
