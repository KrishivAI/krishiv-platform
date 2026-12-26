# krishiv-platform-git

The Git module (layer 3): a person's copies of remote repositories in their personal folder, the operations on them and
the conflicts of a merge. No Git runs here: an operation is a row and a `Runner`'s sandbox.

## Files

- `src/routes.rs`: the route entries and their handlers. `src/shapes.rs`: what they take and answer.
- `src/copies.rs`: the copy's row, the reads, the first clone, the delete.
- `src/operations.rs`: the checks before an operation, its row and its read, `hand_over` to the runner.
- `src/conflicts.rs`: the conflicts and how a person settles one.
- `src/names.rs`: the checks on an address, a branch, a folder and paths.
- `src/seams.rs`: secrets, folders, stored sides and the runner; `platformd` implements them.
- `src/housekeeping.rs`: fails operations nobody took on, removes ended ones after 30 days.

## Tables and lock order

`git_copies`, `git_operations`, `git_operation_paths`, `git_conflicts`. The start of an operation, `:resolve` and the
delete take the copy's row `FOR UPDATE` first, then look for a live operation, then write files or write handles. A new
clone takes the person's advisory lock instead. The runner is called with no transaction open.

## Rules

- Every query of a person's copy names the person; to others the copy doesn't exist (404).
- No commit message, no list of committed files and no content of a file in a row, an audit record or a log line. An
  error never has Git's own output and never quotes a refused address: it may hold a password.
- A copy runs one operation at a time, and none while a failed one has files to put back.
- `READ` on the copy's secret is asked again for every operation.
- A runner resolves the host itself and refuses loopback, link-local and unspecified addresses at connect time:
  `src/names.rs` refuses only the written forms, and a name can resolve to such an address.
- A runner passes paths to Git after `--`: a path may start with `-`.
