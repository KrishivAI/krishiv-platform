#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Retires the Cargo target folder the runners shared before each runner had its own (the setup action): cleared with
# target-cap.sh at limit 0 once no job holds it, then removed, so later jobs skip this. It is not held for the job
# (KRISHIV_CI_TARGET_HOLD=0): a job on the new layout does not build there, and a hold would keep the other runner's
# retirement a skip for as long as their jobs overlap; only a job of an older branch, which still builds there, blocks
# the clear. Still in use (a skip): the next job tries again. A symbolic link (target-cap.sh supports one) goes once
# the folder it names is empty or gone. The lock file beside it stays: an older branch's job may still hold it open,
# and a new lock file would let a prune clear under that job.
# Usage: target-retire.sh OLD_TARGET
set -euo pipefail
old="${1:?usage: target-retire.sh OLD_TARGET}"
old="${old%/}"
[ -e "$old" ] || [ -L "$old" ] || exit 0
KRISHIV_CI_TARGET_HOLD=0 "$(dirname "$0")/target-cap.sh" "$old" 0 || true
if [ -L "$old" ]; then
  # Dangling, whatever part of the path is missing: readlink -f fails when more than the last component is gone.
  if [ ! -e "$old" ]; then rm -f -- "$old"; exit 0; fi
  real=$(readlink -f -- "$old") || exit 0
  if [ ! -e "$real" ] || { [ -d "$real" ] && [ -z "$(ls -A -- "$real")" ]; }; then rm -f -- "$old"; fi
else
  rmdir -- "$old" 2>/dev/null || true
fi
