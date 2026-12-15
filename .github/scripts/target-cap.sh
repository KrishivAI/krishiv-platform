#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Caps a runner's Cargo target folder (the setup action's CARGO_TARGET_DIR, one per runner; the folder the runners
# shared before reached 73 GB on the server's /data): nothing else prunes it. Run by the setup action before a job
# builds, it does two things under one lock file beside the folder (`<target>.lock`, outside it, so a clear keeps it):
#   1. prune: try the lock exclusive, without waiting: a job that holds the folder (or another job's prune) makes this
#      a skip at once. Over LIMIT_MIB of disk use (du), the folder's contents are moved aside under the lock into
#      `<real target>.trash.*`, beside the folder the target resolves to (so a rename on the folder's own disk even
#      when the target is a symbolic link; the exclusive lock is held for the du and the renames only). Once the lock
#      is shared they are deleted in the background, outside the runner's orphan cleanup (RUNNER_TRACKING_ID unset):
#      a job ends long before a 30-73 GB delete does, and a cut-off delete would leave the disk full. A clear
#      and not a sweep by age: deleting some artifacts by age is only safe with cargo-sweep's fingerprint handling, and
#      a clear costs one cold build. flock has no writer preference, but a runner runs one job at a time, so the last
#      job's hold has ended before the next job's prune; the summary line shows the size on every job.
#   2. hold: take the lock shared (wait up to KRISHIV_CI_TARGET_CAP_WAIT seconds, default 600, for another job's prune
#      to end) and leave it held by a background `sleep` that inherits the descriptor, so no other job's prune clears
#      the folder while this job builds. The runner ends a job's leftover processes when the job ends ("Cleaning up
#      orphan processes"), which releases it; KRISHIV_CI_TARGET_HOLD (seconds, default 21600) bounds it where that
#      cleanup is off. KRISHIV_CI_TARGET_HOLD_PID_FILE, if set, gets the holder's pid appended (the test).
# Every run prints one line, also appended to the job summary: the folder, its size before and after, the limit and
# what was done (cleared, kept, or skipped: in use; a skip's size is measured once the shared lock is held). The size
# reads `du` while other jobs build in the folder: a file deleted under it is not an error.
# Usage: target-cap.sh TARGET LIMIT_MIB
set -euo pipefail

target="${1:?usage: target-cap.sh TARGET LIMIT_MIB}"
limit="${2:?usage: target-cap.sh TARGET LIMIT_MIB}"
wait_s="${KRISHIV_CI_TARGET_CAP_WAIT:-600}"
hold_s="${KRISHIV_CI_TARGET_HOLD:-21600}"
for n in "$limit" "$wait_s" "$hold_s"; do
  case "$n" in '' | *[!0-9]*) echo "target-cap.sh: not a whole number: $n" >&2; exit 64 ;; esac
done
target="${target%/}"
[ -n "$target" ] && [ "$target" != / ] || { echo "target-cap.sh: refused target '$1'" >&2; exit 64; }

mkdir -p "$(dirname "$target")"
lock="$target.lock"
real=$(readlink -f -- "$target")
# Disk use in whole MiB, rounded down: `du -sm` rounds up, so on ext4 an empty folder (one 4 KiB block) was 1 MiB and
# the cases in target-cap-test.sh failed on a GitHub-hosted runner (tmpfs gives a folder no blocks). `du` exits 1 when
# a file is deleted under it by a build, and still prints the total: keep that. "$target/" follows a symbolic link.
size() {
  local k=
  if [ -d "$target" ]; then k=$({ du -sk "$target/" 2>/dev/null || true; } | cut -f1); fi
  echo "$(( ${k:-0} / 1024 ))"
}
report() {
  local line="target cap: $target ${1} MiB -> ${2} MiB (limit $limit MiB): $3"
  echo "$line"
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then echo "- $line" >>"$GITHUB_STEP_SUMMARY"; fi
}

exec 9>>"$lock"
if flock -x -n 9; then
  before=$(size)
  if [ "$before" -gt "$limit" ]; then
    trash=$(mktemp -d "$real.trash.XXXXXX")
    find "$target/" -mindepth 1 -maxdepth 1 -exec mv -t "$trash" -- {} +
    report "$before" "$(size)" cleared
  else
    report "$before" "$before" kept
  fi
  skipped=
else
  skipped=1
fi

# Shared from here until the job ends. flock may drop the exclusive lock before it grants the shared one; another
# job's prune in that gap clears a folder this job has not built in yet, which is harmless.
flock -s -w "$wait_s" 9 || { echo "target-cap.sh: no shared lock on $lock in ${wait_s}s" >&2; exit 1; }
if [ -n "$skipped" ]; then
  now=$(size)
  report "$now" "$now" "skipped: in use"
fi
# The moved-aside contents (this run's and any a killed run left), deleted outside the lock and this job's time. Not
# tied to the job: the runner ends at job end every process that carries the job's RUNNER_TRACKING_ID, so the delete
# drops it (the hold's `sleep` below keeps it, so the hold still ends with the job). A delete another job already runs
# on the same trash only races to the same end.
for old in "$real".trash.*; do
  if [ -d "$old" ]; then nohup env -u RUNNER_TRACKING_ID rm -rf -- "$old" </dev/null >/dev/null 2>&1 9>&- & fi
done
nohup sleep "$hold_s" </dev/null >/dev/null 2>&1 &
if [ -n "${KRISHIV_CI_TARGET_HOLD_PID_FILE:-}" ]; then echo "$!" >>"$KRISHIV_CI_TARGET_HOLD_PID_FILE"; fi
