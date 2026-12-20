#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
#
# Runs a command with a delegated cgroup v2 subtree for the local backend's cgroup-form tests and
# `KRISHIV_PLATFORM_TEST_CGROUP` naming it. Used by ci.yml's `cgroup-form tests` step; a lane runs it the same
# way: `.github/scripts/with-test-cgroup.sh cargo nextest run -p krishiv-platform-computes --test local`.
#
# The runner's job runs in a system service's cgroup, where the runner user may not move a process (a move needs
# write access to the common ancestor's `cgroup.procs`). So the command runs as a transient service of the
# user's own systemd manager with `Delegate=yes`: the unit's cgroup and everything below it belong to the user.
# Inside, the script moves itself to a leaf (`runner`, cgroup v2's no-internal-process rule), enables the
# controllers for the unit's children and makes `krishiv-test` beside the leaf. The tests make their subtrees
# below that. When `CI` is set and this cannot be done, it fails: a lost setup must not turn the tests off.
set -euo pipefail

controllers='+memory +pids +cpu'

if [[ "${KRISHIV_TEST_CGROUP_INSIDE:-}" != 1 ]]; then
  uid=$(id -u)
  export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$uid}"
  if [[ ! -S "$XDG_RUNTIME_DIR/bus" ]]; then
    # A GitHub-hosted runner's user has no manager running until it lingers (passwordless sudo there).
    if sudo -n true 2>/dev/null; then
      sudo -n loginctl enable-linger "$(id -un)"
      for _ in $(seq 100); do
        [[ -S "$XDG_RUNTIME_DIR/bus" ]] && break
        sleep 0.1
      done
    fi
  fi
  if [[ ! -S "$XDG_RUNTIME_DIR/bus" ]]; then
    echo "with-test-cgroup: no user systemd manager at $XDG_RUNTIME_DIR/bus" >&2
    exit 1
  fi
  # The unit's environment is clean: pass on what a cargo build and the tests read.
  # RUNNER_NAME: the build queue on our runners gives CI jobs their priority by it.
  pass=()
  for v in PATH HOME USER CARGO_HOME RUSTUP_HOME RUSTUP_TOOLCHAIN CARGO_TARGET_DIR CARGO_TERM_COLOR \
    CARGO_BUILD_JOBS RUSTFLAGS SQLX_OFFLINE CI NEXTEST_PROFILE RUNNER_NAME \
    CARGO_LLVM_COV_TARGET_DIR CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG CARGO_INCREMENTAL; do
    if [[ -n "${!v+x}" ]]; then
      pass+=(-E "$v=${!v}")
    fi
  done
  exec systemd-run --user --quiet --wait --pipe --collect -p Delegate=yes \
    --working-directory="$PWD" "${pass[@]}" -E KRISHIV_TEST_CGROUP_INSIDE=1 \
    -- "$(realpath "$0")" "$@"
fi

own=/sys/fs/cgroup$(sed -n 's/^0:://p' /proc/self/cgroup)
mkdir -p "$own/runner"
echo $$ >"$own/runner/cgroup.procs"
echo "$controllers" >"$own/cgroup.subtree_control"
mkdir -p "$own/krishiv-test"
echo "$controllers" >"$own/krishiv-test/cgroup.subtree_control"
export KRISHIV_PLATFORM_TEST_CGROUP="$own/krishiv-test"
exec "$@"
