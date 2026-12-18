#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
# Cases for target-cap.sh on a fake target folder: a folder over the limit is cleared (the lock file beside it stays,
# the moved-aside contents are deleted), one under it is kept, one another job holds is skipped at once with the default
# wait, a job that meets another job's prune waits for it and then holds, files deleted under `du` by a build fail
# nothing, the summary line is written, the hold blocks a later prune until it ends, a hold of 0 blocks nothing,
# target-retire.sh removes a free folder or link (or a link whose folder is gone) and skips a held one, and bad
# arguments are refused. CI runs it in the policy job.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
script="$root/.github/scripts/target-cap.sh"
# The sizes below are exact MiB from `du -sm`, which counts a folder's own blocks: on a disk file system an emptied
# target still reads 1 MiB. vps2's /tmp is tmpfs (folders count 0); a runner whose /tmp is on disk (a Celesto CI
# microVM) uses /dev/shm, also tmpfs, so the cases read the same everywhere.
tmp_base=${TMPDIR:-/tmp}
if [ "$(stat -f -c %T "$tmp_base" 2>/dev/null)" != tmpfs ] && [ -d /dev/shm ] && [ -w /dev/shm ]; then
  tmp_base=/dev/shm
fi
dir=$(mktemp -d -p "$tmp_base")
holders=()
cleanup() {
  local p
  for p in "${holders[@]}"; do kill "$p" 2>/dev/null || true; done
  end_holders
  rm -rf "$dir"
}
trap cleanup EXIT
fails=0
fail() { echo "FAIL: $1" >&2; fails=$((fails + 1)); }
pass() { echo "ok: $1"; }

# fill DIR MIB: real blocks (not sparse), so du counts them.
fill() { mkdir -p "$1/debug/deps" && dd if=/dev/zero of="$1/debug/deps/lib$RANDOM.rlib" bs=1M count="$2" status=none; }
# run TARGET LIMIT: runs the script with a short hold and wait, and records the holder it leaves.
run() {
  local out
  out=$(KRISHIV_CI_TARGET_HOLD=30 KRISHIV_CI_TARGET_CAP_WAIT=1 GITHUB_STEP_SUMMARY="$dir/summary" \
    KRISHIV_CI_TARGET_HOLD_PID_FILE="$dir/holders" "$script" "$@")
  echo "$out"
}
# end_holders: ends the holders the script left (only the pids it recorded), so the next case starts unheld.
end_holders() {
  local p
  if [ -f "$dir/holders" ]; then
    while read -r p; do kill "$p" 2>/dev/null || true; done <"$dir/holders"
    rm -f "$dir/holders"
  fi
}

# 1. over the limit: cleared, lock file kept, summary written.
t="$dir/a/target"
fill "$t" 3
out=$(run "$t" 2)
end_holders
if [[ "$out" == *": cleared" ]] && [ -d "$t" ] && [ -z "$(ls -A "$t")" ] && [ -f "$t.lock" ] &&
  grep -q "^- target cap: $t 3 MiB -> 0 MiB (limit 2 MiB): cleared$" "$dir/summary"; then
  pass "over the limit is cleared"
else fail "over the limit: $out"; fi
rt=$(readlink -f "$t")
for _ in $(seq 50); do compgen -G "$rt.trash.*" >/dev/null || break; sleep 0.1; done
if compgen -G "$rt.trash.*" >/dev/null; then fail "the moved-aside contents were not deleted"; else
  pass "the moved-aside contents are deleted"
fi

# 2. under the limit: kept.
t="$dir/b/target"
fill "$t" 2
out=$(run "$t" 10)
end_holders
if [[ "$out" == *"2 MiB -> 2 MiB (limit 10 MiB): kept" ]] && [ -n "$(ls -A "$t")" ]; then
  pass "under the limit is kept"
else fail "under the limit: $out"; fi

# 3. a missing folder: 0, kept, parent made for the lock.
t="$dir/c/new/target"
out=$(run "$t" 1)
end_holders
if [[ "$out" == *"0 MiB -> 0 MiB (limit 1 MiB): kept" ]] && [ -f "$t.lock" ]; then
  pass "a missing folder is kept"
else fail "a missing folder: $out"; fi

# 4. another job holds it shared: the prune is skipped at once with the default wait, nothing deleted.
t="$dir/d/target"
fill "$t" 3
(exec 8>>"$t.lock" && flock -s 8 && exec sleep 20) &
holders+=($!)
sleep 0.5
start=$(date +%s)
out=$(KRISHIV_CI_TARGET_HOLD=30 KRISHIV_CI_TARGET_HOLD_PID_FILE="$dir/holders" "$script" "$t" 1)
took=$(($(date +%s) - start))
if [[ "$out" == *": skipped: in use" ]] && [ -n "$(ls -A "$t")" ] && [ "$took" -lt 3 ]; then
  pass "a held folder is skipped at once"
else fail "a held folder: $out (${took}s)"; fi
end_holders
kill "${holders[@]}" 2>/dev/null || true
holders=()

# 5. the hold: after a run, a second prune over the limit is skipped while the first job's holder lives, and clears
#    once it has ended.
t="$dir/e/target"
fill "$t" 3
run "$t" 100 >/dev/null
fill "$t" 1
out=$(run "$t" 1)
end_holders
sleep 0.5
out2=$(run "$t" 1)
end_holders
if [[ "$out" == *": skipped: in use" ]] && [[ "$out2" == *": cleared" ]]; then
  pass "the hold blocks another prune until it ends"
else fail "the hold: $out / $out2"; fi

# 6. another job's prune in progress (its exclusive lock, 2 s): this job skips its own prune, waits for the shared
#    lock, then holds; the size is read after that prune.
t="$dir/g/target"
fill "$t" 1
(exec 8>>"$t.lock" && flock -x 8 && sleep 2 && rm -rf "${t:?}"/*) &
pruner=$!
sleep 0.5
out=$(KRISHIV_CI_TARGET_HOLD=30 KRISHIV_CI_TARGET_HOLD_PID_FILE="$dir/holders" "$script" "$t" 100) && rc=0 || rc=$?
wait "$pruner" || true
end_holders
if [ "$rc" = 0 ] && [[ "$out" == *"0 MiB -> 0 MiB (limit 100 MiB): skipped: in use" ]]; then
  pass "a prune in progress is waited for, then held"
else fail "a prune in progress: rc $rc, $out"; fi

# 7. a build deleted a file while `du` read the folder: GNU du then prints its total and exits 1 ("cannot access").
#    A stub du does exactly that every time (the real race is too rare to test by timing); never an error, and the
#    total is still read: over the limit, cleared.
t="$dir/h/target"
fill "$t" 3
mkdir -p "$dir/stub"
# shellcheck disable=SC2016 # the stub's own $2, expanded when it runs
printf '#!/usr/bin/env bash\necho "du: cannot access x: No such file or directory" >&2\nprintf "3072\\t%%s\\n" "$2"\nexit 1\n' >"$dir/stub/du"
chmod +x "$dir/stub/du"
out=$(PATH="$dir/stub:$PATH" run "$t" 2 2>&1) && rc=0 || rc=$?
end_holders
if [ "$rc" = 0 ] && [[ "$out" == *"3 MiB -> 3 MiB (limit 2 MiB): cleared" ]]; then
  pass "du exiting 1 on a vanished file fails nothing"
else fail "du exit 1: rc $rc, $out"; fi

# 8. the delete of the moved-aside contents is not tied to the job: it runs without RUNNER_TRACKING_ID (the runner's
#    orphan cleanup ends the processes that carry it), while the hold keeps it. A stub rm records what it was given.
t="$dir/i/target"
fill "$t" 3
mkdir -p "$dir/stub-rm"
# shellcheck disable=SC2016 # expanded by the stub when it runs
printf '#!/usr/bin/env bash\necho "id=${RUNNER_TRACKING_ID:-unset}" >>"%s"\nexec /bin/rm "$@"\n' "$dir/rm.log" >"$dir/stub-rm/rm"
chmod +x "$dir/stub-rm/rm"
out=$(PATH="$dir/stub-rm:$PATH" RUNNER_TRACKING_ID=job-1 run "$t" 2)
end_holders
for _ in $(seq 50); do [ -s "$dir/rm.log" ] && break; sleep 0.1; done
if [[ "$out" == *": cleared" ]] && [ "$(cat "$dir/rm.log" 2>/dev/null)" = "id=unset" ]; then
  pass "the delete runs outside the job's orphan cleanup"
else fail "the delete's environment: $(cat "$dir/rm.log" 2>/dev/null) / $out"; fi

# 9. a target that is a symbolic link: measured and cleared through the link, the trash beside the real folder
#    (a rename on its own disk), the link kept.
real="$dir/j/real"
fill "$real" 3
ln -s "$real" "$dir/j/link"
out=$(run "$dir/j/link" 2)
end_holders
rr=$(readlink -f "$real")
for _ in $(seq 50); do compgen -G "$rr.trash.*" >/dev/null || break; sleep 0.1; done
if [[ "$out" == *"3 MiB -> 0 MiB (limit 2 MiB): cleared" ]] && [ -L "$dir/j/link" ] && [ -z "$(ls -A "$real")" ] &&
  ! compgen -G "$dir/j/link.trash.*" >/dev/null; then
  pass "a symlinked target is cleared, trash beside the real folder"
else fail "symlinked target: $out / $(ls -a "$dir/j")"; fi

# 11. hold 0 (the retirement's call): the lock goes with the script, so the next caller clears at once.
t="$dir/k/target"
fill "$t" 2
KRISHIV_CI_TARGET_HOLD=0 "$script" "$t" 100 >/dev/null
sleep 0.2
fill "$t" 1
out=$(run "$t" 0)
end_holders
if [[ "$out" == *": cleared" ]] && [ -z "$(ls -A "$t")" ]; then pass "hold 0 leaves no hold"; else
  fail "hold 0 left a hold: $out"
fi

# 12. target-retire.sh: a held folder stays (the next job tries again), a free one goes, so does a symbolic link to
# one, and a link whose folder is gone; a missing one is no work.
retire="$root/.github/scripts/target-retire.sh"
t="$dir/m/target"
fill "$t" 1
run "$t" 100 >/dev/null
KRISHIV_CI_TARGET_CAP_WAIT=1 "$retire" "$t" >/dev/null 2>&1 || true
if [ -d "$t" ] && [ -n "$(ls -A "$t")" ]; then pass "retire skips a held folder"; else
  fail "retire cleared a held folder"
fi
end_holders
"$retire" "$t" >/dev/null
if [ ! -e "$t" ]; then pass "retire removes a free folder"; else fail "retire left $t"; fi
if "$retire" "$t" >/dev/null && [ ! -e "$t.trash" ]; then pass "retire of a missing folder is no work"; else
  fail "retire of a missing folder failed"
fi
mkdir -p "$dir/m/real"
fill "$dir/m/real" 1
ln -s "$dir/m/real" "$dir/m/link"
"$retire" "$dir/m/link" >/dev/null
if [ ! -L "$dir/m/link" ] && [ -d "$dir/m/real" ] && [ -z "$(ls -A "$dir/m/real")" ]; then
  pass "retire removes a symbolic link once its folder is empty"
else fail "retire symlink: $(ls -a "$dir/m")"; fi
ln -s "$dir/m/gone" "$dir/m/dangling"
if "$retire" "$dir/m/dangling" >/dev/null && [ ! -L "$dir/m/dangling" ]; then
  pass "retire removes a symbolic link whose folder is gone"
else fail "retire dangling symlink: $(ls -a "$dir/m")"; fi
ln -s "$dir/m/gone/deeper/target" "$dir/m/dangling2"
if "$retire" "$dir/m/dangling2" >/dev/null && [ ! -L "$dir/m/dangling2" ]; then
  pass "retire removes a symbolic link whose parent folder is gone"
else fail "retire dangling symlink (parent gone): $(ls -a "$dir/m")"; fi

# 10. bad arguments.
for args in "x" "/ 1" "$dir/f/target abc" "$dir/f/target -1"; do
  # shellcheck disable=SC2086 # split on purpose: each case is a word list
  if "$script" $args >/dev/null 2>&1; then fail "accepted: $args"; else pass "refused: $args"; fi
done
if KRISHIV_CI_TARGET_CAP_WAIT=x "$script" "$dir/f/target" 1 >/dev/null 2>&1; then
  fail "accepted a wait of x"
else pass "refused: wait x"; fi

if [ "$fails" -ne 0 ]; then
  echo "$fails case(s) failed" >&2
  exit 1
fi
echo "all target-cap cases pass"
