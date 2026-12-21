-- no-transaction
-- SPDX-License-Identifier: AGPL-3.0-only
-- Copyright 2026 Krishiv authors
-- The open `branch.discard` operation of a branch: a repeated discard answers it, and the branch housekeeping asks for
-- it per branch. That there is one at most is kept by the branch's row lock, which every discard takes first.
--
-- Built CONCURRENTLY so writes to `operations` go on during the build; that cannot run in a transaction, so this file
-- is `-- no-transaction` (sqlx's marker, which must be its first line) and holds this one statement. A build that
-- fails leaves an INVALID index of this name, and the rerun then refuses with "already exists" rather than accept it:
-- `DROP INDEX CONCURRENTLY operations_open_branch_discard` and migrate again.
CREATE INDEX CONCURRENTLY operations_open_branch_discard
    ON operations (org_id, workspace_id, target_id)
    WHERE kind = 'branch.discard' AND state IN ('pending', 'running');
